//! Where the symbolic links and scripts that stuva makes lead.

use std::path::{Component, Path, PathBuf};

use terrarium::Filesystem;

use crate::dirs::Dirs;

/// Makes links to what is in packages, and tells where those that there are lead.
///
/// They are relative if both they and the packages are in the home directory, so
/// that they still lead to the same thing if that is moved. For any other both
/// can be moved on their own. The same goes for the paths in scripts.
pub struct Links<'a> {
    fs: &'a Filesystem,
    dirs: &'a Dirs,
    home: Option<PathBuf>,
    packages: PathBuf,
}

impl<'a> Links<'a> {
    pub fn new(fs: &'a Filesystem, dirs: &'a Dirs) -> Self {
        Self {
            fs,
            dirs,
            home: dirs.home.as_deref().map(|home| real(fs, home)),
            packages: real(fs, &dirs.packages),
        }
    }

    /// What a link at `path` is to have in it to lead to `target`.
    pub fn target(&self, path: &Path, target: &Path) -> PathBuf {
        self.relative(path, target)
            .unwrap_or_else(|| target.to_owned())
    }

    fn relative(&self, path: &Path, target: &Path) -> Option<PathBuf> {
        let from = self.parent_in_home(path)?;

        // Links further in are left for when it is followed, such as `current`.
        let to = self
            .packages
            .join(target.strip_prefix(&self.dirs.packages).ok()?);
        let to = to.strip_prefix(self.home.as_deref()?).ok()?;

        let same = from
            .components()
            .zip(to.components())
            .take_while(|(a, b)| a == b)
            .count();

        let up = from.components().skip(same).map(|_| Component::ParentDir);
        Some(up.chain(to.components().skip(same)).collect())
    }

    /// The directory that `path` is in, relative to the home directory. There is
    /// none unless the packages are in there as well, and what is at `path` has
    /// full paths in it then.
    fn parent_in_home(&self, path: &Path) -> Option<PathBuf> {
        let home = self.home.as_deref()?;
        let from = real(self.fs, path.parent()?);
        let from = from.strip_prefix(home).ok()?;
        self.packages.starts_with(home).then(|| from.to_owned())
    }

    /// The path of the home directory, relative to the one that a script at
    /// `path` is in. This is `None` if the script is to have full paths in it.
    pub fn up(&self, path: &Path) -> Option<PathBuf> {
        let from = self.parent_in_home(path)?;
        let up = from.components().map(|_| Component::ParentDir);
        let here = from.as_os_str().is_empty().then_some(Component::CurDir);
        Some(here.into_iter().chain(up).collect())
    }

    /// The path of something in the home directory, relative to that.
    pub fn in_home(&self, path: &Path) -> Option<PathBuf> {
        let home = self.home.as_deref()?;
        let prefixes = real(self.fs, &self.dirs.prefixes);

        // Links that the user has made further in are left as they are, since what
        // they lead to can be changed.
        [
            (self.dirs.packages.as_path(), self.packages.as_path()),
            (&self.dirs.prefixes, &prefixes),
            (self.dirs.home.as_deref()?, home),
            (home, home),
        ]
        .into_iter()
        .find_map(|(dir, real)| {
            let path = real.join(path.strip_prefix(dir).ok()?);
            let rest = path.strip_prefix(home).ok()?;
            let mut parts = rest.components().peekable();

            // These could lead out of it.
            let is_inside =
                parts.peek().is_some() && parts.all(|part| matches!(part, Component::Normal(_)));

            is_inside.then(|| rest.to_owned())
        })
    }

    /// Whether two paths are the same once links have been resolved.
    pub fn is_same(&self, a: &Path, b: &Path) -> bool {
        real(self.fs, a) == real(self.fs, b)
    }

    /// The full path of what a link at `path` leads to if `target` is what it has
    /// in it, by the path that packages have in [`Dirs`].
    pub fn leads_to(&self, path: &Path, target: &Path) -> PathBuf {
        if target.is_absolute() {
            return target.to_owned();
        }

        let mut out = path
            .parent()
            .map(|parent| real(self.fs, parent))
            .unwrap_or_default();

        for component in target.components() {
            match component {
                Component::ParentDir => _ = out.pop(),
                Component::CurDir => {}
                component => out.push(component),
            }
        }

        match out.strip_prefix(&self.packages) {
            Ok(rest) => self.dirs.packages.join(rest),
            Err(..) => out,
        }
    }
}

/// A path without any links in it, as far as there is something at it.
fn real(fs: &Filesystem, path: &Path) -> PathBuf {
    path.ancestors()
        .find_map(|there| {
            let real = fs.canonicalize(there).ok()?;
            let rest = path.strip_prefix(there).ok()?;

            Some(if rest.as_os_str().is_empty() {
                real
            } else {
                real.join(rest)
            })
        })
        .unwrap_or_else(|| path.to_owned())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use terrarium::{Filesystem, Memory};

    use super::Links;
    use crate::config::Config;
    use crate::dirs::Dirs;
    use crate::system::Env;

    fn dirs(home: Option<&str>, data: Option<&str>) -> Dirs {
        let mut env = Env::default();
        env.home = home.map(PathBuf::from);

        if let Some(data) = data {
            env.set("XDG_DATA_HOME", data);
            env.set("XDG_CACHE_HOME", "/cache");
            env.set("XDG_CONFIG_HOME", "/config");
        }

        Dirs::new(&env, &Config::default()).unwrap()
    }

    /// Link to something at `path`, with the given links to directories there
    /// before that.
    #[track_caller]
    fn check(dirs: &Dirs, path: &str, existing: &[(&str, &str)], expected: &str) {
        let memory = Memory::new();
        let fs: &Filesystem = &memory.clone().into();

        for (path, target) in existing {
            let path = Path::new(path);
            fs.create_dir_all(Path::new(target)).unwrap();
            fs.create_dir_all(path.parent().unwrap()).unwrap();
            fs.symlink(Path::new(target), path).unwrap();
        }

        let path = Path::new(path);
        let program = dirs.current("a").join("bin/a");
        let target = Links::new(fs, dirs).target(path, &program);
        assert_eq!(target, Path::new(expected));

        fs.create_dir_all(&dirs.packages).unwrap();
        fs.create_dir_all(path.parent().unwrap()).unwrap();
        memory.put(&program, b"a").unwrap();
        fs.symlink(&target, path).unwrap();
        assert_eq!(fs.read(path).unwrap(), b"a");

        // It does not matter which way it leads there.
        let links = Links::new(fs, dirs);
        assert_eq!(links.target(path, &program), target);
        assert_eq!(links.leads_to(path, &target), program);
        assert_eq!(links.leads_to(path, &program), program);
    }

    #[test]
    fn in_the_home_directory() {
        let dirs = dirs(Some("/h"), None);
        let program = "stuva/packages/a/current/bin/a";

        for (path, up) in [
            ("/h/.local/bin/a", "../share"),
            ("/h/.local/share/man/man1/a.1", "../.."),
            ("/h/a", ".local/share"),
        ] {
            check(&dirs, path, &[], &format!("{up}/{program}"));
        }
    }

    #[test]
    fn through_other_links() {
        let dirs = dirs(Some("/h"), None);
        let path = "/h/.local/bin/a";
        let program = "stuva/packages/a/current/bin/a";
        let full = format!("/h/.local/share/{program}");

        // Where what is above it is another directory.
        let bin = ("/h/.local/bin", "/h/my/own/bin");
        let expected = format!("../../../.local/share/{program}");
        check(&dirs, path, &[bin], &expected);

        let share = ("/h/.local/share", "/h/data");
        check(&dirs, path, &[share], &format!("../../data/{program}"));

        let home = ("/h", "/var/home/h");
        check(&dirs, path, &[home], &format!("../share/{program}"));

        // Only one of them is moved along with the home directory.
        check(&dirs, path, &[("/h/.local/bin", "/opt/bin")], &full);
        check(&dirs, path, &[("/h/.local/share", "/mnt/share")], &full);
    }

    #[test]
    fn outside_of_the_home_directory() {
        let full = "/data/stuva/packages/a/current/bin/a";
        check(&dirs(Some("/h"), Some("/data")), "/h/bin/a", &[], full);
        check(&dirs(Some("/h"), Some("/data")), "/data/bin/a", &[], full);
        check(&dirs(None, Some("/data")), "/data/bin/a", &[], full);
    }

    #[test]
    fn to_something_else() {
        let memory = Memory::new();
        let dirs = dirs(Some("/h"), None);
        let filesystem = memory.clone().into();
        let links = Links::new(&filesystem, &dirs);
        let path = Path::new("/h/.local/bin/a");

        for (target, expected) in [
            ("b", "/h/.local/bin/b"),
            ("./b", "/h/.local/bin/b"),
            ("../../../../../b", "/b"),
            ("/usr/bin/b", "/usr/bin/b"),
        ] {
            let found = links.leads_to(path, Path::new(target));
            assert_eq!(found, Path::new(expected), "{target}");
        }
    }
}
