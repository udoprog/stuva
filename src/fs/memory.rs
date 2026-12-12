use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::io::{self, Cursor, ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use super::{DirEntry, Filesystem, Kind, Lock, Metadata, ReadFile, WriteFile};

/// How many symbolic links are followed before assuming that they go around in
/// circles, which is the same as on Linux.
const MAX_FOLLOW: usize = 40;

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
}

#[derive(Clone)]
enum Node {
    Dir,
    Symlink(PathBuf),
    /// Shared between every name that the file has.
    File(Arc<Mutex<File>>),
}

struct File {
    data: Vec<u8>,
    executable: bool,
    changed: i64,
}

/// The time in nanoseconds since the Unix epoch.
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|time| i64::try_from(time.as_nanos()).ok())
        .unwrap_or_default()
}

fn guard<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn error<T>(kind: ErrorKind) -> io::Result<T> {
    Err(kind.into())
}

impl State {
    fn get(&self, path: &Path) -> Option<&Node> {
        if path.parent().is_none() {
            return Some(&Node::Dir);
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
        let mut rest = parts(path);
        let mut out = PathBuf::from("/");
        let mut followed = 0;

        while let Some(part) = rest.pop() {
            match self.get(&out) {
                Some(Node::Dir) => {}
                Some(..) => return error(ErrorKind::NotADirectory),
                None => return error(ErrorKind::NotFound),
            }

            if part == ".." {
                out.pop();
                continue;
            }

            out.push(part);

            if let Some(Node::Symlink(target)) = self.get(&out)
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
fn parts(path: &Path) -> Vec<OsString> {
    path.components()
        .rev()
        .filter_map(|part| match part {
            Component::Normal(part) => Some(part.to_owned()),
            Component::ParentDir => Some(OsString::from("..")),
            _ => None,
        })
        .collect()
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
                file.changed = now();
            }
            Some(..) => return error(ErrorKind::IsADirectory),
            None => {
                let file = File {
                    data: data.to_owned(),
                    executable: false,
                    changed: now(),
                };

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

    /// The paths of everything other than directories inside of `dir`, in
    /// order.
    pub fn list(&self, dir: impl AsRef<Path>) -> Vec<PathBuf> {
        guard(&self.state)
            .inside(dir.as_ref())
            .filter(|(_, node)| !matches!(node, Node::Dir))
            .map(|(path, _)| path.clone())
            .collect()
    }

    /// Make `times` changes to the filesystem fail as if it was full, once
    /// `after` more of them have been made. This replaces what was previously
    /// set, so zero `times` makes everything work again.
    pub fn fail(&self, after: usize, times: usize) {
        guard(&self.state).failing = (after, times);
    }

    /// Has to come before anything is changed.
    fn change(&self) -> io::Result<()> {
        match &mut guard(&self.state).failing {
            (_, 0) => Ok(()),
            (0, times) => {
                *times -= 1;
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
        let state = guard(&self.state);

        Ok(match state.find(&state.resolve(path, false)?)? {
            Node::Dir => Metadata {
                kind: Kind::Dir,
                size: 0,
                executable: true,
                changed: 0,
            },
            Node::Symlink(target) => Metadata {
                kind: Kind::Symlink,
                size: target.as_os_str().len() as u64,
                executable: true,
                changed: 0,
            },
            Node::File(file) => {
                let file = guard(file);

                Metadata {
                    kind: Kind::File,
                    size: file.data.len() as u64,
                    executable: file.executable,
                    changed: file.changed,
                }
            }
        })
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        let state = guard(&self.state);

        match state.find(&state.resolve(path, false)?)? {
            Node::Symlink(target) => Ok(target.clone()),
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

        if !matches!(state.find(&real)?, Node::Dir) {
            return error(ErrorKind::NotADirectory);
        }

        Ok(state
            .inside(&real)
            .filter(|(found, _)| found.parent() == Some(&real))
            .filter_map(|(found, node)| {
                Some(DirEntry {
                    path: path.join(found.file_name()?),
                    kind: match node {
                        Node::Dir => Kind::Dir,
                        Node::Symlink(..) => Kind::Symlink,
                        Node::File(..) => Kind::File,
                    },
                })
            })
            .collect())
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        self.change()?;
        let mut state = guard(&self.state);
        let mut at = PathBuf::from("/");

        for part in path.components() {
            at.push(part);
            let real = state.resolve(&at, true)?;

            match state.get(&real) {
                Some(Node::Dir) => {}
                Some(..) if at == path => return error(ErrorKind::AlreadyExists),
                Some(..) => return error(ErrorKind::NotADirectory),
                None => {
                    state.nodes.insert(real, Node::Dir);
                }
            }
        }

        Ok(())
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn ReadFile>> {
        let state = guard(&self.state);

        match state.find(&state.resolve(path, true)?)? {
            Node::File(file) => Ok(Box::new(Cursor::new(guard(file).data.clone()))),
            _ => error(ErrorKind::IsADirectory),
        }
    }

    fn create(&self, path: &Path, executable: bool) -> io::Result<Box<dyn WriteFile>> {
        self.change()?;
        let mut state = guard(&self.state);
        let path = state.vacant(path)?;

        let file = Arc::new(Mutex::new(File {
            data: Vec::new(),
            executable,
            changed: now(),
        }));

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
        state.nodes.insert(path, Node::Symlink(target.to_owned()));
        Ok(())
    }

    fn hard_link(&self, original: &Path, path: &Path) -> io::Result<()> {
        self.change()?;
        let mut state = guard(&self.state);
        let node = state.find(&state.resolve(original, false)?)?.clone();

        if matches!(node, Node::Dir) {
            return error(ErrorKind::PermissionDenied);
        }

        let path = state.vacant(path)?;

        // The number of names that it has also is something about a file.
        if let Node::File(file) = &node {
            guard(file).changed = now();
        }

        state.nodes.insert(path, node);
        Ok(())
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.change()?;
        let mut state = guard(&self.state);
        let from = state.resolve(from, false)?;
        let to = state.resolve(to, false)?;

        let dir = matches!(state.find(&from)?, Node::Dir);

        if from == to {
            return Ok(());
        }

        if dir && to.starts_with(&from) {
            return error(ErrorKind::InvalidInput);
        }

        match (dir, state.get(&to)) {
            (_, None) => {}
            (false, Some(Node::Dir)) => return error(ErrorKind::IsADirectory),
            (true, Some(Node::Dir)) if !state.is_empty(&to) => {
                return error(ErrorKind::DirectoryNotEmpty);
            }
            (true, Some(Node::File(..) | Node::Symlink(..))) => {
                return error(ErrorKind::NotADirectory);
            }
            _ => {}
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

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.change()?;
        let mut state = guard(&self.state);
        let path = state.resolve(path, false)?;

        if matches!(state.find(&path)?, Node::Dir) {
            return error(ErrorKind::IsADirectory);
        }

        state.nodes.remove(&path);
        Ok(())
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        self.change()?;
        let mut state = guard(&self.state);
        let path = state.resolve(path, false)?;

        if !matches!(state.find(&path)?, Node::Dir) {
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
            Node::Dir | Node::Symlink(..) => {}
        }

        state.nodes.retain(|other, _| !other.starts_with(&path));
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
        file.changed = now();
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
