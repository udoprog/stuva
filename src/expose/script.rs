//! Writing paths in scripts so that they still are right after everything has
//! been moved along with the script.

use std::path::{Path, PathBuf};

use super::links::Links;
use super::quote_path;
use crate::error::Result;

/// Has what finds the directory that paths in a script are relative to.
const FIND: &str = include_str!("find.sh");

/// Comes before how far up from the script that directory is.
const UP: &str = "stuva_dir=$(stuva_find ";

/// Comes before each path which is relative to it.
const RELATIVE: &str = "$stuva_dir/";

/// What is run by scripts that do nothing about it other than that.
pub const PROGRAM: &str = "stuva_program";

/// What a script needs, by the variables that it has for them. The first is what
/// it runs.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Finds(Vec<(&'static str, PathBuf)>);

impl Finds {
    /// Whether the script that is at `path` leads to the same things, whichever
    /// version of stuva it is from.
    pub fn is_same(&self, links: &Links<'_>, path: &Path, script: &str) -> bool {
        self.0.iter().enumerate().all(|(n, (name, expected))| {
            // Earlier versions did not have all of them.
            let Some(value) = value(script, name) else {
                return n != 0;
            };

            if let Some(rest) = value.strip_prefix(RELATIVE) {
                return relative(script, rest)
                    .is_some_and(|to| links.is_same(&links.leads_to(path, &to), expected));
            }

            unquote(value).is_some_and(|value| Path::new(&value) == expected)
        })
    }
}

/// What comes after where a variable is set in a script.
fn value<'a>(script: &'a str, name: &str) -> Option<&'a str> {
    let after = |start: &str| Some(script.split_once(&format!("\n{start}"))?.1);

    // This had no variable in earlier versions.
    after(&format!("{name}=")).or_else(|| after("exec ").filter(|_| name == PROGRAM))
}

/// A path from the directory that a script is in, where `rest` is what it has
/// after that of [`UP`].
fn relative(script: &str, rest: &str) -> Option<PathBuf> {
    let (_, up) = script.split_once(UP)?;
    let (up, _) = up.split_once(')')?;
    Some(Path::new(up).join(unquote(rest)?))
}

/// The inverse of [`quote_path`] for what `text` starts with.
fn unquote(text: &str) -> Option<String> {
    let mut rest = text.strip_prefix('\'')?;
    let mut out = String::new();

    loop {
        let (part, after) = rest.split_once('\'')?;
        out.push_str(part);

        let Some(after) = after.strip_prefix(r"\''") else {
            return Some(out);
        };

        out.push('\'');
        rest = after;
    }
}

/// Sets variables in a script to the paths of things.
pub struct Finder<'a> {
    links: &'a Links<'a>,
    /// How far up from the script the home directory is, if paths in there are
    /// to be relative.
    up: Option<PathBuf>,
    lines: String,
    finds: Finds,
}

impl<'a> Finder<'a> {
    /// For a script which is going to be at `path`.
    pub fn new(links: &'a Links<'a>, path: &Path) -> Self {
        Self {
            links,
            up: links.up(path),
            lines: String::new(),
            finds: Finds::default(),
        }
    }

    /// Set the variable `name` to a path. The first one has to be what the script
    /// runs.
    pub fn set(&mut self, name: &'static str, path: &Path) -> Result<()> {
        let inside = self.up.as_ref().and_then(|_| self.links.in_home(path));

        let value = match inside {
            Some(rest) => format!("{RELATIVE}{}", quote_path(&rest)?),
            None => quote_path(path)?,
        };

        self.lines.push_str(&format!("{name}={value}\n"));
        self.finds.0.push((name, path.to_owned()));
        Ok(())
    }

    /// Add a line which has no path in it.
    pub fn line(&mut self, line: &str) {
        self.lines.push_str(line);
        self.lines.push('\n');
    }

    /// The lines to have in the script, and what there is to know about them.
    ///
    /// These stop the script if what it runs is missing, before it makes anything
    /// such as a prefix.
    pub fn finish(self) -> (String, Finds) {
        let Self {
            up, lines, finds, ..
        } = self;

        let mut out = String::new();

        if let Some(up) = up {
            let up = up.display();

            // There is nothing but a slash if it is the root.
            out.push_str(&format!(
                "{FIND}\n{UP}{up}) || exit 127\nstuva_dir=${{stuva_dir%/}}\n"
            ));
        }

        out.push_str(&lines);

        if let Some((name, _)) = finds.0.first() {
            out.push_str(&format!(
                r#"
if ! [ -e "${name}" ]; then
    printf '%s\n' "$0: ${name} is missing, which \`stuva verify\` corrects if it has been moved" >&2
    exit 127
fi
"#
            ));
        }

        (out, finds)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tempfile::TempDir;
    use terrarium::{Memory, Real};

    use super::{Finder, Finds, unquote};
    use crate::config::Config;
    use crate::dirs::{Dirs, Prefix};
    use crate::expose::links::Links;
    use crate::expose::{With, quote_shell, wine, wine_wrapper, wrapper};
    use crate::system::Env;
    use crate::wine::Runner;

    /// Has everything in it that means something to a shell.
    const ODD: &str = "it's $HOME \"a\" `b` \\c *";

    /// Where scripts are, in the home directory.
    const BIN: &str = ".local/bin";

    fn dirs(home: Option<&Path>, vars: &[(&str, &Path)]) -> Dirs {
        let mut env = Env::default();
        env.home = home.map(Path::to_owned);

        for (name, value) in vars {
            env.set(*name, *value);
        }

        Dirs::new(&env, &Config::default()).unwrap()
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A program which tells where it is, what it is run with, what directory it
    /// is run in and which variables it has that are for the script.
    fn program(path: &Path) {
        write(
            path,
            "#!/bin/sh\nprintf '%s\\n' \"$0|${WINEPREFIX:-none}|$PWD|$(env | grep -c -e ^stuva_ -e ^file= -e ^link=)|$*\"\n",
        );
    }

    /// What such a program tells.
    fn told(program: &Path, prefix: Option<&Path>, dir: &Path, args: &str) -> String {
        let prefix = prefix.map_or("none".into(), |prefix| prefix.display().to_string());
        let (program, dir) = (program.display(), dir.display());
        format!("{program}|{prefix}|{dir}|0|{args}\n")
    }

    /// The shells to try, since what `sh` is differs between systems.
    fn shells() -> impl Iterator<Item = &'static str> {
        ["/bin/sh", "/bin/dash", "/bin/bash"]
            .into_iter()
            .filter(|shell| Path::new(shell).exists())
    }

    /// A home directory with scripts in it that are run for real.
    struct Home {
        _dir: TempDir,
        /// Without any links in it.
        root: PathBuf,
        home: PathBuf,
    }

    impl Home {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let home = root.join(ODD);
            fs::create_dir_all(&home).unwrap();
            Self {
                _dir: dir,
                root,
                home,
            }
        }

        fn rename(&mut self, name: &str) {
            let to = self.root.join(name);
            fs::rename(&self.home, &to).unwrap();
            self.home = to;
        }

        fn path(&self, path: &str) -> PathBuf {
            self.home.join(path)
        }

        fn dirs(&self) -> Dirs {
            dirs(Some(&self.home), &[])
        }

        /// The program of a package in the home directory.
        fn program(&self) -> PathBuf {
            let path = self.dirs().current("a").join(ODD);
            program(&path);
            path
        }

        /// Write each kind of script for a program, and return their names.
        fn generate(
            &self,
            dirs: &Dirs,
            program: &Path,
            prefix: &Prefix,
            chosen: &Path,
        ) -> [&'static str; 3] {
            let filesystem = Real::new().into();
            let links = Links::new(&filesystem, dirs);
            let runner = Runner::from_text(chosen.to_str().unwrap()).unwrap();

            let empty = BTreeMap::new();
            let with = With {
                command: "a",
                chosen: Some(&runner),
                default: None,
                prefix,
                env: &empty,
            };

            let names = ["plain", "script", "wine"];
            let [a, b, c] = names.map(|name| self.path(BIN).join(name));
            let finder = |path| Finder::new(&links, path);

            for (path, result) in [
                (&a, wrapper(finder(&a), "a", program, &empty)),
                (&b, wine_wrapper(finder(&b), "a", program, prefix, &empty)),
                (&c, wine(finder(&c), "a", program, true, &with)),
            ] {
                let (text, finds) = result.unwrap();
                assert!(text.contains("\n# stuva-package: a\n"), "{text}");
                assert!(finds.is_same(&links, path, &text), "{text}");
                write(path, &text);
            }

            names
        }
    }

    /// Run a script in a directory with nothing but the given variables. Returns
    /// what it says, or the code that it exits with and why.
    fn run_in(dir: &Path, script: &str, vars: &[(&str, &Path)]) -> Result<String, (i32, String)> {
        let mut results = shells().map(|shell| {
            let output = Command::new(shell)
                .arg(script)
                .args(["1 2", "3"])
                .current_dir(dir)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .envs(vars.iter().copied())
                .output()
                .unwrap();

            let stderr = String::from_utf8(output.stderr).unwrap();

            if output.status.success() {
                assert_eq!(stderr, "", "{shell}");
                Ok(String::from_utf8(output.stdout).unwrap())
            } else {
                assert!(output.stdout.is_empty(), "{shell}");
                Err((output.status.code().unwrap(), stderr))
            }
        });

        let first = results.next().unwrap();

        for other in results {
            assert_eq!(other, first);
        }

        first
    }

    fn run(script: &Path, vars: &[(&str, &Path)]) -> Result<String, (i32, String)> {
        run_in(Path::new("/"), script.to_str().unwrap(), vars)
    }

    #[test]
    fn programs_are_found_from_the_script() {
        let mut home = Home::new();
        let source = home.program();
        let prefix = home.dirs().prefix("a");
        home.generate(&home.dirs(), &source, &prefix, &source);
        let source = source.strip_prefix(&home.home).unwrap().to_owned();
        let root = home.root.to_str().unwrap().to_owned();

        for name in ["plain", "script"] {
            let text = fs::read_to_string(home.path(BIN).join(name)).unwrap();
            assert!(!text.contains(&root), "{text}");
        }

        // Has the same package, which is not the one that is to be used.
        let other = home.root.join("other");
        program(&other.join(&source));
        let data = other.join(".local/share");

        for name in ["moved", ODD] {
            let expected = told(&home.home.join(&source), None, Path::new("/"), "1 2 3");
            let script = home.path(BIN).join("plain");

            for vars in [
                &[][..],
                &[("HOME", home.home.as_path())],
                &[("HOME", &other)],
                &[("HOME", &other), ("XDG_DATA_HOME", &data)],
                &[("HOME", Path::new("")), ("XDG_DATA_HOME", Path::new("."))],
                &[("CDPATH", &home.home)],
            ] {
                assert_eq!(run(&script, vars).as_ref(), Ok(&expected), "{vars:?}");
            }

            home.rename(name);
        }
    }

    #[test]
    fn scripts_can_be_run_in_any_way() {
        let home = Home::new();
        let source = home.program();
        let prefix = home.dirs().prefix("a");
        home.generate(&home.dirs(), &source, &prefix, &source);

        let bin = home.path(BIN);
        fs::rename(bin.join("plain"), bin.join("-n")).unwrap();
        let links = home.root.join("links/in here");
        fs::create_dir_all(links.join("-d")).unwrap();

        for (target, path) in [
            (bin.join("-n"), "full"),
            (PathBuf::from("full"), "again"),
            (PathBuf::from("../again"), "-d/up"),
            (bin.clone(), "bin"),
            (PathBuf::from("bin/-n"), "through"),
        ] {
            symlink(target, links.join(path)).unwrap();
        }

        let full = bin.join("-n");
        let full = full.to_str().unwrap();

        for (dir, scripts) in [
            (&bin, &[full, "./-n", "../bin/-n"][..]),
            (
                &links,
                &[
                    "full",
                    "./again",
                    "./-d/up",
                    "bin/-n",
                    "through",
                    "bin/../bin/-n",
                ],
            ),
        ] {
            for script in scripts {
                let expected = told(&source, None, dir, "1 2 3");

                for vars in [&[][..], &[("CDPATH", home.root.as_path())]] {
                    let output = run_in(dir, script, vars);
                    assert_eq!(output.as_ref(), Ok(&expected), "{script}");
                }
            }
        }

        // Without a slash, and starting with what looks like an option.
        for (dir, script) in [(&bin, "-n"), (&links, "-d/up")] {
            for shell in shells() {
                let output = Command::new(shell)
                    .args(["--", script])
                    .current_dir(dir)
                    .output()
                    .unwrap();
                let output = String::from_utf8(output.stdout).unwrap();
                let expected = told(&source, None, dir, "");
                let until = |text: &str| text.split('|').next().unwrap().to_owned();
                assert_eq!(until(&output), until(&expected), "{shell}: {script}");
            }
        }

        // The way that programs are run.
        let output = Command::new("again")
            .env("PATH", format!("{}:/usr/bin:/bin", links.display()))
            .current_dir("/")
            .output()
            .unwrap();
        let output = String::from_utf8(output.stdout).unwrap();
        assert!(output.starts_with(source.to_str().unwrap()), "{output}");
    }

    #[test]
    fn prefixes_and_choices_are_found_from_the_script() {
        let mut home = Home::new();
        let source = home.program();
        let source = source.strip_prefix(&home.home).unwrap().to_owned();
        let outside = home.root.join("outside").join(ODD);

        for dir in [Some("saves"), Some(".local/share/games"), None] {
            let at = |home: &Home| dir.map_or(outside.clone(), |dir| home.path(dir).join(ODD));
            program(&at(&home).join("wine"));

            let generated = home.dirs();
            let prefix = generated
                .prefix("a")
                .chosen(Some(&at(&home).join("prefix")));
            let chosen = at(&home).join("wine");
            home.generate(&generated, &home.home.join(&source), &prefix, &chosen);
            home.rename("moved");

            let (wine, prefix) = (at(&home).join("wine"), at(&home).join("prefix"));
            let source = home.home.join(&source);
            let root = Path::new("/");
            let args = format!("{} 1 2 3", source.display());

            for vars in [&[][..], &[("HOME", home.root.as_path())]] {
                let output = run(&home.path(BIN).join("wine"), vars);
                assert_eq!(output, Ok(told(&wine, Some(&prefix), root, &args)));
                let output = run(&home.path(BIN).join("script"), vars);
                assert_eq!(output, Ok(told(&source, Some(&prefix), root, "1 2 3")));
                assert!(prefix.is_dir());
            }

            home.rename(ODD);
        }
    }

    #[test]
    fn own_prefixes_are_moved_along() {
        let mut home = Home::new();
        let source = home.program();
        let prefix = home.dirs().prefix("a");
        home.generate(&home.dirs(), &source, &prefix, &source);
        home.rename("moved");

        let prefix = home.dirs().prefix("a").scripts;
        let source = home.dirs().current("a").join(ODD);
        let output = run(&home.path(BIN).join("script"), &[]);
        let expected = told(&source, Some(&prefix), Path::new("/"), "1 2 3");
        assert_eq!(output, Ok(expected));
        assert!(prefix.is_dir());
    }

    #[test]
    fn data_outside_of_the_home_directory() {
        let mut home = Home::new();
        let data = home.root.join(format!("data {ODD}"));
        let dirs = dirs(Some(&home.home), &[("XDG_DATA_HOME", &data)]);
        let source = dirs.current("a").join("run");
        program(&source);

        // Nothing is relative then, even if it could be.
        let prefix = dirs.prefix("a").chosen(Some(&home.path("saves")));
        let wine = home.path("wine");
        program(&wine);
        home.generate(&dirs, &source, &prefix, &wine);
        let before = home.home.clone();
        home.rename("moved");

        let root = Path::new("/");
        let script = home.path(BIN).join("plain");
        let expected = told(&source, None, root, "1 2 3");

        for vars in [&[][..], &[("XDG_DATA_HOME", root), ("HOME", root)]] {
            assert_eq!(run(&script, vars).as_ref(), Ok(&expected));
        }

        let text = fs::read_to_string(home.path(BIN).join("wine")).unwrap();
        let expected = quote_shell(before.join("wine").to_str().unwrap());
        assert!(text.contains(&format!("\nchosen={expected}\n")), "{text}");
        assert!(!text.contains("stuva_dir"), "{text}");
    }

    /// What is in the home directory can be somewhere else in it, or not in it at
    /// all.
    #[test]
    fn through_links_to_directories() {
        let mut home = Home::new();

        for (path, target) in [(BIN, "my/own/bin"), (".local/share", "data")] {
            fs::create_dir_all(home.path(target)).unwrap();
            fs::create_dir_all(home.path(path).parent().unwrap()).unwrap();
            symlink(home.path(target), home.path(path)).unwrap();
        }

        fs::create_dir_all(home.root.join("disk")).unwrap();
        symlink(home.root.join("disk"), home.path("games")).unwrap();
        let wine = home.path("games/wine");
        program(&wine);

        let source = home.program();
        let prefix = home.dirs().prefix("a").chosen(Some(&home.path("games/a")));
        home.generate(&home.dirs(), &source, &prefix, &wine);
        home.rename("moved");

        let source = home.path("data/stuva/packages/a/current").join(ODD);
        let args = format!("{} 1 2 3", source.display());
        let prefix = home.path("games/a");
        let expected = told(
            &home.path("games/wine"),
            Some(&prefix),
            Path::new("/"),
            &args,
        );
        let output = run(&home.path("my/own/bin/wine"), &[]);
        assert_eq!(output, Ok(expected));
    }

    #[test]
    fn stops_if_the_package_is_missing() {
        let home = Home::new();
        let outside = home.root.join("outside");
        let vars = [("XDG_DATA_HOME", outside.as_path())];

        for dirs in [home.dirs(), dirs(Some(&home.home), &vars)] {
            let source = dirs.current("a").join("run");
            program(&source);
            let names = home.generate(&dirs, &source, &dirs.prefix("a"), &source);
            fs::remove_file(&source).unwrap();

            for name in names {
                let script = home.path(BIN).join(name);

                let expected = format!(
                    "{}: {} is missing, which `stuva verify` corrects if it has been moved\n",
                    script.display(),
                    source.display()
                );

                assert_eq!(run(&script, &[]), Err((127, expected)));
                assert!(!dirs.prefixes.exists());
            }
        }
    }

    /// Where `current` is a link, that is a part of the path that programs see.
    #[test]
    fn current_is_not_resolved() {
        let home = Home::new();
        let current = home.dirs().current("a");
        let install = home.dirs().install("a", "1.0");
        program(&install.join("run"));
        symlink("1.0", &current).unwrap();

        let source = current.join("run");
        home.generate(&home.dirs(), &source, &home.dirs().prefix("a"), &source);
        let expected = told(&source, None, Path::new("/"), "1 2 3");
        assert_eq!(run(&home.path(BIN).join("plain"), &[]), Ok(expected));
    }

    /// A script that is at `bin` in the home directory, and what it finds.
    fn finds(dirs: &Dirs, prefix: &Path) -> (String, Finds) {
        let memory = Memory::new();
        let filesystem = memory.clone().into();
        let links = Links::new(&filesystem, dirs);
        let mut finder = Finder::new(&links, &dirs.bin.join("a"));
        finder
            .set("program", &dirs.current("a").join("it's"))
            .unwrap();
        finder.set("prefix", prefix).unwrap();
        let (lines, finds) = finder.finish();
        (format!("#!/bin/sh\n{lines}"), finds)
    }

    #[test]
    fn tells_what_is_for_other_directories() {
        let memory = Memory::new();
        let a = dirs(Some(Path::new("/a")), &[]);
        let b = dirs(Some(Path::new("/b")), &[]);
        let vars = [("XDG_DATA_HOME", Path::new("/data"))];
        let outside = dirs(Some(Path::new("/a")), &vars);

        // Of what is found in `dirs`, with `prefix`.
        let is_same = |dirs: &Dirs, prefix: &str, text: &str| {
            let (_, finds) = finds(dirs, Path::new(prefix));
            let filesystem = memory.clone().into();
            let links = Links::new(&filesystem, dirs);
            finds.is_same(&links, &dirs.bin.join("a"), text)
        };

        let (text, _) = finds(&a, Path::new("/mine"));
        assert!(is_same(&a, "/mine", &text));
        assert!(is_same(&b, "/mine", &text));
        assert!(!is_same(&outside, "/mine", &text));
        assert!(!is_same(&a, "/a/mine", &text));

        let (text, _) = finds(&a, Path::new("/a/mine"));
        assert!(is_same(&a, "/a/mine", &text));
        assert!(is_same(&b, "/b/mine", &text));
        assert!(!is_same(&b, "/a/mine", &text));

        // Only a part of it has been moved.
        let vars = [("XDG_DATA_HOME", Path::new("/a/data"))];
        let mut inside = dirs(Some(Path::new("/a")), &vars);
        inside.bin.clone_from(&a.bin);
        assert!(!is_same(&inside, "/a/mine", &text));

        // Everything is in the same place, whatever the home directory is.
        let vars = [("XDG_DATA_HOME", Path::new("/a/.local/share"))];
        assert!(is_same(
            &dirs(Some(Path::new("/b")), &vars),
            "/a/mine",
            &text
        ));

        // Those of earlier versions, the first of which had no prefixes.
        let program = r"program='/a/.local/share/stuva/packages/a/current/it'\''s'";
        let earlier = format!("#!/bin/sh\n{program}\nprefix='/mine'\n\n");
        assert!(is_same(&a, "/mine", &earlier));
        assert!(is_same(&a, "/mine", &format!("#!/bin/sh\n{program}\n\n")));
        assert!(!is_same(&b, "/mine", &earlier));
        assert!(!is_same(&outside, "/mine", &earlier));
        assert!(!is_same(&a, "/a/mine", &earlier));
        assert!(!is_same(&a, "/mine", "#!/bin/sh\nprefix='/mine'\n"));
    }

    #[test]
    fn what_can_not_be_relative() {
        let dirs = dirs(Some(Path::new("/a")), &[]);

        // The first of these could lead anywhere if there are links.
        for path in ["/a/.config/../b", "/ab", "/usr/bin/wine", "/a"] {
            let (text, _) = finds(&dirs, Path::new(path));
            assert!(text.contains(&format!("\nprefix='{path}'\n")), "{text}");
        }
    }

    #[test]
    fn unquoting() {
        for text in ["", "a", ODD, "'", "''a'", "a\nb='c'\n"] {
            let quoted = format!("{} \"$@\"\n", quote_shell(text));
            assert_eq!(unquote(&quoted).as_deref(), Some(text));
        }

        for text in ["", "a", "'a", r"'a'\''b"] {
            assert_eq!(unquote(text), None, "{text}");
        }
    }
}
