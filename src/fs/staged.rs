//! Changes to a filesystem which are held in memory until they are applied.
//!
//! What has been staged is kept in two ways. [`State::nodes`] is how things are
//! now, which is what everything that looks at the filesystem goes by.
//! [`State::log`] is how they got there, which is what is done to the base when
//! it is applied. [`State::changes`] only compares the first to the base.
//!
//! Nothing in the base is read in order to move, link or copy it, and only what
//! is different from it is in `nodes`. A directory that has been moved is a
//! [`Node::Base`], and what is in it is looked up where it was.
//!
//! Every step in the log has what it found when it was staged, see [`Dep`]. All
//! of it is compared to the base before anything is applied, and once more right
//! before each step, since applying takes a while.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::fmt;
use std::io::{self, Cursor, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::capabilities::Capabilities;

use super::memory::{MAX_FOLLOW, error, guard, now, parts};
use super::{DirEntry, Filesystem, Kind, Lock, Metadata, ReadFile, WriteFile};

type Id = (u64, u64);

/// Reads what is in a file that is somewhere else than in the filesystem below,
/// each time that something needs it.
pub type Elsewhere = Arc<dyn Fn() -> io::Result<Vec<u8>> + Send + Sync>;

/// A filesystem on top of another one, which is not changed until what has been
/// staged is applied.
///
/// Clones refer to the same changes. Locks are not staged, they are those of the
/// filesystem below and have to be in a directory that it has.
#[derive(Clone)]
pub struct StagedFs {
    base: Arc<dyn Filesystem>,
    state: Arc<Mutex<State>>,
}

/// How something came to differ from what is in the filesystem below.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeKind {
    Created,
    Changed,
    Removed,
    /// From this path, along with everything in it if it is a directory.
    Moved(PathBuf),
}

/// What applying everything that is staged would do to a path.
pub struct Change {
    pub path: PathBuf,
    pub change: ChangeKind,
    /// What is lost or replaced. This is not there if it is moved to somewhere
    /// else.
    pub before: Option<Contents>,
    pub after: Option<Contents>,
}

/// One side of a [`Change`], which can be used until what is staged is applied.
#[derive(Clone)]
pub struct Contents {
    metadata: Metadata,
    source: Source,
    base: Arc<dyn Filesystem>,
}

#[derive(Clone)]
enum Source {
    Dir,
    Symlink(PathBuf),
    Memory(Arc<Vec<u8>>),
    Base(PathBuf),
    Elsewhere(Elsewhere),
}

/// Something that is done when applying what is staged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operation {
    CreateDir(PathBuf),
    Create { path: PathBuf, executable: bool },
    Write(PathBuf),
    Symlink { target: PathBuf, path: PathBuf },
    HardLink { original: PathBuf, path: PathBuf },
    Copy { from: PathBuf, to: PathBuf },
    Rename { from: PathBuf, to: PathBuf },
    Exchange(PathBuf, PathBuf),
    RemoveFile(PathBuf),
    RemoveDir(PathBuf),
    RemoveDirAll(PathBuf),
}

/// Why not everything that was staged has been applied.
#[derive(Debug)]
pub struct ApplyError {
    /// What was not done.
    pub operation: Operation,
    /// Everything that was done before that, in order.
    pub applied: Vec<Operation>,
    pub reason: Reason,
}

#[derive(Debug)]
pub enum Reason {
    /// Something else has changed what is at this path since it was staged.
    Changed(PathBuf),
    Failed(io::Error),
}

struct State {
    base: Arc<dyn Filesystem>,
    /// What differs from the base, by its path without any symbolic links. What
    /// is in a directory that is not here is in the closest one that is.
    nodes: BTreeMap<PathBuf, Node>,
    /// The directories that something has been looked up in, with their paths
    /// without any symbolic links. They are found both by that and by the paths
    /// that led to them.
    ///
    /// Creating something where there was nothing changes none of these. Once a
    /// directory or a symbolic link is moved or removed all of them are forgotten,
    /// see [`State::touch`]. If something else changes them in the base, that is
    /// found out when what was staged is applied.
    dirs: HashMap<PathBuf, (PathBuf, Thing)>,
    /// When files in the base were given another name or lost one.
    touched: HashMap<Id, i64>,
    log: Vec<Step>,
    /// What was found in the base the first time that a step depended on it, and
    /// which step that was.
    seen: HashMap<PathBuf, (Option<Metadata>, usize)>,
    /// The same for what is in directories that are removed or replaced.
    listed: HashMap<PathBuf, (BTreeSet<OsString>, usize)>,
}

#[derive(Clone)]
enum Node {
    /// There is nothing here, whatever the base has.
    Gone,
    /// What the base has at a path. If it is a directory, so is everything in it
    /// that does not have a node.
    Base(PathBuf),
    /// Has nothing in it other than what has a node.
    Dir(Id),
    Symlink(Id, PathBuf),
    /// Shared between every name that the file has.
    File(Arc<Mutex<File>>),
}

struct File {
    id: Id,
    data: Data,
    executable: bool,
    changed: i64,
    modified: i64,
    /// Whether it has been applied, so that nothing more can be written to it.
    applied: bool,
}

#[derive(Clone)]
enum Data {
    Memory(Arc<Vec<u8>>),
    /// A copy of a file in the base.
    Base(PathBuf, u64),
    Elsewhere(Elsewhere, u64),
}

/// Something that is there.
#[derive(Clone)]
struct Thing {
    /// Never [`Node::Gone`].
    node: Node,
    /// For something in the base this is what the base says.
    metadata: Metadata,
}

/// What a step needs to find at a path, where `None` is nothing.
struct Dep {
    path: PathBuf,
    metadata: Option<Metadata>,
}

struct Step {
    operation: Operation,
    deps: Vec<Dep>,
    /// Everything in a directory that is removed, along with itself.
    tree: BTreeMap<PathBuf, Metadata>,
    /// What identifies what this creates while it is staged.
    made: Option<Id>,
    /// What is written, and to which file.
    part: Option<Part>,
}

struct Part {
    file: Arc<Mutex<File>>,
    id: Id,
    start: usize,
    end: usize,
}

/// Come up with an identifier for something in a directory that is on `device`.
/// The numbers are far beyond those that filesystems use.
fn fresh(device: u64) -> Id {
    static COUNT: AtomicU64 = AtomicU64::new(1 << 63);
    (device, COUNT.fetch_add(1, Ordering::Relaxed))
}

/// Treat something that can't be there as not being there.
fn absent<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        Err(e) => Err(e),
    }
}

fn parent(path: &Path) -> io::Result<&Path> {
    // Only the root does not have one.
    path.parent().ok_or_else(|| ErrorKind::ResourceBusy.into())
}

impl File {
    fn new(id: Id, data: Data, executable: bool) -> Self {
        let now = now();

        Self {
            id,
            data,
            executable,
            changed: now,
            modified: now,
            applied: false,
        }
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            kind: Kind::File,
            size: match &self.data {
                Data::Memory(data) => data.len() as u64,
                Data::Base(_, size) | Data::Elsewhere(_, size) => *size,
            },
            executable: self.executable,
            changed: self.changed,
            modified: self.modified,
            id: self.id,
        }
    }
}

impl Thing {
    fn kind(&self) -> Kind {
        self.metadata.kind
    }

    fn is_dir(&self) -> bool {
        self.kind() == Kind::Dir
    }
}

impl Step {
    fn new(operation: Operation, deps: Vec<Dep>) -> Self {
        Self {
            operation,
            deps,
            tree: BTreeMap::new(),
            made: None,
            part: None,
        }
    }

    fn making(self, id: Id) -> Self {
        Self {
            made: Some(id),
            ..self
        }
    }
}

impl State {
    fn new(base: Arc<dyn Filesystem>) -> Self {
        Self {
            base,
            nodes: BTreeMap::new(),
            dirs: HashMap::new(),
            touched: HashMap::new(),
            log: Vec::new(),
            seen: HashMap::new(),
            listed: HashMap::new(),
        }
    }

    /// What is at a path without any symbolic links in it, going only by what is
    /// staged. The base does not have to have what this says that it does.
    fn place(&self, path: &Path) -> Node {
        if let Some(dir) = path.parent()
            && let Some(name) = path.file_name()
            && let Some((real, thing)) = self.dirs.get(dir)
            && real == dir
        {
            return match (self.nodes.get(path), &thing.node) {
                (Some(node), _) => node.clone(),
                (None, Node::Base(base)) => Node::Base(base.join(name)),
                _ => Node::Gone,
            };
        }

        for at in path.ancestors() {
            let Some(node) = self.nodes.get(at) else {
                continue;
            };

            if at == path {
                return node.clone();
            }

            return match (node, path.strip_prefix(at)) {
                (Node::Base(base), Ok(rest)) => Node::Base(base.join(rest)),
                _ => Node::Gone,
            };
        }

        Node::Base(path.to_owned())
    }

    /// Look up what is at a path without any symbolic links in it.
    fn look(&self, path: &Path) -> io::Result<Option<Thing>> {
        let node = self.place(path);

        let unchanging = |kind, id, size| Metadata {
            kind,
            size,
            executable: true,
            changed: 0,
            modified: 0,
            id,
        };

        let metadata = match &node {
            Node::Gone => return Ok(None),
            Node::Base(base) => match absent(self.base.metadata(base))? {
                Some(metadata) => metadata,
                None => return Ok(None),
            },
            Node::Dir(id) => unchanging(Kind::Dir, *id, 0),
            Node::Symlink(id, target) => {
                unchanging(Kind::Symlink, *id, target.as_os_str().len() as u64)
            }
            Node::File(file) => guard(file).metadata(),
        };

        Ok(Some(Thing { node, metadata }))
    }

    fn absolute(&self, path: &Path) -> io::Result<PathBuf> {
        if path.is_absolute() {
            return Ok(path.to_owned());
        }

        if path.as_os_str().is_empty() {
            return error(ErrorKind::NotFound);
        }

        Ok(self.base.canonicalize(Path::new("."))?.join(path))
    }

    /// Determine the real path of something and what is there, which can be
    /// nothing as long as the directory that it is in is there. `follow` is
    /// whether the last component is followed if it is a symbolic link.
    fn resolve(&mut self, path: &Path, follow: bool) -> io::Result<(PathBuf, Option<Thing>)> {
        let path = self.absolute(path)?;

        let known = path
            .ancestors()
            .enumerate()
            .skip(1)
            .find_map(|(left, at)| Some((left, self.dirs.get(at)?.clone())));

        let (left, mut out, mut thing) = match known {
            Some((left, (real, dir))) => (left, real, Some(dir)),
            None => {
                let root = PathBuf::from("/");
                let thing = self.look(&root)?;
                (usize::MAX, root, thing)
            }
        };

        // What is left to resolve, with what comes next at the end.
        let mut rest = parts(&path).take(left).collect::<Vec<_>>();
        // The directory that it is in, until that is known.
        let mut parent = path.parent().filter(|_| left != 1);
        let mut followed = 0;

        while let Some(part) = rest.pop() {
            let dir = match &thing {
                Some(thing) if thing.is_dir() => thing,
                Some(..) => return error(ErrorKind::NotADirectory),
                None => return error(ErrorKind::NotFound),
            };

            // The last part is the first one that has nothing after it, which
            // also is so if it turns out to be a symbolic link.
            if rest.is_empty()
                && let Some(parent) = parent.take()
            {
                let found = (out.clone(), dir.clone());
                self.dirs.insert(out.clone(), found.clone());
                self.dirs.insert(parent.to_owned(), found);
            }

            if part == ".." {
                out.pop();
                thing = self.look(&out)?;
                continue;
            }

            out.push(part);
            thing = self.look(&out)?;

            if let Some(link) = &thing
                && link.kind() == Kind::Symlink
                && (follow || !rest.is_empty())
            {
                followed += 1;

                if followed > MAX_FOLLOW {
                    // The kind for this can't be named in stable Rust.
                    return Err(io::Error::other("too many levels of symbolic links"));
                }

                let target = self.target(link)?;
                rest.extend(parts(&target));

                if target.is_absolute() {
                    out = PathBuf::from("/");
                } else {
                    out.pop();
                }

                thing = self.look(&out)?;
            }
        }

        Ok((out, thing))
    }

    /// Like [`Self::resolve`], for something that has to be there.
    fn find(&mut self, path: &Path, follow: bool) -> io::Result<(PathBuf, Thing)> {
        match self.resolve(path, follow)? {
            (path, Some(thing)) => Ok((path, thing)),
            _ => error(ErrorKind::NotFound),
        }
    }

    /// Resolve where something new is to be created.
    fn vacant(&mut self, path: &Path) -> io::Result<PathBuf> {
        match self.resolve(path, false)? {
            (path, None) => Ok(path),
            _ => error(ErrorKind::AlreadyExists),
        }
    }

    fn target(&self, thing: &Thing) -> io::Result<PathBuf> {
        match &thing.node {
            Node::Symlink(_, target) => Ok(target.clone()),
            Node::Base(base) => self.base.read_link(base),
            _ => error(ErrorKind::InvalidInput),
        }
    }

    /// Every node inside of a directory.
    fn inside<'a>(&'a self, dir: &'a Path) -> impl Iterator<Item = (&'a PathBuf, &'a Node)> {
        self.nodes
            .range(dir.to_owned()..)
            .take_while(move |(path, _)| path.starts_with(dir))
            .filter(move |(path, _)| *path != dir)
    }

    /// What is in a directory.
    fn children(&self, path: &Path, dir: &Thing) -> io::Result<BTreeMap<OsString, Kind>> {
        let mut out = BTreeMap::new();

        if let Node::Base(base) = &dir.node {
            for entry in self.base.read_dir(base)? {
                if let Some(name) = entry.path.file_name() {
                    out.insert(name.to_owned(), entry.kind);
                }
            }
        }

        for (child, _) in self.inside(path) {
            let (true, Some(name)) = (child.parent() == Some(path), child.file_name()) else {
                continue;
            };

            match self.look(child)? {
                Some(thing) => out.insert(name.to_owned(), thing.kind()),
                None => out.remove(name),
            };
        }

        Ok(out)
    }

    fn is_empty(&self, path: &Path, dir: &Thing) -> io::Result<bool> {
        Ok(self.children(path, dir)?.is_empty())
    }

    /// Remember that the next step depends on what is at a path, which has to
    /// come before anything there is changed.
    fn dep(&mut self, path: &Path, thing: Option<&Thing>) -> Dep {
        let metadata = thing.map(|thing| thing.metadata);

        let node = match thing {
            Some(thing) => thing.node.clone(),
            None => self.place(path),
        };

        if let Node::Base(base) = node {
            let step = self.log.len();
            self.seen.entry(base).or_insert((metadata, step));
        }

        Dep {
            path: path.to_owned(),
            metadata,
        }
    }

    /// Remember that the next step depends on what is in a directory.
    fn dep_names(&mut self, dir: &Thing) -> io::Result<()> {
        if let Node::Base(base) = &dir.node
            && dir.is_dir()
            && !self.listed.contains_key(base)
        {
            let names = names(&*self.base, base)?;
            self.listed.insert(base.clone(), (names, self.log.len()));
        }

        Ok(())
    }

    /// The same for the directory that a path is in. Also gives what device that
    /// is on.
    fn dep_parent(&mut self, path: &Path) -> io::Result<(Dep, u64)> {
        let parent = parent(path)?;

        let known = self.dirs.get(parent).map(|(_, thing)| thing.clone());

        let Some(thing) = known.map_or_else(|| self.look(parent), |thing| Ok(Some(thing)))? else {
            return error(ErrorKind::NotFound);
        };

        Ok((self.dep(parent, Some(&thing)), thing.metadata.id.0))
    }

    /// Has to be told about everything that gets or loses a name, before that is
    /// in [`Self::nodes`]. How many a file has also is something about it.
    fn touch(&mut self, thing: &Thing) {
        if matches!(thing.kind(), Kind::Dir | Kind::Symlink) {
            self.dirs.clear();
        }

        match &thing.node {
            Node::File(file) => guard(file).changed = now(),
            Node::Base(..) if thing.kind() == Kind::File => {
                self.touched.insert(thing.metadata.id, now());
            }
            _ => {}
        }
    }

    /// Take every node inside of a directory, with their paths in it.
    fn take(&mut self, dir: &Path) -> Vec<(PathBuf, Node)> {
        let paths = self.inside(dir).map(|(path, _)| path.clone());

        paths
            .collect::<Vec<_>>()
            .into_iter()
            .filter_map(|path| {
                let node = self.nodes.remove(&path)?;
                Some((path.strip_prefix(dir).ok()?.to_owned(), node))
            })
            .collect()
    }

    /// Make there be nothing at a path.
    fn vacate(&mut self, path: &Path) {
        self.take(path);
        self.nodes.remove(path);

        if !matches!(self.place(path), Node::Gone) {
            self.nodes.insert(path.to_owned(), Node::Gone);
        }
    }

    fn put(&mut self, path: &Path, node: Node, inside: Vec<(PathBuf, Node)>) {
        self.take(path);
        self.nodes.insert(path.to_owned(), node);

        for (rest, node) in inside {
            self.nodes.insert(path.join(rest), node);
        }
    }

    /// Stage something that has been resolved and does not exist. `make` is given
    /// its identifier.
    fn make(
        &mut self,
        path: PathBuf,
        operation: Operation,
        mut deps: Vec<Dep>,
        make: impl FnOnce(Id) -> Node,
    ) -> io::Result<Node> {
        let (dir, device) = self.dep_parent(&path)?;
        deps.push(dir);
        deps.push(self.dep(&path, None));

        let id = fresh(device);
        let node = make(id);
        self.log.push(Step::new(operation, deps).making(id));
        self.put(&path, node.clone(), Vec::new());
        Ok(node)
    }

    fn create_dir_all(&mut self, path: &Path) -> io::Result<()> {
        if let Ok((_, Some(thing))) = self.resolve(path, true)
            && thing.is_dir()
        {
            return Ok(());
        }

        let path = self.absolute(path)?;
        let mut at = PathBuf::new();

        for part in path.components() {
            at.push(part);
            let (real, thing) = self.resolve(&at, false)?;

            let Some(mut thing) = thing else {
                let operation = Operation::CreateDir(real.clone());
                self.make(real, operation, Vec::new(), Node::Dir)?;
                continue;
            };

            if thing.kind() == Kind::Symlink {
                thing = match self.resolve(&at, true) {
                    Ok((_, Some(thing))) => thing,
                    Err(e) if e.kind() != ErrorKind::NotFound && at != path => return Err(e),
                    _ => return error(ErrorKind::AlreadyExists),
                };
            }

            match thing.is_dir() {
                true => {}
                false if at == path => return error(ErrorKind::AlreadyExists),
                false => return error(ErrorKind::NotADirectory),
            }
        }

        Ok(())
    }

    fn create(
        &mut self,
        path: &Path,
        executable: bool,
        data: Data,
    ) -> io::Result<(PathBuf, Arc<Mutex<File>>)> {
        let path = self.vacant(path)?;

        let operation = Operation::Create {
            path: path.clone(),
            executable,
        };

        let mut made = None;

        self.make(path.clone(), operation, Vec::new(), |id| {
            let file = Arc::new(Mutex::new(File::new(id, data, executable)));
            made = Some(file.clone());
            Node::File(file)
        })?;

        match made {
            Some(file) => Ok((path, file)),
            None => error(ErrorKind::Other),
        }
    }

    fn symlink(&mut self, target: &Path, path: &Path) -> io::Result<()> {
        let path = self.vacant(path)?;
        let target = target.to_owned();

        let operation = Operation::Symlink {
            target: target.clone(),
            path: path.clone(),
        };

        self.make(path, operation, Vec::new(), |id| Node::Symlink(id, target))?;
        Ok(())
    }

    fn hard_link(&mut self, original: &Path, path: &Path) -> io::Result<()> {
        let (original, thing) = self.find(original, false)?;

        if thing.is_dir() {
            return error(ErrorKind::PermissionDenied);
        }

        let path = self.vacant(path)?;
        let (from, a) = self.dep_parent(&original)?;
        let (to, b) = self.dep_parent(&path)?;

        if a != b {
            return error(ErrorKind::CrossesDevices);
        }

        let deps = vec![
            from,
            self.dep(&original, Some(&thing)),
            to,
            self.dep(&path, None),
        ];

        let operation = Operation::HardLink {
            original: original.clone(),
            path: path.clone(),
        };

        self.log.push(Step::new(operation, deps));
        self.touch(&thing);
        // The original gets a node as well, which is what tells that it was not
        // moved from there.
        self.nodes.insert(original, thing.node.clone());
        self.put(&path, thing.node, Vec::new());
        Ok(())
    }

    fn copy(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        let to = self.vacant(to)?;
        let (from, thing) = self.find(from, true)?;

        let data = match (&thing.node, thing.kind()) {
            (_, Kind::Dir) => return error(ErrorKind::IsADirectory),
            (Node::Base(base), Kind::File) => Data::Base(base.clone(), thing.metadata.size),
            (Node::File(file), _) => guard(file).data.clone(),
            _ => return error(ErrorKind::InvalidInput),
        };

        let executable = thing.metadata.executable;
        let deps = vec![self.dep_parent(&from)?.0, self.dep(&from, Some(&thing))];

        let operation = Operation::Copy {
            from,
            to: to.clone(),
        };

        self.make(to, operation, deps, |id| {
            Node::File(Arc::new(Mutex::new(File::new(id, data, executable))))
        })?;

        Ok(())
    }

    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        let (from, thing) = self.resolve(from, false)?;
        let (to, there) = self.resolve(to, false)?;

        let Some(thing) = thing else {
            return error(ErrorKind::NotFound);
        };

        if from == to {
            return Ok(());
        }

        if thing.is_dir() && to.starts_with(&from) {
            return error(ErrorKind::InvalidInput);
        }

        if let Some(there) = &there {
            match (thing.is_dir(), there.is_dir()) {
                (false, true) => return error(ErrorKind::IsADirectory),
                (true, false) => return error(ErrorKind::NotADirectory),
                (true, true) if !self.is_empty(&to, there)? => {
                    return error(ErrorKind::DirectoryNotEmpty);
                }
                // Both are names of the same file, which then keeps them.
                (false, false) if thing.metadata.id == there.metadata.id => return Ok(()),
                _ => {}
            }
        }

        let (a, x) = self.dep_parent(&from)?;
        let (b, y) = self.dep_parent(&to)?;

        if x != y {
            return error(ErrorKind::CrossesDevices);
        }

        if let Some(there) = &there {
            self.dep_names(there)?;
        }

        let deps = vec![
            a,
            self.dep(&from, Some(&thing)),
            b,
            self.dep(&to, there.as_ref()),
        ];

        let operation = Operation::Rename {
            from: from.clone(),
            to: to.clone(),
        };

        self.log.push(Step::new(operation, deps));

        for thing in [Some(&thing), there.as_ref()].into_iter().flatten() {
            self.touch(thing);
        }

        let inside = self.take(&from);
        self.vacate(&from);
        self.put(&to, thing.node, inside);
        Ok(())
    }

    fn exchange(&mut self, a: &Path, b: &Path) -> io::Result<()> {
        let (a, x) = self.resolve(a, false)?;
        let (b, y) = self.resolve(b, false)?;

        let (Some(x), Some(y)) = (x, y) else {
            return error(ErrorKind::NotFound);
        };

        if a == b {
            return Ok(());
        }

        if a.starts_with(&b) || b.starts_with(&a) {
            return error(ErrorKind::InvalidInput);
        }

        let (a_dir, a_device) = self.dep_parent(&a)?;
        let (b_dir, b_device) = self.dep_parent(&b)?;

        if a_device != b_device {
            return error(ErrorKind::CrossesDevices);
        }

        let deps = vec![a_dir, self.dep(&a, Some(&x)), b_dir, self.dep(&b, Some(&y))];
        let operation = Operation::Exchange(a.clone(), b.clone());
        self.log.push(Step::new(operation, deps));
        self.touch(&x);
        self.touch(&y);

        let (in_a, in_b) = (self.take(&a), self.take(&b));
        self.put(&a, y.node, in_b);
        self.put(&b, x.node, in_a);
        Ok(())
    }

    /// Remove something that has nothing in it.
    fn remove(&mut self, path: &Path, thing: &Thing, operation: Operation) -> io::Result<()> {
        let deps = vec![self.dep_parent(path)?.0, self.dep(path, Some(thing))];
        self.dep_names(thing)?;
        self.log.push(Step::new(operation, deps));
        self.touch(thing);
        self.vacate(path);
        Ok(())
    }

    fn remove_file(&mut self, path: &Path) -> io::Result<()> {
        let (path, thing) = self.find(path, false)?;

        if thing.is_dir() {
            return error(ErrorKind::IsADirectory);
        }

        self.remove(&path, &thing, Operation::RemoveFile(path.clone()))
    }

    fn remove_dir(&mut self, path: &Path) -> io::Result<()> {
        let (path, thing) = self.find(path, false)?;

        if !thing.is_dir() {
            return error(ErrorKind::NotADirectory);
        }

        if !self.is_empty(&path, &thing)? {
            return error(ErrorKind::DirectoryNotEmpty);
        }

        self.remove(&path, &thing, Operation::RemoveDir(path.clone()))
    }

    fn remove_dir_all(&mut self, path: &Path) -> io::Result<()> {
        let (path, thing) = self.find(path, false)?;

        // A symbolic link is removed rather than what it leads to.
        if !matches!(thing.kind(), Kind::Dir | Kind::Symlink) {
            return error(ErrorKind::NotADirectory);
        }

        let deps = vec![self.dep_parent(&path)?.0];

        // Everything in it has to be known, so that something that is saved there
        // later is not removed along with it.
        let mut things = Vec::new();
        let mut queue = vec![(path.clone(), thing)];

        while let Some((at, thing)) = queue.pop() {
            if thing.is_dir() {
                for name in self.children(&at, &thing)?.into_keys() {
                    let child = at.join(name);

                    if let Some(thing) = self.look(&child)? {
                        queue.push((child, thing));
                    }
                }
            }

            things.push((at, thing));
        }

        let mut step = Step::new(Operation::RemoveDirAll(path.clone()), deps);

        for (at, thing) in &things {
            self.dep_names(thing)?;
            self.dep(at, Some(thing));
            step.tree.insert(at.clone(), thing.metadata);
        }

        self.log.push(step);

        for (_, thing) in &things {
            self.touch(thing);
        }

        self.vacate(&path);
        Ok(())
    }

    /// Something was written to the end of a file.
    fn wrote(&mut self, path: &Path, file: &Arc<Mutex<File>>, id: Id, start: usize, end: usize) {
        if let Some(Step {
            part: Some(part), ..
        }) = self.log.last_mut()
            && part.id == id
        {
            part.end = end;
            return;
        }

        let mut step = Step::new(Operation::Write(path.to_owned()), Vec::new());

        step.part = Some(Part {
            file: file.clone(),
            id,
            start,
            end,
        });

        self.log.push(step);
    }

    fn contents(&self, thing: &Thing) -> Contents {
        let source = match &thing.node {
            Node::Base(base) => Source::Base(base.clone()),
            Node::Symlink(_, target) => Source::Symlink(target.clone()),
            Node::File(file) => match &guard(file).data {
                Data::Memory(data) => Source::Memory(data.clone()),
                Data::Base(base, _) => Source::Base(base.clone()),
                Data::Elsewhere(read, _) => Source::Elsewhere(read.clone()),
            },
            Node::Dir(..) | Node::Gone => Source::Dir,
        };

        Contents {
            metadata: self.metadata(thing),
            source,
            base: self.base.clone(),
        }
    }

    fn metadata(&self, thing: &Thing) -> Metadata {
        let mut metadata = thing.metadata;

        if let (Node::Base(..), Some(touched)) = (&thing.node, self.touched.get(&metadata.id)) {
            metadata.changed = metadata.changed.max(*touched);
        }

        metadata
    }

    /// Tell which paths have something that was moved there, and which paths of
    /// the base have something that still is somewhere.
    fn moved(&self) -> (HashSet<PathBuf>, HashSet<PathBuf>) {
        let mut moved = HashSet::new();
        let mut kept = HashSet::new();
        let mut elsewhere = Vec::new();

        for (path, node) in &self.nodes {
            let Node::Base(base) = node else {
                continue;
            };

            // Where it would be if it had not been moved by itself.
            let home = match (path.parent(), path.file_name()) {
                (Some(dir), Some(name)) => match self.place(dir) {
                    Node::Base(dir) => dir.join(name) == *base,
                    _ => false,
                },
                _ => true,
            };

            if home {
                kept.insert(base.clone());
            } else {
                elsewhere.push((path, base));
            }
        }

        // What has ended up with the path that it had goes first.
        elsewhere.sort_by_key(|(path, base)| path != base);

        for (path, base) in elsewhere {
            // If there is a node there it is one of those that are looked at here.
            let there = !self.nodes.contains_key(base)
                && matches!(self.place(base), Node::Base(other) if other == *base);

            // Only one of the names of a file is the one that was moved.
            if !there && kept.insert(base.clone()) {
                moved.insert(path.clone());
            }
        }

        (moved, kept)
    }

    fn changes(&self) -> io::Result<Vec<Change>> {
        let (moved, kept) = self.moved();
        let mut out = Vec::new();

        // Each path along with the one in the base that has what it replaces.
        let root = PathBuf::from("/");
        let mut queue = vec![(root.clone(), Some(root))];

        while let Some((path, base)) = queue.pop() {
            let after = self.look(&path)?;

            let same = match (&after, &base) {
                (Some(after), Some(base)) => {
                    matches!(&after.node, Node::Base(other) if other == base)
                }
                _ => false,
            };

            let mut names = self
                .inside(&path)
                .filter_map(|(inside, _)| {
                    let rest = inside.strip_prefix(&path).ok()?;
                    Some(rest.components().next()?.as_os_str().to_owned())
                })
                .collect::<BTreeSet<_>>();

            // What is in a directory of the base is compared to what is in the same
            // place there, which also goes for one that has been moved.
            let mut inside = match &after {
                Some(Thing {
                    node: Node::Base(base),
                    ..
                }) => Some(base.clone()),
                _ => None,
            };

            if !same {
                let base = base.filter(|base| !kept.contains(base));

                let before = match base {
                    Some(base) => absent(self.base.metadata(&base))?.map(|metadata| {
                        let node = Node::Base(base.clone());
                        (base, Thing { node, metadata })
                    }),
                    None => None,
                };

                let Some(after) = &after else {
                    if let Some((base, before)) = before {
                        out.push(Change {
                            path: base,
                            change: ChangeKind::Removed,
                            before: Some(self.contents(&before)),
                            after: None,
                        });
                    }

                    continue;
                };

                let is_new = matches!(after.node, Node::Dir(..));

                match (before, &after.node) {
                    // It is what is in them that matters.
                    (Some((base, before)), _) if is_new && before.is_dir() => {
                        names.extend(self::names(&*self.base, &base)?);
                        inside = Some(base);
                    }
                    (before, node) => {
                        let before = before.map(|(_, before)| self.contents(&before));
                        let contents = self.contents(after);

                        let change = match (node, &before) {
                            (Node::Base(from), _) if moved.contains(&path) => {
                                Some(ChangeKind::Moved(from.clone()))
                            }
                            (_, Some(before)) if before.is_same(&contents) => None,
                            (_, Some(..)) => Some(ChangeKind::Changed),
                            (_, None) => Some(ChangeKind::Created),
                        };

                        if let Some(change) = change {
                            out.push(Change {
                                path: path.clone(),
                                change,
                                before,
                                after: Some(contents),
                            });
                        }
                    }
                }
            }

            if after.is_some_and(|after| after.is_dir()) {
                queue.extend(names.into_iter().map(|name| {
                    let inside = inside.as_ref().map(|dir| dir.join(&name));
                    (path.join(name), inside)
                }));
            }
        }

        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }
}

fn names(fs: &dyn Filesystem, dir: &Path) -> io::Result<BTreeSet<OsString>> {
    let entries = fs.read_dir(dir)?.into_iter();
    let names = entries.filter_map(|entry| Some(entry.path.file_name()?.to_owned()));
    Ok(names.collect())
}

impl Contents {
    /// What is known about it.
    pub fn metadata(&self) -> Metadata {
        self.metadata
    }

    /// Open a file.
    pub fn open(&self) -> io::Result<Box<dyn ReadFile>> {
        match (&self.source, self.metadata.kind) {
            (_, Kind::Dir) => error(ErrorKind::IsADirectory),
            (_, Kind::Symlink) => error(ErrorKind::InvalidInput),
            (Source::Memory(data), _) => Ok(read(data)),
            (Source::Elsewhere(read), _) => Ok(Box::new(Cursor::new(read()?))),
            (Source::Base(path), _) => self.base.open(path),
            _ => error(ErrorKind::InvalidInput),
        }
    }

    /// Where a symbolic link leads.
    pub fn target(&self) -> io::Result<PathBuf> {
        match &self.source {
            Source::Symlink(target) => Ok(target.clone()),
            Source::Base(path) => self.base.read_link(path),
            _ => error(ErrorKind::InvalidInput),
        }
    }

    /// Anything that can't be read is taken to be different.
    fn is_same(&self, other: &Self) -> bool {
        let (a, b) = (&self.metadata, &other.metadata);

        match (a.kind, b.kind) {
            (Kind::Dir, Kind::Dir) => true,
            (Kind::Symlink, Kind::Symlink) => {
                matches!((self.target(), other.target()), (Ok(a), Ok(b)) if a == b)
            }
            (Kind::File, Kind::File) => {
                a.id == b.id
                    || (a.size, a.executable) == (b.size, b.executable)
                        && self.has_same_data(other).unwrap_or(false)
            }
            _ => a.id == b.id,
        }
    }

    fn has_same_data(&self, other: &Self) -> io::Result<bool> {
        const CHUNK: u64 = 64 * 1024;

        let (mut a, mut b) = (self.open()?, other.open()?);
        let (mut x, mut y) = (Vec::new(), Vec::new());

        loop {
            x.clear();
            y.clear();
            a.by_ref().take(CHUNK).read_to_end(&mut x)?;
            b.by_ref().take(CHUNK).read_to_end(&mut y)?;

            if x != y {
                return Ok(false);
            }

            if x.is_empty() {
                return Ok(true);
            }
        }
    }
}

impl Change {
    /// What it is, or was if it is removed.
    pub fn kind(&self) -> Option<Kind> {
        let contents = self.after.as_ref().or(self.before.as_ref())?;
        Some(contents.metadata.kind)
    }
}

fn read(data: &Arc<Vec<u8>>) -> Box<dyn ReadFile> {
    struct Shared(Arc<Vec<u8>>);

    impl AsRef<[u8]> for Shared {
        fn as_ref(&self) -> &[u8] {
            &self.0
        }
    }

    Box::new(Cursor::new(Shared(data.clone())))
}

impl StagedFs {
    /// Construct a filesystem with nothing staged.
    pub fn new(base: Arc<dyn Filesystem>) -> Self {
        Self {
            state: Arc::new(Mutex::new(State::new(base.clone()))),
            base,
        }
    }

    /// The filesystem below.
    pub fn base(&self) -> &Arc<dyn Filesystem> {
        &self.base
    }

    /// Create a file of a known size without holding on to what is in it, which
    /// is read from somewhere else than this filesystem.
    pub fn create_from(
        &self,
        path: &Path,
        executable: bool,
        size: u64,
        read: Elsewhere,
    ) -> io::Result<()> {
        let mut state = guard(&self.state);
        let (path, file) = state.create(path, executable, Data::Elsewhere(read, size))?;
        let id = guard(&file).id;
        state.wrote(&path, &file, id, 0, 0);
        Ok(())
    }

    /// What applying everything that is staged would change, by path. This is how
    /// things would end up, and not what is done to get there.
    pub fn changes(&self) -> io::Result<Vec<Change>> {
        guard(&self.state).changes()
    }

    /// Everything that applying what is staged would do, in order.
    pub fn operations(&self) -> Vec<Operation> {
        let state = guard(&self.state);
        state.log.iter().map(|s| s.operation.clone()).collect()
    }

    /// Do everything that has been staged, in the order it was staged.
    ///
    /// This stops at the first thing that can't be done. If something that is
    /// depended on has been changed by something else, nothing is done at all
    /// unless that happens while this is running. Nothing is staged after this,
    /// whether it fails or not, and files that still are open can't be written
    /// to.
    pub fn apply(&self) -> Result<(), ApplyError> {
        // Held until the end, so that nobody sees half of it.
        let mut state = guard(&self.state);
        let staged = std::mem::replace(&mut *state, State::new(self.base.clone()));
        let mut apply = Apply::new(&*self.base, &staged.log);

        let conflict = apply.conflict(&staged);
        let mut applied = Vec::new();

        for (index, step) in staged.log.into_iter().enumerate() {
            let result = match &conflict {
                Some((at, _)) if *at != index => continue,
                Some((_, path)) => Err(Reason::Changed(path.clone())),
                None => apply.step(&step),
            };

            if let Err(reason) = result {
                return Err(ApplyError {
                    operation: step.operation,
                    applied,
                    reason,
                });
            }

            applied.push(step.operation);
        }

        Ok(())
    }
}

struct Apply<'a> {
    base: &'a dyn Filesystem,
    /// What the things that were created turned out to be, by what identified
    /// them while they were staged, and whether more than that is known.
    made: HashMap<Id, (Metadata, bool)>,
    /// What has been given other names, so that [`Metadata::changed`] no longer
    /// is what it was.
    renamed: HashSet<Id>,
    /// Those that there is more to write to.
    open: HashMap<Id, Box<dyn WriteFile>>,
    /// How many more times something is written to a file.
    writes: HashMap<Id, usize>,
}

impl<'a> Apply<'a> {
    fn new(base: &'a dyn Filesystem, log: &[Step]) -> Self {
        let mut writes = HashMap::<_, usize>::new();

        for part in log.iter().filter_map(|step| step.part.as_ref()) {
            let count = writes.entry(part.id).or_default();
            *count = count.saturating_add(1);
            guard(&part.file).applied = true;
        }

        Self {
            base,
            made: HashMap::new(),
            renamed: HashSet::new(),
            open: HashMap::new(),
            writes,
        }
    }

    /// Find the first step that depends on something in the base that has been
    /// changed. What can't be looked at is left for the step to fail on.
    fn conflict(&self, staged: &State) -> Option<(usize, PathBuf)> {
        let seen = staged.seen.iter().filter(|(path, (metadata, _))| {
            absent(self.base.metadata(path))
                .is_ok_and(|found| !self.is_same(metadata.as_ref(), found.as_ref()))
        });

        let listed = staged.listed.iter().filter(|(path, (had, _))| {
            absent(names(self.base, path)).is_ok_and(|found| found.as_ref() != Some(had))
        });

        seen.map(|(path, (_, step))| (*step, path))
            .chain(listed.map(|(path, (_, step))| (*step, path)))
            .min()
            .map(|(step, path)| (step, path.clone()))
    }

    fn is_same(&self, was: Option<&Metadata>, found: Option<&Metadata>) -> bool {
        let (was, found) = match (was, found) {
            (Some(was), Some(found)) => (was, found),
            (None, None) => return true,
            _ => return false,
        };

        let (was, known, strict) = match self.made.get(&was.id) {
            Some((made, known)) => (made, *known, false),
            None => (was, true, !self.renamed.contains(&was.id)),
        };

        // What is in a directory is not a part of it.
        (was.kind, was.id) == (found.kind, found.id)
            && (was.kind != Kind::File
                || !known
                || (was.size, was.executable, was.modified)
                    == (found.size, found.executable, found.modified)
                    && (!strict || was.changed == found.changed))
    }

    fn check(&self, path: &Path, was: Option<&Metadata>) -> Result<(), Reason> {
        let found = absent(self.base.metadata(path)).map_err(Reason::Failed)?;

        if !self.is_same(was, found.as_ref()) {
            return Err(Reason::Changed(path.to_owned()));
        }

        Ok(())
    }

    /// Make sure that a directory has exactly what it had.
    fn check_tree(&self, root: &Path, tree: &BTreeMap<PathBuf, Metadata>) -> Result<(), Reason> {
        let mut queue = vec![root.to_owned()];
        let mut found = HashSet::new();

        while let Some(path) = queue.pop() {
            let was = tree.get(&path);

            if was.is_none() {
                return Err(Reason::Changed(path));
            }

            self.check(&path, was)?;

            if was.is_some_and(|was| was.kind == Kind::Dir) {
                let names = names(self.base, &path).map_err(Reason::Failed)?;
                queue.extend(names.into_iter().map(|name| path.join(name)));
            }

            found.insert(path);
        }

        match tree.keys().find(|path| !found.contains(*path)) {
            Some(path) => Err(Reason::Changed(path.clone())),
            None => Ok(()),
        }
    }

    fn step(&mut self, step: &Step) -> Result<(), Reason> {
        for dep in &step.deps {
            self.check(&dep.path, dep.metadata.as_ref())?;
        }

        if let Operation::RemoveDirAll(path) = &step.operation {
            self.check_tree(path, &step.tree)?;
        }

        self.perform(step).map_err(Reason::Failed)?;

        let deps = step.deps.iter().filter_map(|dep| dep.metadata.as_ref());
        let touched = deps.chain(step.tree.values());
        let touched = touched.filter(|metadata| metadata.kind == Kind::File);

        // Copying something does nothing to it.
        if !matches!(step.operation, Operation::Copy { .. }) {
            self.renamed.extend(touched.map(|metadata| metadata.id));
        }

        Ok(())
    }

    fn perform(&mut self, step: &Step) -> io::Result<()> {
        let base = self.base;

        let made = match &step.operation {
            Operation::CreateDir(path) => {
                base.create_dir_all(path)?;
                path
            }
            Operation::Create { path, executable } => {
                let mut file = base.create(path, *executable)?;

                match step.made {
                    Some(id) if self.writes.contains_key(&id) => {
                        self.open.insert(id, file);
                    }
                    _ => file.flush()?,
                }

                path
            }
            Operation::Write(path) => return self.write(path, step),
            Operation::Symlink { target, path } => {
                base.symlink(target, path)?;
                path
            }
            Operation::Copy { from, to } => {
                base.copy(from, to)?;
                to
            }
            Operation::HardLink { original, path } => return base.hard_link(original, path),
            Operation::Rename { from, to } => return base.rename(from, to),
            Operation::Exchange(a, b) => return base.exchange(a, b),
            Operation::RemoveFile(path) => return base.remove_file(path),
            Operation::RemoveDir(path) => return base.remove_dir(path),
            Operation::RemoveDirAll(path) => return base.remove_dir_all(path),
        };

        if let Some(id) = step.made {
            let known = !self.open.contains_key(&id);
            self.made.insert(id, (base.metadata(made)?, known));
        }

        Ok(())
    }

    fn write(&mut self, path: &Path, step: &Step) -> io::Result<()> {
        let Some(Part {
            file,
            id,
            start,
            end,
        }) = &step.part
        else {
            return Ok(());
        };

        let data = guard(file).data.clone();

        // All of it is written at once if it is from elsewhere.
        let (data, part) = match data {
            Data::Memory(data) => (data, *start..*end),
            Data::Elsewhere(read, _) => {
                let data = read()?;
                let end = data.len();
                (Arc::new(data), 0..end)
            }
            Data::Base(..) => return error(ErrorKind::InvalidInput),
        };

        let (Some(mut out), Some(data)) = (self.open.remove(id), data.get(part)) else {
            return error(ErrorKind::InvalidInput);
        };

        out.write_all(data)?;

        if let Some(left) = self.writes.get_mut(id) {
            *left = left.saturating_sub(1);

            if *left > 0 {
                self.open.insert(*id, out);
                return Ok(());
            }
        }

        out.flush()?;
        drop(out);

        // It can have another name by now, and then this is not it.
        if let (Some((made, known)), Some(found)) =
            (self.made.get_mut(id), absent(self.base.metadata(path))?)
            && made.id == found.id
        {
            (*made, *known) = (found, true);
        }

        Ok(())
    }
}

impl Filesystem for StagedFs {
    fn capabilities(&self, path: &Path) -> io::Result<Capabilities> {
        let thing = guard(&self.state).find(path, true)?.1;

        match &thing.node {
            Node::Base(base) => self.base.capabilities(base),
            // It is new, even if it is a copy of something that has them.
            _ => Ok(Capabilities::NONE),
        }
    }

    fn metadata(&self, path: &Path) -> io::Result<Metadata> {
        let mut state = guard(&self.state);
        let (_, thing) = state.find(path, false)?;
        Ok(state.metadata(&thing))
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        let mut state = guard(&self.state);
        let (_, thing) = state.find(path, false)?;
        state.target(&thing)
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        Ok(guard(&self.state).find(path, true)?.0)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        let mut state = guard(&self.state);
        let (real, dir) = state.find(path, true)?;

        if !dir.is_dir() {
            return error(ErrorKind::NotADirectory);
        }

        let children = state.children(&real, &dir)?.into_iter();

        Ok(children
            .map(|(name, kind)| DirEntry {
                path: path.join(name),
                kind,
            })
            .collect())
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        guard(&self.state).create_dir_all(path)
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn ReadFile>> {
        let contents = {
            let mut state = guard(&self.state);
            let (_, thing) = state.find(path, true)?;
            state.contents(&thing)
        };

        contents.open()
    }

    fn create(&self, path: &Path, executable: bool) -> io::Result<Box<dyn WriteFile>> {
        let data = Data::Memory(Arc::default());
        let (path, file) = guard(&self.state).create(path, executable, data)?;

        Ok(Box::new(Writer {
            state: self.state.clone(),
            file,
            path,
        }))
    }

    fn symlink(&self, target: &Path, path: &Path) -> io::Result<()> {
        guard(&self.state).symlink(target, path)
    }

    fn hard_link(&self, original: &Path, path: &Path) -> io::Result<()> {
        guard(&self.state).hard_link(original, path)
    }

    fn copy(&self, from: &Path, to: &Path) -> io::Result<()> {
        guard(&self.state).copy(from, to)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        guard(&self.state).rename(from, to)
    }

    fn exchange(&self, a: &Path, b: &Path) -> io::Result<()> {
        guard(&self.state).exchange(a, b)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        guard(&self.state).remove_file(path)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        guard(&self.state).remove_dir(path)
    }

    fn remove_dir_all(&self, path: &Path) -> io::Result<()> {
        guard(&self.state).remove_dir_all(path)
    }

    fn try_lock(&self, path: &Path) -> io::Result<Option<Lock>> {
        self.base.try_lock(path)
    }

    fn lock(&self, path: &Path) -> io::Result<Lock> {
        self.base.lock(path)
    }
}

struct Writer {
    state: Arc<Mutex<State>>,
    file: Arc<Mutex<File>>,
    /// What it was created as.
    path: PathBuf,
}

impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }

        // Always in this order.
        let mut state = guard(&self.state);
        let mut file = guard(&self.file);

        if file.applied {
            return Err(io::Error::other("the file has already been applied"));
        }

        let data = match &mut file.data {
            Data::Memory(data) => data,
            Data::Base(..) | Data::Elsewhere(..) => return error(ErrorKind::InvalidInput),
        };

        let start = data.len();
        Arc::make_mut(data).extend_from_slice(buf);
        let end = data.len();

        file.modified = now();
        file.changed = file.modified;
        state.wrote(&self.path, &self.file, file.id, start, end);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl fmt::Display for Operation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CreateDir(path) | Self::Create { path, .. } => {
                write!(f, "creating {}", path.display())
            }
            Self::Write(path) => write!(f, "writing {}", path.display()),
            Self::Symlink { target, path } => {
                write!(f, "linking {} to {}", path.display(), target.display())
            }
            Self::HardLink { original, path } => {
                write!(f, "linking {} to {}", path.display(), original.display())
            }
            Self::Copy { from, to } => {
                write!(f, "copying {} to {}", from.display(), to.display())
            }
            Self::Rename { from, to } => {
                write!(f, "moving {} to {}", from.display(), to.display())
            }
            Self::Exchange(a, b) => {
                write!(f, "exchanging {} and {}", a.display(), b.display())
            }
            Self::RemoveFile(path) | Self::RemoveDir(path) | Self::RemoveDirAll(path) => {
                write!(f, "removing {}", path.display())
            }
        }
    }
}

impl fmt::Display for ApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.operation.fmt(f)
    }
}

impl std::error::Error for ApplyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.reason {
            Reason::Failed(error) => Some(error),
            reason => Some(reason),
        }
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Changed(path) => write!(f, "{} was changed in the meantime", path.display()),
            Self::Failed(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for Reason {}
