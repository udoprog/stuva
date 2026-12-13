use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::io::{self, Cursor, ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::capabilities::Capabilities;

use super::{DirEntry, Filesystem, Kind, Lock, Metadata, ReadFile, WriteFile};

/// How many symbolic links are followed before assuming that they go around in
/// circles, which is the same as on Linux.
pub(super) const MAX_FOLLOW: usize = 40;

/// A filesystem which only exists in memory, for use in tests.
///
/// Clones refer to the same filesystem. Files which are open for reading do
/// not see what is written to them later.
#[derive(Default, Clone)]
pub struct MemoryFs {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    /// Everything by its absolute path, apart from the root which is always
    /// there. None of the parents of what is in here are symbolic links.
    nodes: BTreeMap<PathBuf, Node>,
    locks: HashMap<PathBuf, Arc<Locked>>,
    /// How many more changes can be made before they start to fail, and how
    /// many are going to.
    failing: (usize, usize),
    /// Whether any have failed since that was set.
    failed: bool,
    /// What is to happen once this many more changes have been made.
    later: Option<(usize, Later)>,
    /// Every file that has been opened to read it.
    opened: Vec<PathBuf>,
    /// How many times something has been looked up with its metadata.
    looked: usize,
    /// Whether hard links can't be made, and things can't be exchanged.
    basic: bool,
}

type Later = Box<dyn FnOnce(&MemoryFs) + Send>;

#[derive(Clone)]
enum Node {
    /// Has an identifier, just as the others.
    Dir(u64),
    Symlink(u64, PathBuf),
    /// Shared between every name that the file has.
    File(Arc<Mutex<File>>),
}

struct File {
    id: u64,
    data: Vec<u8>,
    executable: bool,
    capabilities: Capabilities,
    changed: i64,
    modified: i64,
}

impl File {
    fn new(data: Vec<u8>, executable: bool) -> Self {
        let now = now();

        Self {
            id: next_id(),
            data,
            executable,
            capabilities: Capabilities::NONE,
            changed: now,
            modified: now,
        }
    }

    /// Has to come after changing the data.
    fn written(&mut self) {
        self.capabilities = Capabilities::NONE;
        self.modified = now();
        self.changed = self.modified;
    }
}

fn next_id() -> u64 {
    static COUNT: AtomicU64 = AtomicU64::new(1);
    COUNT.fetch_add(1, Ordering::Relaxed)
}

/// The time in nanoseconds since the Unix epoch.
///
/// Always moves forward, since `SystemTime::now` only has microsecond
/// resolution on macOS and consecutive in-memory operations can otherwise share
/// a timestamp.
pub(super) fn now() -> i64 {
    static LAST: AtomicI64 = AtomicI64::new(0);

    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|time| i64::try_from(time.as_nanos()).ok())
        .unwrap_or_default();

    let mut last = LAST.load(Ordering::Relaxed);

    loop {
        let next = time.max(last.saturating_add(1));

        match LAST.compare_exchange_weak(last, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(current) => last = current,
        }
    }
}

pub(super) fn guard<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn error<T>(kind: ErrorKind) -> io::Result<T> {
    Err(kind.into())
}

impl Node {
    fn is_same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::File(a), Self::File(b)) => Arc::ptr_eq(a, b),
            (Self::Dir(a), Self::Dir(b)) | (Self::Symlink(a, _), Self::Symlink(b, _)) => a == b,
            _ => false,
        }
    }

    /// Has to come after a file has got or lost a name, since how many it has
    /// also is something about it.
    fn renamed(&self) {
        if let Self::File(file) = self {
            guard(file).changed = now();
        }
    }
}

impl State {
    fn get(&self, path: &Path) -> Option<&Node> {
        if path.parent().is_none() {
            return Some(&Node::Dir(0));
        }

        self.nodes.get(path)
    }

    /// Like [`Self::get`], for something that has to be there.
    fn find(&self, path: &Path) -> io::Result<&Node> {
        self.get(path).ok_or_else(|| ErrorKind::NotFound.into())
    }

    /// Determine the real path of something, which does not have to be there
    /// as long as the directory that it is in is. `follow` is whether the last
    /// component is followed if it is a symbolic link.
    fn resolve(&self, path: &Path, follow: bool) -> io::Result<PathBuf> {
        if !path.is_absolute() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "paths in memory have to be absolute",
            ));
        }

        // What is left to resolve, with what comes next at the end.
        let mut rest = parts(path).collect::<Vec<_>>();
        let mut out = PathBuf::from("/");
        let mut followed = 0;

        while let Some(part) = rest.pop() {
            match self.get(&out) {
                Some(Node::Dir(..)) => {}
                Some(..) => return error(ErrorKind::NotADirectory),
                None => return error(ErrorKind::NotFound),
            }

            if part == ".." {
                out.pop();
                continue;
            }

            out.push(part);

            if let Some(Node::Symlink(_, target)) = self.get(&out)
                && (follow || !rest.is_empty())
            {
                followed += 1;

                if followed > MAX_FOLLOW {
                    // The kind for this can't be named in stable Rust.
                    return Err(io::Error::other("too many levels of symbolic links"));
                }

                rest.extend(parts(target));

                if target.is_absolute() {
                    out = PathBuf::from("/");
                } else {
                    out.pop();
                }
            }
        }

        Ok(out)
    }

    /// Resolve where something new is to be created.
    fn vacant(&self, path: &Path) -> io::Result<PathBuf> {
        let path = self.resolve(path, false)?;

        if self.get(&path).is_some() {
            return error(ErrorKind::AlreadyExists);
        }

        Ok(path)
    }

    /// Everything inside of a directory.
    fn inside<'a>(&'a self, dir: &'a Path) -> impl Iterator<Item = (&'a PathBuf, &'a Node)> {
        self.nodes
            .range(dir.to_owned()..)
            .take_while(move |(path, _)| path.starts_with(dir))
            .filter(move |(path, _)| *path != dir)
    }

    fn is_empty(&self, dir: &Path) -> bool {
        self.inside(dir).next().is_none()
    }
}

/// The components of a path in reverse.
pub(super) fn parts(path: &Path) -> impl Iterator<Item = OsString> {
    path.components().rev().filter_map(|part| match part {
        Component::Normal(part) => Some(part.to_owned()),
        Component::ParentDir => Some(OsString::from("..")),
        _ => None,
    })
}

impl MemoryFs {
    /// Construct a filesystem with nothing in it.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a file or replace its contents, along with the directories that
    /// lead to it. For setting up and interfering with things in tests.
    pub fn put(&self, path: impl AsRef<Path>, data: &[u8]) -> io::Result<()> {
        let path = path.as_ref();

        if let Some(parent) = path.parent() {
            self.create_dir_all(parent)?;
        }

        let mut state = guard(&self.state);
        let path = state.resolve(path, true)?;

        match state.get(&path) {
            Some(Node::File(file)) => {
                let mut file = guard(file);
                file.data = data.to_owned();
                file.written();
            }
            Some(..) => return error(ErrorKind::IsADirectory),
            None => {
                let file = File::new(data.to_owned(), false);
                let node = Node::File(Arc::new(Mutex::new(file)));
                state.nodes.insert(path, node);
            }
        }

        Ok(())
    }

    /// Change whether a file can be executed.
    pub fn set_executable(&self, path: impl AsRef<Path>, executable: bool) -> io::Result<()> {
        let state = guard(&self.state);

        match state.find(&state.resolve(path.as_ref(), true)?)? {
            Node::File(file) => {
                let mut file = guard(file);
                file.executable = executable;
                file.changed = now();
                Ok(())
            }
            _ => error(ErrorKind::InvalidInput),
        }
    }

    /// Give capabilities to a file by their names, like `setcap` does. There can
    /// be none of them.
    pub fn set_capabilities(&self, path: impl AsRef<Path>, names: &[&str]) -> io::Result<()> {
        let capabilities = match names {
            [] => Capabilities::NONE,
            names => Capabilities::parse(names.iter().copied())
                .map_err(|e| io::Error::new(ErrorKind::InvalidInput, e))?,
        };

        let state = guard(&self.state);

        match state.find(&state.resolve(path.as_ref(), true)?)? {
            Node::File(file) => {
                let mut file = guard(file);
                file.capabilities = capabilities;
                file.changed = now();
                Ok(())
            }
            _ => error(ErrorKind::InvalidInput),
        }
    }

    /// The paths of everything other than directories inside of `dir`, in
    /// order.
    pub fn list(&self, dir: impl AsRef<Path>) -> Vec<PathBuf> {
        guard(&self.state)
            .inside(dir.as_ref())
            .filter(|(_, node)| !matches!(node, Node::Dir(..)))
            .map(|(path, _)| path.clone())
            .collect()
    }

    /// Whether making hard links and exchanging things fails, like on a
    /// filesystem that does not know of such things.
    pub fn basic(&self, yes: bool) {
        guard(&self.state).basic = yes;
    }

    /// Make `times` changes to the filesystem fail as if it was full, once
    /// `after` more of them have been made. This replaces what was previously
    /// set, so zero `times` makes everything work again. Returns whether any
    /// have failed since then.
    pub fn fail(&self, after: usize, times: usize) -> bool {
        let mut state = guard(&self.state);
        state.failing = (after, times);
        std::mem::take(&mut state.failed)
    }

    /// Do something once `after` more changes have been made, like a program
    /// that is running at the same time.
    pub fn later(&self, after: usize, f: impl FnOnce(&Self) + Send + 'static) {
        guard(&self.state).later = Some((after, Box::new(f)));
    }

    /// Every file that has been read since the last time.
    pub fn opened(&self) -> Vec<PathBuf> {
        std::mem::take(&mut guard(&self.state).opened)
    }

    /// How many times the metadata of something has been asked for since the last
    /// time.
    pub fn looked(&self) -> usize {
        std::mem::take(&mut guard(&self.state).looked)
    }

    /// Has to come before anything is changed.
    fn change(&self) -> io::Result<()> {
        let later = {
            let mut state = guard(&self.state);

            match state.later.take() {
                Some((0, later)) => Some(later),
                Some((after, later)) => {
                    state.later = Some((after.saturating_sub(1), later));
                    None
                }
                None => None,
            }
        };

        if let Some(later) = later {
            later(self);
        }

        let mut state = guard(&self.state);
        let state = &mut *state;

        match &mut state.failing {
            (_, 0) => Ok(()),
            (0, times) => {
                *times -= 1;
                state.failed = true;
                error(ErrorKind::StorageFull)
            }
            (after, _) => {
                *after -= 1;
                Ok(())
            }
        }
    }

    fn locked(&self, path: &Path) -> io::Result<Arc<Locked>> {
        let mut state = guard(&self.state);
        let path = state.resolve(path, true)?;
        Ok(state.locks.entry(path).or_default().clone())
    }
}

impl Filesystem for MemoryFs {
    fn metadata(&self, path: &Path) -> io::Result<Metadata> {
        let mut state = guard(&self.state);
        state.looked = state.looked.saturating_add(1);

        Ok(match state.find(&state.resolve(path, false)?)? {
            Node::Dir(id) => Metadata {
                kind: Kind::Dir,
                size: 0,
                executable: true,
                changed: 0,
                modified: 0,
                id: (0, *id),
            },
            Node::Symlink(id, target) => Metadata {
                kind: Kind::Symlink,
                size: target.as_os_str().len() as u64,
                executable: true,
                changed: 0,
                modified: 0,
                id: (0, *id),
            },
            Node::File(file) => {
                let file = guard(file);

                Metadata {
                    kind: Kind::File,
                    size: file.data.len() as u64,
                    executable: file.executable,
                    changed: file.changed,
                    modified: file.modified,
                    id: (0, file.id),
                }
            }
        })
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        let state = guard(&self.state);

        match state.find(&state.resolve(path, false)?)? {
            Node::Symlink(_, target) => Ok(target.clone()),
            _ => error(ErrorKind::InvalidInput),
        }
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        let state = guard(&self.state);
        let path = state.resolve(path, true)?;
        state.find(&path)?;
        Ok(path)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        let state = guard(&self.state);
        let real = state.resolve(path, true)?;

        if !matches!(state.find(&real)?, Node::Dir(..)) {
            return error(ErrorKind::NotADirectory);
        }

        Ok(state
            .inside(&real)
            .filter(|(found, _)| found.parent() == Some(&real))
            .filter_map(|(found, node)| {
                Some(DirEntry {
                    path: path.join(found.file_name()?),
                    kind: match node {
                        Node::Dir(..) => Kind::Dir,
                        Node::Symlink(..) => Kind::Symlink,
                        Node::File(..) => Kind::File,
                    },
                })
            })
            .collect())
    }

    fn capabilities(&self, path: &Path) -> io::Result<Capabilities> {
        let state = guard(&self.state);

        Ok(match state.find(&state.resolve(path, true)?)? {
            Node::File(file) => guard(file).capabilities,
            _ => Capabilities::NONE,
        })
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        self.change()?;
        let mut state = guard(&self.state);
        let mut at = PathBuf::from("/");

        for part in path.components() {
            at.push(part);

            // Nothing is created where a link leads.
            let real = match state.resolve(&at, true) {
                Ok(real) if state.get(&real).is_some() => real,
                Err(e) if e.kind() != ErrorKind::NotFound && at != path => return Err(e),
                _ => state.resolve(&at, false)?,
            };

            match state.get(&real) {
                Some(Node::Dir(..)) => {}
                Some(Node::Symlink(..)) => return error(ErrorKind::AlreadyExists),
                Some(..) if at == path => return error(ErrorKind::AlreadyExists),
                Some(..) => return error(ErrorKind::NotADirectory),
                None => {
                    state.nodes.insert(real, Node::Dir(next_id()));
                }
            }
        }

        Ok(())
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn ReadFile>> {
        let mut state = guard(&self.state);
        let path = state.resolve(path, true)?;

        let data = match state.find(&path)? {
            Node::File(file) => guard(file).data.clone(),
            _ => return error(ErrorKind::IsADirectory),
        };

        state.opened.push(path);
        Ok(Box::new(Cursor::new(data)))
    }

    fn create(&self, path: &Path, executable: bool) -> io::Result<Box<dyn WriteFile>> {
        self.change()?;
        let mut state = guard(&self.state);
        let path = state.vacant(path)?;

        let file = Arc::new(Mutex::new(File::new(Vec::new(), executable)));
        state.nodes.insert(path, Node::File(file.clone()));
        Ok(Box::new(Writer {
            fs: self.clone(),
            file,
        }))
    }

    fn symlink(&self, target: &Path, path: &Path) -> io::Result<()> {
        self.change()?;
        let mut state = guard(&self.state);
        let path = state.vacant(path)?;
        state
            .nodes
            .insert(path, Node::Symlink(next_id(), target.to_owned()));
        Ok(())
    }

    fn hard_link(&self, original: &Path, path: &Path) -> io::Result<()> {
        self.change()?;
        let mut state = guard(&self.state);

        if state.basic {
            return error(ErrorKind::Unsupported);
        }

        let node = state.find(&state.resolve(original, false)?)?.clone();

        if matches!(node, Node::Dir(..)) {
            return error(ErrorKind::PermissionDenied);
        }

        let path = state.vacant(path)?;

        node.renamed();
        state.nodes.insert(path, node);
        Ok(())
    }

    fn copy(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.change()?;
        let mut state = guard(&self.state);

        // In the same order as it is looked at by the other one.
        let to = state.resolve(to, false)?;

        if state.get(&to).is_some() {
            return error(ErrorKind::AlreadyExists);
        }

        let file = match state.find(&state.resolve(from, true)?)? {
            Node::File(file) => {
                let file = guard(file);
                File::new(file.data.clone(), file.executable)
            }
            _ => return error(ErrorKind::IsADirectory),
        };

        state
            .nodes
            .insert(to, Node::File(Arc::new(Mutex::new(file))));
        Ok(())
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.change()?;
        let mut state = guard(&self.state);
        let from = state.resolve(from, false)?;
        let to = state.resolve(to, false)?;

        let dir = matches!(state.find(&from)?, Node::Dir(..));

        if from == to {
            return Ok(());
        }

        if dir && to.starts_with(&from) {
            return error(ErrorKind::InvalidInput);
        }

        match (dir, state.get(&to)) {
            (_, None) => {}
            // Both are names of the same file, which then keeps them.
            (false, Some(there)) if state.get(&from).is_some_and(|n| n.is_same(there)) => {
                return Ok(());
            }
            (false, Some(Node::Dir(..))) => return error(ErrorKind::IsADirectory),
            (true, Some(Node::Dir(..))) if !state.is_empty(&to) => {
                return error(ErrorKind::DirectoryNotEmpty);
            }
            (true, Some(Node::File(..) | Node::Symlink(..))) => {
                return error(ErrorKind::NotADirectory);
            }
            _ => {}
        }

        for node in [state.get(&from), state.get(&to)].into_iter().flatten() {
            node.renamed();
        }

        let mut moved = vec![(from.clone(), to.clone())];

        for (path, _) in state.inside(&from) {
            if let Ok(rest) = path.strip_prefix(&from) {
                moved.push((path.clone(), to.join(rest)));
            }
        }

        for (from, to) in moved {
            if let Some(node) = state.nodes.remove(&from) {
                state.nodes.insert(to, node);
            }
        }

        Ok(())
    }

    fn exchange(&self, a: &Path, b: &Path) -> io::Result<()> {
        self.change()?;
        let mut state = guard(&self.state);
        let a = state.resolve(a, false)?;
        let b = state.resolve(b, false)?;
        state.find(&a)?.renamed();
        state.find(&b)?.renamed();

        if state.basic {
            return error(ErrorKind::Unsupported);
        }

        if a == b {
            return Ok(());
        }

        if a.starts_with(&b) || b.starts_with(&a) {
            return error(ErrorKind::InvalidInput);
        }

        let mut moved = Vec::new();

        for (from, to) in [(&a, &b), (&b, &a)] {
            let inside = state.inside(from).map(|(path, _)| path);

            for path in inside.chain([from]) {
                if let (Some(node), Ok(rest)) = (state.get(path), path.strip_prefix(from)) {
                    // Joining nothing would add a separator.
                    let to = to.components().chain(rest.components()).collect();
                    moved.push((path.clone(), to, node.clone()));
                }
            }
        }

        for (from, _, _) in &moved {
            state.nodes.remove(from);
        }

        let moved = moved.into_iter().map(|(_, to, node)| (to, node));
        state.nodes.extend::<Vec<(PathBuf, Node)>>(moved.collect());
        Ok(())
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.change()?;
        let mut state = guard(&self.state);
        let path = state.resolve(path, false)?;

        match state.find(&path)? {
            Node::Dir(..) => return error(ErrorKind::IsADirectory),
            node => node.renamed(),
        }

        state.nodes.remove(&path);
        Ok(())
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        self.change()?;
        let mut state = guard(&self.state);
        let path = state.resolve(path, false)?;

        if !matches!(state.find(&path)?, Node::Dir(..)) {
            return error(ErrorKind::NotADirectory);
        }

        if !state.is_empty(&path) {
            return error(ErrorKind::DirectoryNotEmpty);
        }

        state.nodes.remove(&path);
        Ok(())
    }

    fn remove_dir_all(&self, path: &Path) -> io::Result<()> {
        self.change()?;
        let mut state = guard(&self.state);
        let path = state.resolve(path, false)?;

        // A symbolic link is removed rather than what it leads to.
        match state.find(&path)? {
            Node::File(..) => return error(ErrorKind::NotADirectory),
            Node::Dir(..) | Node::Symlink(..) => {}
        }

        state.nodes.retain(|other, node| {
            let inside = other.starts_with(&path);

            if inside {
                node.renamed();
            }

            !inside
        });
        Ok(())
    }

    fn try_lock(&self, path: &Path) -> io::Result<Option<Lock>> {
        let locked = self.locked(path)?;

        if std::mem::replace(&mut *guard(&locked.held), true) {
            return Ok(None);
        }

        Ok(Some(Box::new(Held(locked))))
    }

    fn lock(&self, path: &Path) -> io::Result<Lock> {
        let locked = self.locked(path)?;

        {
            let mut held = guard(&locked.held);

            while *held {
                held = locked
                    .released
                    .wait(held)
                    .unwrap_or_else(PoisonError::into_inner);
            }

            *held = true;
        }

        Ok(Box::new(Held(locked)))
    }
}

struct Writer {
    fs: MemoryFs,
    file: Arc<Mutex<File>>,
}

impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.fs.change()?;
        let mut file = guard(&self.file);
        file.data.extend_from_slice(buf);
        file.written();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Unlocks when dropped.
struct Held(Arc<Locked>);

#[derive(Default)]
struct Locked {
    held: Mutex<bool>,
    released: Condvar,
}

impl Drop for Held {
    fn drop(&mut self) {
        *guard(&self.0.held) = false;
        self.0.released.notify_one();
    }
}
