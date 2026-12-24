//! Runs stuva in memory against a local server which pretends to be GitHub.
//! Nothing in here touches the actual filesystem.

mod assets;
mod capabilities;
mod checksums;
mod choosing;
mod classify;
mod current;
mod editing;
mod editor;
mod edits;
mod entrypoints;
mod env;
mod files;
mod fixtures;
mod hints;
mod icons;
mod info;
mod inspect;
mod login;
mod memory;
mod moving;
mod naming;
mod packages;
mod paths;
mod prefixes;
mod recipes;
mod rename;
mod scripts;
mod server;
mod store;
mod stored;
mod trying;
mod windows;
mod wine;

use crate::test_memory::MemoryExt;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use clap::Parser;
use fanfare::testing::{Described, DescribedResult, Recorder};
use fanfare::{Report, Severity};
use stuva::{Db, Opts, Runner, Stdin, System};
use terrarium::unix::{MetadataExt, PermissionsExt};
use terrarium::{Capabilities, Filesystem, Permissions};
use tracing::Level;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::prelude::*;

use crate::editor::Editor;
use crate::fixtures::{Item, program, tar_gz, tar_xz, tar_zst, target, zip};
use crate::memory::Memory;
use crate::server::{Asset, Server};
use crate::windows::{Id, windows_program, windows_program_with};

/// What is hinted at when something is in the way.
const REPLACE: &str = "use --force to replace what exists";

/// Where everything is.
const ROOT: &str = "/root";

type Pack = fn(&[Item<'_>]) -> Vec<u8>;

/// The formats which are a compressed tar archive.
const TARS: &[(&str, Pack)] = &[("tar.gz", tar_gz), ("tar.xz", tar_xz), ("tar.zst", tar_zst)];

struct Env {
    /// Where everything is, which is [`ROOT`] unless it has been moved.
    root: PathBuf,
    fs: Memory,
    db: Db,
    server: Server,
    way: Way,
    /// Variables to set on top of those for where everything is.
    vars: Vec<(&'static str, String)>,
    home: Option<PathBuf>,
    /// Whether stuva has never been used, so that there is no database.
    unused: bool,
    /// What is run instead of other programs.
    sudo: Sudo,
    /// What the user changes text with.
    editor: Editor,
    /// What is piped in.
    stdin: Piped,
}

/// Does what `sudo setcap` would, but in memory.
#[derive(Clone)]
struct Sudo {
    fs: Memory,
    /// Whether there is something wrong with the password.
    fails: Arc<Mutex<bool>>,
    ran: Arc<Mutex<Vec<String>>>,
}

impl Runner for Sudo {
    fn run(&self, program: &Path, args: &[OsString]) -> io::Result<bool> {
        let args = args.iter().map(|arg| arg.to_str().unwrap());
        let args = args.collect::<Vec<_>>();
        let program = program.file_name().unwrap().to_str().unwrap();
        let command = format!("{program} {}", args.join(" "));
        self.ran.lock().unwrap().push(command);

        if *self.fails.lock().unwrap() {
            return Ok(false);
        }

        let ["setcap", changes @ ..] = args.as_slice() else {
            panic!("only setcap is ever run as root: {args:?}");
        };

        for change in changes.chunks(2) {
            let [what, path] = change else {
                panic!("{args:?}");
            };

            let capabilities = match *what {
                "-r" => Capabilities::NONE,
                what => Capabilities::parse(what.strip_suffix("=ep").unwrap().split(',')).unwrap(),
            };

            self.fs.set_capabilities(path, capabilities)?;
        }

        Ok(true)
    }
}

/// How the install in use is run from `current`, and how programs save things
/// in it.
#[derive(Debug, Default, Clone, Copy)]
struct Way {
    /// What to install with, which is nothing for the default.
    current: Option<&'static str>,
    /// Whether files are replaced rather than written to.
    replaces: bool,
    /// Whether the file system is one without hard links.
    basic: bool,
}

struct Output {
    ok: bool,
    /// What was printed: data as it is, and the rows of each table with their
    /// cells lined up, without the headings.
    stdout: String,
    /// The questions that were asked.
    asked: Vec<String>,
    /// The questions that were asked followed by everything that was described,
    /// for what is not about anything in particular.
    stderr: String,
    described: Described,
    /// The error the run ended with, unless a task or step failed with it,
    /// which is where it was shown then.
    ended: Option<Report>,
}

impl Output {
    /// What was told to have been done, each with its details on the lines
    /// after it.
    fn notes(&self) -> Vec<&str> {
        self.described.notes()
    }

    /// Whether something was told to have been done, going by how it starts.
    /// What ends with a newline is all of the first line.
    fn told(&self, start: &str) -> bool {
        let notes = self.notes().into_iter();
        notes
            .map(|note| format!("{note}\n"))
            .any(|note| note.starts_with(start))
    }

    /// Every hint, including those of warnings and errors.
    fn hints(&self) -> Vec<&str> {
        let described = &self.described;
        let mut hints = described.hints();
        hints.extend(described.warnings().iter().flat_map(|w| w.hints()));
        hints.extend(described.diagnostics().iter().flat_map(|d| d.hints()));
        hints.extend(
            self.ended
                .iter()
                .flat_map(|e| e.hints().iter().map(String::as_str)),
        );
        hints
    }

    /// The errors which were shown, those which tasks and steps failed with
    /// first, each followed by what caused it as `{:#}` writes them, and ending
    /// with a newline.
    fn errors(&self) -> Vec<String> {
        let mut nodes = self.described.tasks();
        let mut failed = Vec::new();

        while let Some(node) = nodes.pop() {
            nodes.extend(node.steps());

            if let Some(error) = node.error() {
                failed.push(described_error(error, node.causes()));
            }
        }

        let errors = self.described.diagnostics().into_iter();
        let errors = errors.filter(|d| d.severity() == Severity::Error);
        failed.extend(errors.map(|error| described_error(error.message(), error.notes())));

        if let Some(ended) = &self.ended {
            let causes = ended.causes().iter().map(String::as_str).collect();
            failed.push(described_error(ended.message(), causes));
        }

        failed
    }

    /// Make sure that only one line was told, and nothing else.
    #[track_caller]
    fn only_line(&self) {
        let notes = self.notes();

        let [note] = notes[..] else {
            panic!("{self:#?}");
        };

        assert!(!note.contains('\n'), "{self:#?}");
        assert!(self.hints().is_empty(), "{self:#?}");
        assert!(self.warnings().is_empty(), "{self:#?}");
        assert!(self.logged().is_empty(), "{self:#?}");
        assert!(self.errors().is_empty(), "{self:#?}");
    }

    /// Whether `question` was asked.
    fn asks(&self, question: &str) -> bool {
        self.asked.iter().any(|asked| asked == question)
    }

    /// Whether nothing was told, apart from the result.
    fn told_nothing(&self) -> bool {
        self.asked.is_empty()
            && self.notes().is_empty()
            && self.hints().is_empty()
            && self.warnings().is_empty()
            && self.logged().is_empty()
            && self.errors().is_empty()
            && self.described.questions().is_empty()
    }

    /// Whether `text` is in what was told to have been done, each of which ends
    /// with a newline.
    fn says(&self, text: &str) -> bool {
        let notes = self.notes().into_iter();
        notes
            .map(|note| format!("{note}\n"))
            .any(|note| note.contains(text))
    }

    /// What stuva logged that would be shown, rather than told in a note, a
    /// warning or a hint.
    fn logged(&self) -> Vec<&str> {
        let logs = self.described.logs().into_iter();
        let shown = |level: Level| level == Level::INFO || level == Level::WARN;
        let logs = logs.filter(|log| shown(log.level()) && log.target().starts_with("stuva"));
        logs.map(|log| log.message()).collect()
    }

    /// The warnings that were given.
    fn warnings(&self) -> Vec<String> {
        let warnings = self.described.warnings().into_iter();
        warnings.map(|w| w.message().to_owned()).collect()
    }
}

fn described_error(message: &str, causes: Vec<&str>) -> String {
    let mut text = message.to_owned();

    for cause in causes {
        text.push_str(": ");
        text.push_str(cause);
    }

    text.push('\n');
    text
}

impl fmt::Debug for Output {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "ok: {}", self.ok)?;
        writeln!(f, "stdout:\n{}", self.stdout)?;
        write!(f, "stderr:\n{}", self.stderr)
    }
}

/// What is piped in, a line at a time.
#[derive(Default, Clone)]
struct Piped(Arc<Mutex<VecDeque<String>>>);

impl Stdin for Piped {
    fn read_line(&self) -> io::Result<Option<String>> {
        Ok(self.0.lock().unwrap().pop_front())
    }
}

impl Env {
    async fn new() -> Self {
        Self::with(Way::default()).await
    }

    async fn with(way: Way) -> Self {
        let fs = Memory::new();

        let env = Self {
            root: PathBuf::from(ROOT),
            sudo: Sudo {
                fs: fs.clone(),
                fails: Arc::default(),
                ran: Arc::default(),
            },
            fs,
            db: Db::memory().await.unwrap(),
            server: Server::start(),
            way,
            vars: Vec::new(),
            home: Some(PathBuf::from(ROOT)),
            unused: false,
            editor: Editor::default(),
            stdin: Piped::default(),
        };

        env.fs.basic(way.basic);

        env.fs.create_dir_all(Path::new(ROOT)).unwrap();
        env.configure("");
        env
    }

    fn configure(&self, extra: &str) {
        let text = format!("github_api = {:?}\n{extra}", self.server.url("api"));
        self.put(self.path("config/stuva/config.toml"), text);
    }

    /// The value of a setting, and where it is from.
    async fn setting(&self, key: &str) -> String {
        let output = self.ok(&["config"]).await.stdout;
        let mut lines = output.lines();

        let line = lines
            .find_map(|line| line.strip_prefix(key)?.strip_prefix(' '))
            .unwrap_or_else(|| panic!("{key} is not in {output}"));
        let (value, from) = line.rsplit_once("  ").unwrap();
        format!("{}  {from}", value.trim())
    }

    fn path(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    /// Where something is. If that is in the install which is in use, then it
    /// is where its programs look for it.
    fn package(&self, path: &str) -> PathBuf {
        let mut parts = path.splitn(3, '/');

        if let (Some(name), Some(version), Some(rest)) = (parts.next(), parts.next(), parts.next())
            && self.in_use(name).as_deref() == Some(version)
        {
            return self.unpacked(&format!("{name}/current/{rest}"));
        }

        self.unpacked(path)
    }

    /// Where something was unpacked to, regardless of what is in use.
    fn unpacked(&self, path: &str) -> PathBuf {
        self.path("share/stuva/packages").join(path)
    }

    /// The version that `current` is made from, going by what is in it.
    fn in_use(&self, name: &str) -> Option<String> {
        let package = self.unpacked(name);
        let current = package.join("current");

        if let Ok(target) = self.fs.read_link(&current) {
            return Some(target.to_str().unwrap().to_owned());
        }

        let fs: &Filesystem = &self.fs.clone().into();

        fs.read_dir(&package)
            .ok()?
            .map(|entry| entry.unwrap().path())
            .filter(|dir| *dir != current)
            .map(|dir| {
                let others = |path: &PathBuf| current.join(path.strip_prefix(&dir).unwrap());
                let id = |path: &Path| fs.symlink_metadata(path).ok().map(|m| m.id());
                let files = self.fs.list(&dir);

                // The program of the version goes before other files, which can
                // have been carried over. The same files go before those that
                // only have the same in them.
                let program = files.iter().filter(|path| {
                    let file = path.file_name().and_then(|file| file.to_str());
                    let is_program = file.map(|file| file.trim_end_matches(".exe")) == Some(name);
                    is_program && fs.read(path).ok() == fs.read(others(path)).ok()
                });

                let linked = files.iter().filter(|path| id(path) == id(&others(path)));

                let same = files.iter().filter(|path| {
                    let other = others(path);
                    id(&other).is_some() && fs.read(path).ok() == fs.read(&other).ok()
                });

                ([program.count(), linked.count(), same.count()], dir)
            })
            .filter(|([.., same], _)| *same > 0)
            .max()
            .map(|(_, dir)| dir.file_name().unwrap().to_str().unwrap().to_owned())
    }

    /// Tell which version something in `current` is from, where `text` is after
    /// the directory which packages are in. What does not go through there is
    /// told apart.
    fn versioned(&self, text: &str) -> String {
        let Some((name, rest)) = text.split_once('/') else {
            return text.to_owned();
        };

        match (self.in_use(name), rest.strip_prefix("current")) {
            (Some(version), Some(rest)) => format!("{name}/{version}{rest}"),
            (Some(..), None) => format!("{name}/directly/{rest}"),
            (None, _) => text.to_owned(),
        }
    }

    /// Write a file like programs do.
    fn put(&self, path: impl AsRef<Path>, data: impl AsRef<[u8]>) {
        let path = path.as_ref();

        if !self.way.replaces {
            self.fs.put(path, data.as_ref()).unwrap();
            return;
        }

        let executable = self.fs.symlink_metadata(path).is_ok_and(|m| m.executable());
        let path = self.fs.canonicalize(path).unwrap_or(path.to_owned());
        let temporary = path.with_extension("saving");
        self.fs.put(&temporary, data.as_ref()).unwrap();
        self.fs.set_executable(&temporary, executable).unwrap();
        self.fs.rename(&temporary, &path).unwrap();
    }

    fn read(&self, path: impl AsRef<Path>) -> Vec<u8> {
        let fs: &Filesystem = &self.fs.clone().into();
        fs.read(path.as_ref()).unwrap()
    }

    fn remove(&self, path: impl AsRef<Path>) {
        self.fs.remove_file(path.as_ref()).unwrap();
    }

    /// Whether there is something at a path, following links.
    fn exists(&self, path: impl AsRef<Path>) -> bool {
        self.fs.canonicalize(path.as_ref()).is_ok()
    }

    async fn run(&self, args: &[&str]) -> Output {
        self.run_with(args, None).await
    }

    /// Run with someone there to answer questions, with the answer to each one
    /// that is asked. Once there is no answer to a question, the input has
    /// ended.
    async fn answer(&self, args: &[&str], answers: &[(&str, &str)]) -> Output {
        self.run_with(args, Some(answers)).await
    }

    /// Have `line` piped in.
    fn pipe(&self, line: &str) {
        self.stdin.0.lock().unwrap().push_back(line.to_owned());
    }

    async fn run_with(&self, args: &[&str], answers: Option<&[(&str, &str)]>) -> Output {
        let mut env = stuva::Env::default();
        env.current_dir = Some(self.root.clone());
        env.set("PATH", self.path("bin"));
        env.set("XDG_DATA_HOME", self.path("share"));
        env.set("XDG_CACHE_HOME", self.path("cache"));
        env.set("XDG_CONFIG_HOME", self.path("config"));
        env.home = self.home.clone();

        for (name, value) in &self.vars {
            env.set(*name, value);
        }

        let system = System {
            fs: Arc::new(self.fs.clone().into()),
            env,
            db: (!self.unused).then(|| self.db.clone()),
            proxy: false,
            runner: Arc::new(self.sudo.clone()),
            editor: Arc::new(self.editor.clone()),
            stdin: Arc::new(self.stdin.clone()),
        };

        let mut args = args.to_vec();

        if let (Some("install"), Some(how)) = (args.first().copied(), self.way.current)
            && !args.contains(&"--current")
        {
            args.extend(["--current", how]);
        }

        let opts = Opts::try_parse_from(["stuva"].iter().chain(&args)).unwrap();
        let mut recorder = Recorder::new().errors(stuva::errors());

        if let Some(answers) = answers {
            recorder = recorder.attended();

            for (question, answer) in answers {
                recorder = recorder.answer(question, answer);
            }
        }

        let logs = Targets::new()
            .with_default(Level::WARN)
            .with_target("stuva", Level::INFO);
        let subscriber =
            tracing_subscriber::registry().with(recorder.log_layer().with_filter(logs));

        let (ok, ended) = match stuva::run(opts, &system, &recorder)
            .with_subscriber(subscriber)
            .await
        {
            Ok(ok) => (ok, None),
            Err(error) => (false, Some(stuva::errors().report(&error))),
        };

        let described = recorder.end();

        // As the run would show it, which is not again for a task or step.
        let ended = ended.filter(|ended| {
            let mut nodes = described.tasks();

            while let Some(node) = nodes.pop() {
                nodes.extend(node.steps());

                if node.error() == Some(ended.message()) {
                    return false;
                }
            }

            true
        });

        let mut stdout = Vec::new();

        for result in described.results() {
            match result {
                DescribedResult::Data(data) => stdout.extend_from_slice(data.bytes()),
                DescribedResult::Table(table) => {
                    stdout.extend_from_slice(aligned(table.rows()).as_bytes());
                }
                _ => {}
            }
        }

        self.check_stored(&args);

        let asked = described.questions();
        let asked = asked.into_iter().map(str::to_owned).collect::<Vec<_>>();

        let mut stderr = String::new();

        for question in &asked {
            stderr.push_str(&format!("asked: {question}\n"));
        }

        stderr.push_str(&described.to_string());

        if let Some(ended) = &ended {
            stderr.push_str(&format!("found error: {}\n", ended.message()));

            for cause in ended.causes() {
                stderr.push_str(&format!("note: {cause}\n"));
            }

            for hint in ended.hints() {
                stderr.push_str(&format!("hint: {hint}\n"));
            }
        }

        Output {
            ok,
            stdout: String::from_utf8(stdout).unwrap(),
            stderr,
            asked,
            described,
            ended,
        }
    }

    async fn ok(&self, args: &[&str]) -> Output {
        let output = self.run(args).await;
        assert!(output.ok, "{args:?}: {output:#?}");
        output
    }

    async fn fails(&self, args: &[&str], expected: &str) -> Output {
        let output = self.run(args).await;
        assert!(!output.ok, "{args:?}: {output:#?}");

        assert!(
            expected.is_empty() || output.errors().iter().any(|error| error.contains(expected)),
            "{args:?} does not fail with {expected:?}: {output:#?}"
        );

        output
    }

    /// The same as [`Env::fails`], with hints that start with each of `hints`.
    async fn fails_hinting(&self, args: &[&str], expected: &str, hints: &[&str]) -> Output {
        let output = self.fails(args, expected).await;

        for hint in hints {
            assert!(
                output.hints().iter().any(|h| h.starts_with(hint)),
                "{args:?} does not hint at {hint:?}: {output:#?}"
            );
        }

        output
    }

    /// What is exposed in `bin`, and what those are links to.
    fn bin(&self) -> Vec<(String, String)> {
        let packages = self.unpacked("");

        self.fs
            .list(self.path("bin"))
            .into_iter()
            .map(|path| {
                let target = self.leads_to(&path).unwrap_or_default();

                let target = match target.strip_prefix(&packages) {
                    Ok(target) => self.versioned(target.to_str().unwrap()),
                    Err(..) => target.to_str().unwrap().to_owned(),
                };

                (
                    path.file_name().unwrap().to_str().unwrap().to_owned(),
                    target,
                )
            })
            .collect()
    }

    /// The full path of what a link is to, if there is one.
    fn leads_to(&self, path: impl AsRef<Path>) -> Option<PathBuf> {
        let path = path.as_ref();
        let target = self.fs.read_link(path).ok()?;
        Some(follow(path.parent().unwrap(), &target))
    }

    /// What a script that is exposed sets a variable to when it is run.
    fn finds(&self, script: &str, name: &str) -> String {
        let path = self.path(script);
        let text = String::from_utf8(self.read(&path)).unwrap();

        let set_to = |name: &str| {
            let start = format!("{name}=");
            text.lines().find_map(|line| line.strip_prefix(&start))
        };

        let unquote = |text: &str| {
            let text = text.strip_prefix('\'').unwrap().strip_suffix('\'').unwrap();
            text.replace(r"'\''", "'")
        };

        let Some(value) = set_to(name) else {
            panic!("{script} does not set {name}: {text}");
        };

        let path = match value.strip_prefix("$stuva_dir/") {
            Some(rest) => {
                let up = set_to("stuva_dir").unwrap();
                let up = up.strip_prefix("$(stuva_find ").unwrap();
                let (up, _) = up.split_once(')').unwrap();
                follow(path.parent().unwrap(), &Path::new(up).join(unquote(rest)))
            }
            None => PathBuf::from(unquote(value)),
        };

        let packages = self.unpacked("");

        let path = match path.strip_prefix(&packages) {
            Ok(rest) => packages.join(self.versioned(rest.to_str().unwrap())),
            Err(..) => path,
        };

        path.to_str().unwrap().to_owned()
    }

    fn cached(&self) -> Vec<String> {
        let mut out = self
            .fs
            .list(self.path("cache/stuva/archives"))
            .into_iter()
            .map(|path| {
                let name = path.file_name().unwrap().to_str().unwrap();
                name.split_once('-').unwrap().1.to_owned()
            })
            .collect::<Vec<_>>();

        out.sort();
        out
    }

    /// Release a version of a project with a single program.
    fn release(&self, name: &str, version: &str) {
        let dir = format!("{name}-{version}");

        let archive = tar_gz(&[
            Item::Program(&format!("{dir}/{name}"), program(version)),
            Item::File(&format!("{dir}/README.md"), b"readme"),
            Item::File(&format!("{dir}/doc/{name}.1"), b".TH A 1\n"),
        ]);

        self.server.release(
            &format!("owner/{name}"),
            &format!("v{version}"),
            vec![Asset::new(
                &format!("{name}-{version}-{}.tar.gz", target()),
                archive,
            )],
        );
    }
}

/// The path that another one leads to from a directory.
fn follow(dir: &Path, path: &Path) -> PathBuf {
    let mut out = dir.to_owned();

    for component in path.components() {
        if component == Component::ParentDir {
            out.pop();
        } else {
            out.push(component);
        }
    }

    out
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|&(a, b)| (a.to_owned(), b.to_owned()))
        .collect()
}

#[tokio::test]
async fn life_cycle() {
    let env = Env::new().await;
    env.release("tool", "1.0.0");

    let output = env.ok(&["install", "owner/tool"]).await;
    assert!(output.told("Installed tool 1.0.0 (tool)"), "{output:#?}");
    assert!(!output.stderr.contains("PATH"), "{output:#?}");
    assert_eq!(output.stdout, "");
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0.0/tool")]));
    assert_eq!(env.read(env.path("share/man/man1/tool.1")), b".TH A 1\n");
    assert_eq!(env.read(env.path("bin/tool")), program("1.0.0"));

    let metadata = env
        .fs
        .symlink_metadata(env.package("tool/1.0.0/tool"))
        .unwrap();
    assert!(metadata.executable());

    let output = env.ok(&["install", "owner/tool"]).await;
    assert!(output.stderr.contains("already installed"));

    let output = env.ok(&["outdated"]).await;
    assert_eq!(output.stdout, "");

    env.release("tool", "1.1.0");
    env.release("tool", "1.10.0");

    let output = env.ok(&["outdated"]).await;
    assert_eq!(output.stdout, "tool  1.0.0  1.10.0\n");

    env.ok(&["update"]).await;
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.10.0/tool")]));

    let output = env.ok(&["list"]).await;
    assert_eq!(
        output.stdout,
        "   tool  1.0.0   github.com/owner/tool\n*  tool  1.10.0  github.com/owner/tool\n"
    );

    env.fails(&["use", "tool"], "1.0.0, 1.10.0").await;
    env.fails(&["use", "tool@2"], "tool 2 is not installed")
        .await;
    env.ok(&["use", "tool@1.0.0"]).await;
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0.0/tool")]));

    // Having switched back does not make it outdated again.
    assert_eq!(env.ok(&["outdated"]).await.stdout, "");

    env.ok(&["remove", "tool@1.10.0"]).await;
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0.0/tool")]));

    env.ok(&["remove", "tool"]).await;
    assert_eq!(env.bin(), []);
    assert!(!env.exists(env.path("share/man/man1/tool.1")));
    assert!(!env.exists(env.package("tool")));
    assert_eq!(env.ok(&["list"]).await.stdout, "");
    env.fails(&["remove", "tool"], "tool is not installed")
        .await;
}

#[tokio::test]
async fn several_at_once() {
    let env = Env::new().await;
    let names = ["a1", "b2", "c3", "d4", "e5", "f6", "g7", "h8"];

    for name in names {
        env.release(name, "1.0");
    }

    let sources = names.map(|name| format!("owner/{name}"));
    let mut args = vec!["install", "owner/missing"];
    args.extend(sources.iter().map(String::as_str));

    // One of them failing does not affect the rest.
    env.fails(&args, "owner/missing does not exist or has no releases")
        .await;
    assert_eq!(env.bin().len(), names.len());
    assert_eq!(env.ok(&["verify"]).await.stdout.matches(": ok").count(), 8);
}

#[tokio::test]
async fn detects_changes() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;

    let dir = env.package("tool/1.0");

    // The same size, so only the checksum tells.
    env.put(env.package("tool/1.0/README.md"), b"README");
    env.put(env.package("tool/1.0/doc/new"), b"");
    env.remove(env.path("share/man/man1/tool.1"));

    let output = env.run(&["verify"]).await;
    assert!(!output.ok);
    assert_eq!(
        output.stdout,
        format!(
            "tool 1.0: changed\n  modified README.md\n  added    doc/new\n  missing  {}\n",
            env.path("share/man/man1/tool.1").display()
        )
    );

    env.fails(&["remove", "tool"], "README.md (modified)").await;
    assert!(env.exists(&dir));

    // Restores everything, and tells what that was.
    let output = env.ok(&["install", "owner/tool", "--force"]).await;
    let gone = "are gone since it was installed again: ";
    let gone = output.warnings().into_iter().find(|w| w.contains(gone));
    let gone = gone.unwrap_or_else(|| panic!("{output:#?}"));
    assert!(gone.contains("README.md") && gone.contains("doc"), "{gone}");
    assert_eq!(env.ok(&["verify"]).await.stdout, "tool 1.0: ok\n");
    assert!(!env.exists(env.package("tool/1.0/doc/new")));

    env.fs
        .set_executable(env.package("tool/1.0/tool"), false)
        .unwrap();
    assert!(!env.run(&["verify"]).await.ok);
    env.ok(&["remove", "tool", "--force"]).await;
    assert!(!env.exists(&dir));
}

#[tokio::test]
async fn leaves_others_alone() {
    let env = Env::new().await;
    env.release("tool", "1.0");

    env.put(env.path("bin/tool"), b"mine");

    // It is installed without what is in the way.
    let output = env.ok(&["install", "owner/tool"]).await;
    let warning = "tool: tool is not run by tool, since /root/bin/tool exists";
    assert!(output.stderr.contains(warning), "{output:#?}");
    let rename = "run it by another name with `stuva entry add tool tool --as <NAME>`";
    assert_eq!(output.hints(), [rename, REPLACE]);
    assert_eq!(env.read(env.path("bin/tool")), b"mine");
    assert!(env.ok(&["list"]).await.stdout.contains("*  tool  1.0"));
    assert!(env.exists(env.path("share/man/man1/tool.1")));
    env.verifies().await;

    env.ok(&["install", "owner/tool", "--force"]).await;
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0/tool")]));

    // Not even --force takes something from another package.
    let args = ["install", "owner/tool", "--as", "other", "--force"];
    let output = env.ok(&args).await;
    assert!(output.stderr.contains("belongs to tool"), "{output:#?}");
    assert!(!output.hints().contains(&REPLACE), "{output:#?}");
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0/tool")]));
    env.verifies().await;
    env.ok(&["remove", "other"]).await;
    assert!(env.exists(env.path("share/man/man1/tool.1")));

    // Replaced since it was installed.
    env.remove(env.path("bin/tool"));
    env.put(env.path("bin/tool"), b"mine");
    let output = env.ok(&["remove", "tool"]).await;
    assert!(output.stderr.contains("alone"), "{output:#?}");
    assert_eq!(env.read(env.path("bin/tool")), b"mine");
}

#[tokio::test]
async fn same_name_from_elsewhere() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;

    let path = env.path("tool-2.0.tar.gz");
    env.put(&path, tar_gz(&[Item::Program("tool2", program("2"))]));
    let path = path.to_str().unwrap();

    env.fails(
        &["install", path],
        "already is a tool from github.com/owner/tool",
    )
    .await;
    env.ok(&["install", path, "--as", "tool2"]).await;
    assert_eq!(
        env.bin(),
        pairs(&[("tool", "tool/1.0/tool"), ("tool2", "tool2/2.0/tool2")])
    );

    // Both at once are no different, whichever of them is first.
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.put(path, tar_gz(&[Item::Program("tool2", program("2"))]));
    let output = env.run(&["install", "owner/tool", path]).await;
    assert!(!output.ok);
    assert!(
        output.stderr.contains("already is a tool from"),
        "{output:#?}"
    );
    assert_eq!(env.ok(&["list"]).await.stdout.lines().count(), 1);
    env.verifies().await;
}

#[tokio::test]
async fn cache_is_bounded() {
    let env = Env::new().await;
    env.configure("keep_archives = 2\n");

    for name in ["a1", "b2", "c3", "d4"] {
        env.release(name, "1.0");
        env.ok(&["install", &format!("owner/{name}")]).await;

        if name != "a1" {
            env.ok(&["remove", name]).await;
        }
    }

    // What is installed and the last two installations, as of the last one.
    let name = |name: &str| format!("{name}-1.0-{}.tar.gz", target());
    assert_eq!(env.cached(), [name("a1"), name("c3"), name("d4")]);

    // Using what is in the cache does not download it again.
    let before = env.server.downloads();
    env.ok(&["install", "owner/d4"]).await;
    assert_eq!(env.server.downloads(), before);

    env.ok(&["cache", "clear"]).await;
    assert!(env.cached().is_empty());
    assert_eq!(env.ok(&["cache", "list"]).await.stdout, "");

    env.ok(&["install", "owner/d4", "--force"]).await;
    assert_eq!(env.server.downloads(), before + 1);
}

#[tokio::test]
async fn revalidates_urls() {
    let env = Env::new().await;
    let archive = |v: &str| tar_gz(&[Item::Program("tool", program(v))]);

    env.server.file("tool-1.0.tar.gz", archive("1"));
    let url = env.server.url("files/tool-1.0.tar.gz");

    env.ok(&["install", &url]).await;
    assert_eq!(env.server.downloads(), 1);

    env.ok(&["install", &url]).await;
    assert_eq!(env.server.downloads(), 1);

    // Something else by the same name.
    env.server.file("tool-1.0.tar.gz", archive("2"));
    env.fails(&["install", &url], "installed from a different archive")
        .await;
    env.ok(&["install", &url, "--force"]).await;
    assert_eq!(env.server.downloads(), 2);
    assert_eq!(env.cached().len(), 1);

    let installed = env.read(env.package("tool/1.0/tool"));
    assert_eq!(installed, program("2"));
}

#[tokio::test]
async fn rejects_wrong_digests() {
    let env = Env::new().await;

    let mut asset = Asset::new(
        &format!("tool-1.0-{}.tar.gz", target()),
        tar_gz(&[Item::Program("tool", program("1"))]),
    );
    asset.digest = Some(format!("sha256:{}", "0".repeat(64)));
    env.server.release("owner/tool", "v1.0", vec![asset]);

    env.fails(&["install", "owner/tool"], "its checksum differs")
        .await;
    assert!(env.cached().is_empty());
    assert!(env.bin().is_empty());
}

#[tokio::test]
async fn installs_every_format() {
    for &(ext, pack) in TARS.iter().chain(&[("zip", zip as Pack)]) {
        let env = Env::new().await;

        let archive = pack(&[
            Item::Program("tool-1.0/bin/tool", program("1")),
            Item::File("tool-1.0/share/data", &[7; 300_000]),
            Item::Link("tool-1.0/bin/alias", "tool"),
        ]);

        let file = format!("tool-1.0-{}.{ext}", target());
        let assets = vec![Asset::new(&file, archive)];
        env.server.release("owner/tool", "v1.0", assets);

        let output = env.ok(&["inspect", "owner/tool"]).await;
        assert!(output.stdout.contains(&file), "{output:#?}");
        assert!(output.stdout.contains("prefix"), "{output:#?}");

        env.ok(&["install", "owner/tool"]).await;
        assert_eq!(env.read(env.path("bin/tool")), program("1"));
        assert_eq!(env.read(env.package("tool/1.0/share/data")), [7; 300_000]);
        env.ok(&["verify"]).await;

        env.put(env.package("tool/1.0/share/data"), "changed");
        env.fails(&["verify"], "").await;
    }
}

#[tokio::test]
async fn damaged_archives_leave_nothing_behind() {
    // Does not compress, so that the damage is in the contents.
    let mut state = 1u32;
    let noise = std::iter::repeat_with(|| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 24) as u8
    })
    .take(200_000)
    .collect::<Vec<_>>();

    for &(ext, pack) in TARS {
        let env = Env::new().await;

        let archive = pack(&[
            Item::Program("tool", program("1")),
            Item::File("noise", &noise),
        ]);

        let path = env.path(&format!("tool-1.0.{ext}"));
        let expected = format!("failed to read {ext} archive");

        // The last of these is past the end of the tar archive.
        for end in [20, 1000, archive.len() / 2, archive.len() - 1] {
            env.put(&path, &archive[..end]);
            env.fails(&["install", path.to_str().unwrap()], "").await;
        }

        let args = ["install", path.to_str().unwrap()];

        // The last of these is the checksum at the end of a .tar.gz.
        for at in [archive.len() / 2, archive.len() - 8] {
            let mut damaged = archive.clone();
            damaged[at] ^= 0x10;
            env.put(&path, damaged);
            env.fails(&args, &expected).await;
        }

        assert!(env.bin().is_empty());
        assert_eq!(env.fs.list(env.package("")), [] as [PathBuf; 0]);

        env.put(&path, &archive);
        env.ok(&args).await;
    }
}

#[tokio::test]
async fn rejects_unsafe_archives() {
    let env = Env::new().await;

    for (name, items) in [
        ("parent", vec![Item::Raw("../../../../../outside", b"x")]),
        ("absolute", vec![Item::Raw("/outside", b"x")]),
        ("link", vec![Item::Link("dir", "/etc")]),
        (
            "through",
            vec![Item::Link("dir", "doc"), Item::Raw("dir/outside", b"x")],
        ),
    ] {
        let mut all = vec![
            Item::Program("tool", program("1")),
            Item::File("doc/a", b"a"),
        ];
        all.extend(items);

        for (ext, pack) in TARS {
            let path = env.path(&format!("{name}-1.0.{ext}"));
            env.put(&path, pack(&all));
            env.fails(
                &["install", path.to_str().unwrap()],
                "entries which can't be unpacked",
            )
            .await;
        }
    }

    let outside = |path: &PathBuf| path.ends_with("outside");
    assert!(!env.fs.list("/").iter().any(outside));
    assert!(env.bin().is_empty());
}

#[tokio::test]
async fn explains_what_it_does_not_know() {
    let env = Env::new().await;
    let path = env.path("sources.zip");
    let items = [
        Item::File("dir/Cargo.toml", b"[package]"),
        Item::File("dir/src/main.rs", b"fn main() {}"),
    ];
    env.put(&path, zip(&items));
    let path = path.to_str().unwrap();

    let output = env
        .fails(&["install", path], "does not know how to install")
        .await;

    for expected in [
        "name      sources (from the name of the archive)",
        "version   could not be determined",
        "strategy  none of them apply",
        "looks like source code",
        "  Cargo.toml (9 B)",
        "use --as sources@<version>",
    ] {
        assert!(output.stderr.contains(expected), "{expected}: {output:#?}");
    }

    // Only shows it.
    assert!(
        env.ok(&["inspect", path])
            .await
            .stdout
            .contains("source code")
    );
}

#[tokio::test]
async fn prefix_with_scripts() {
    let env = Env::new().await;
    let path = env.path("tool-1.0.zip");

    // Looks for its library relative to itself, which only works if it is run
    // by its real path.
    let script = b"#!/bin/sh\n. \"${0%/*}/../lib/tool.sh\"\necho \"$1 $greeting\"\n";

    let items = [
        Item::Script("tool-1.0/bin/tool", script),
        Item::File("tool-1.0/lib/tool.sh", b"greeting=hello\n"),
        Item::Link("tool-1.0/bin/alias", "tool"),
        Item::File(
            "tool-1.0/share/applications/tool.desktop",
            b"[Desktop Entry]\nName=Tool\nExec=/usr/bin/tool %U\n",
        ),
    ];

    env.put(&path, zip(&items));
    env.ok(&["install", path.to_str().unwrap()]).await;

    for name in ["tool", "alias"] {
        let path = env.path("bin").join(name);
        let text = String::from_utf8(env.read(&path)).unwrap();
        let real = env.unpacked("tool/current/bin").join(name);
        let real = env.versioned(
            real.strip_prefix(env.unpacked(""))
                .unwrap()
                .to_str()
                .unwrap(),
        );
        assert!(text.starts_with("#!/bin/sh\n"), "{text}");
        assert!(
            text.ends_with("\nexec \"$stuva_program\" \"$@\"\n"),
            "{text}"
        );
        let program = env.finds(&format!("bin/{name}"), "stuva_program");
        assert_eq!(Path::new(&program), env.unpacked(&real));
        assert!(env.fs.symlink_metadata(&path).unwrap().executable());
    }

    let link = env.package("tool/1.0/bin/alias");
    assert_eq!(env.fs.read_link(&link).unwrap(), Path::new("tool"));

    let path = env.path("share/applications/tool.desktop");
    let desktop = String::from_utf8(env.read(&path)).unwrap();
    let exec = format!("Exec={} %U\n", env.path("bin/tool").display());
    assert!(desktop.contains(&exec), "{desktop}");

    env.ok(&["verify"]).await;
    env.put(&path, desktop + "X=y\n");
    assert!(!env.run(&["verify"]).await.ok);

    env.ok(&["remove", "tool"]).await;
    assert!(!env.exists(&path));
    assert!(env.bin().is_empty());
}

#[tokio::test]
async fn updates_stay_with_the_same_project() {
    let env = Env::new().await;

    let release = |tag: &str, prerelease: bool| {
        let name = tag.split_once('-').unwrap().0;
        let asset = Asset::new(
            &format!("{tag}-{}.tar.gz", target()),
            tar_gz(&[Item::Program(name, program(tag))]),
        );
        env.server
            .release_with("owner/mono", tag, prerelease, vec![asset]);
    };

    release("one-1.0", false);
    env.ok(&["install", "owner/mono@one-1.0"]).await;

    release("two-5.0", false);
    release("one-2.0-rc.1", true);
    assert_eq!(env.ok(&["outdated"]).await.stdout, "");
    assert_eq!(
        env.ok(&["outdated", "--pre"]).await.stdout,
        "one  1.0  2.0-rc.1\n"
    );

    // There is nothing in it for this platform yet.
    env.server.release("owner/mono", "one-3.0", vec![]);
    release("one-2.0", false);
    env.ok(&["update", "one"]).await;
    assert_eq!(env.bin(), pairs(&[("one", "one/2.0/one")]));
}

/// Release something in a repository which is called something else.
fn release_in(env: &Env, repo: &str, name: &str, version: &str) {
    let asset = Asset::new(
        &format!("{name}-{version}-{}.tar.gz", target()),
        tar_gz(&[Item::Program(name, program(version))]),
    );
    env.server
        .release(repo, &format!("{name}-{version}"), vec![asset]);
}

/// The same version can be packaged again, which the names of files tell as
/// well.
#[tokio::test]
async fn packaged_again() {
    let env = Env::new().await;
    let release = |version: &str| {
        let name = format!("tool-{version}-{}.tar.gz", target());
        let asset = Asset::new(&name, tar_gz(&[Item::Program("tool", program(version))]));
        env.server
            .release("owner/tool", &format!("v{version}"), vec![asset]);
    };

    release("14.2.1-1.1");
    env.ok(&["install", "owner/tool"]).await;
    assert_eq!(env.ok(&["outdated"]).await.stdout, "");

    release("14.2.1-1.2");
    let output = env.ok(&["outdated"]).await;
    assert_eq!(output.stdout, "tool  14.2.1-1.1  14.2.1-1.2\n");

    env.ok(&["update"]).await;
    let program = env.package("tool/14.2.1-1.2/tool");
    assert_eq!(env.read(program), crate::program("14.2.1-1.2"));
    assert!(env.exists(env.package("tool/14.2.1-1.1")));
    assert_eq!(env.ok(&["outdated"]).await.stdout, "");
    env.verifies().await;
}

#[tokio::test]
async fn repository_names() {
    let env = Env::new().await;
    release_in(&env, "owner/Project", "tool", "1.0");
    env.ok(&["install", "owner/Project"]).await;
    release_in(&env, "owner/Project", "tool", "2.0");

    for name in ["project", "Project", "tool"] {
        let output = env.ok(&["outdated", name]).await;
        assert_eq!(output.stdout, "tool  1.0  2.0\n", "{name}");
        env.ok(&["pick", name, "*.tar.gz"]).await;
        env.ok(&["pick", name, "--reset"]).await;
        env.ok(&["release", name, "tool-*"]).await;
        env.ok(&["release", name, "--reset"]).await;
    }

    env.ok(&["update", "project", "tool"]).await;
    assert_eq!(env.bin(), pairs(&[("tool", "tool/2.0/tool")]));

    // Several versions of a package are still the same package.
    let output = env.ok(&["verify", "tool@2.0", "project"]).await;
    assert_eq!(output.stdout, "tool 2.0: ok\ntool 1.0: ok\n");

    env.fails(&["use", "project"], "has several versions: ")
        .await;
    env.fails(
        &["use", "project@3.0"],
        "tool 3.0 is not installed, but 1.0, 2.0 is",
    )
    .await;
    env.ok(&["use", "project@1.0"]).await;
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0/tool")]));

    let output = env.ok(&["remove", "project@1.0"]).await;
    assert!(
        output.stderr.contains("tool 2.0 is still installed"),
        "{output:#?}"
    );

    env.ok(&["install", "owner/Project@tool-1.0"]).await;
    let output = env.ok(&["remove", "project", "tool"]).await;
    assert!(!output.stderr.contains("still installed"), "{output:#?}");
    assert_eq!(env.ok(&["list"]).await.stdout, "");
    env.fails(&["remove", "project"], "project is not installed")
        .await;
}

#[tokio::test]
async fn overlapping_repository_names() {
    let env = Env::new().await;

    for (repo, name) in [
        ("owner/mono", "one"),
        ("owner/mono", "two"),
        ("other/mono", "three"),
        ("owner/single", "mono"),
    ] {
        release_in(&env, repo, name, "1.0");
        env.ok(&["install", &format!("{repo}@{name}-1.0")]).await;
    }

    // The name of a package goes before that of a repository, even if it does
    // not have the version.
    let output = env.ok(&["verify", "mono"]).await;
    assert_eq!(output.stdout, "mono 1.0: ok\n");
    env.fails(&["use", "mono@2.0"], "mono 2.0 is not installed")
        .await;
    env.ok(&["remove", "mono"]).await;

    let before = env.ok(&["list"]).await.stdout;
    assert_eq!(before.lines().count(), 3);

    for args in [
        ["remove", "one", "mono"].as_slice(),
        &["remove", "mono@1.0"],
        &["use", "mono@1.0"],
        &["verify", "mono"],
        &["outdated", "mono"],
        &["update", "mono"],
    ] {
        env.fails(args, "one, three, two").await;
    }

    assert_eq!(env.ok(&["list"]).await.stdout, before);

    env.ok(&["remove", "two", "three"]).await;
    env.ok(&["remove", "mono"]).await;
    assert_eq!(env.ok(&["list"]).await.stdout, "");
}

#[tokio::test]
async fn interrupted_installations_are_cleaned_up() {
    let env = Env::new().await;
    env.release("tool", "1.0");

    // As left behind by being killed before and after moving it into place.
    for dir in [".staging/0/a", "tool/1.0/b"] {
        env.put(env.package(dir).join("file"), b"x");
    }

    env.ok(&["install", "owner/tool"]).await;
    assert_eq!(env.ok(&["verify"]).await.stdout, "tool 1.0: ok\n");
    assert!(!env.exists(env.package("tool/1.0/b")));
    assert!(!env.exists(env.package(".staging/0")));
}

/// Fail every change to the filesystem that is involved in something, one at a
/// time, along with however many come after it.
async fn failing<F>(least: usize, times: usize, f: impl Fn(Env, usize) -> F)
where
    F: Future<Output = bool>,
{
    for after in 0.. {
        let env = Env::new().await;
        env.release("tool", "1.0");
        env.ok(&["install", "owner/tool"]).await;
        env.release("tool", "2.0");
        let _ = env.fs.fail(after, times);

        if f(env, after).await {
            // Make sure that something did fail up until now.
            assert!(after > least, "{after}");
            break;
        }
    }
}

#[tokio::test]
async fn updating_can_be_retried() {
    failing(20, usize::MAX, |env, after| async move {
        let output = env.run(&["update"]).await;
        let _ = env.fs.fail(0, 0);

        // There is a version which works no matter what.
        assert!(env.exists(env.path("bin/tool")), "{after}: {output:#?}");

        env.ok(&["update"]).await;
        assert_eq!(env.bin(), pairs(&[("tool", "tool/2.0/tool")]), "{after}");
        assert!(env.exists(env.path("share/man/man1/tool.1")));

        let verified = env.ok(&["verify"]).await;
        assert_eq!(verified.stdout, "tool 1.0: ok\ntool 2.0: ok\n");

        let staging = env.fs.list(env.package(".staging"));
        assert!(staging.is_empty(), "{after}: {staging:?}");
        output.ok
    })
    .await;
}

/// What an interrupted run left under a temporary name is removed once the
/// process that left it is gone, but only if it is something stuva generates.
#[tokio::test]
async fn interrupted_leftovers_are_cleared() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    env.release("tool", "2.0");

    // This process is done with what it left once it applies something else,
    // and the first process is always running.
    let ours = std::process::id();
    let target = env.unpacked("tool/1.0/tool");
    let generated = env.path(&format!("bin/.stuva-{ours}-7"));
    let running = env.path("bin/.stuva-1-0");
    let other = env.path(&format!("bin/.stuva-{ours}-8"));
    env.fs.symlink(&target, &generated).unwrap();
    env.fs.symlink(&target, &running).unwrap();
    env.put(&other, "mine");

    let output = env.ok(&["update"]).await;

    assert!(env.fs.symlink_metadata(&generated).is_err(), "{output:#?}");
    assert!(env.fs.symlink_metadata(&running).is_ok(), "{output:#?}");
    assert_eq!(env.read(&other), b"mine");
    let left = format!("leaving {} alone", other.display());
    assert!(output.stderr.contains(&left), "{output:#?}");
    assert_eq!(env.in_use("tool").as_deref(), Some("2.0"));
}

#[tokio::test]
async fn failed_updates_are_undone() {
    failing(20, 1, |env, after| async move {
        let before = env.fs.list(env.path("bin"));
        let output = env.run(&["update"]).await;
        let _ = env.fs.fail(0, 0);

        let installed = env.ok(&["list"]).await.stdout;
        let verified = env.ok(&["verify"]).await.stdout;

        // Something which does not matter can fail without anything else
        // doing so.
        if installed.contains("2.0") {
            assert_eq!(env.bin(), pairs(&[("tool", "tool/2.0/tool")]), "{after}");
            assert_eq!(verified, "tool 1.0: ok\ntool 2.0: ok\n", "{after}");
        } else {
            assert!(!output.ok, "{after}: {output:#?}");
            assert_eq!(env.fs.list(env.path("bin")), before);
            assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0/tool")]), "{after}");
            assert_eq!(verified, "tool 1.0: ok\n", "{after}: {output:#?}");
            assert!(!env.exists(env.package("tool/2.0")), "{after}");
        }

        output.ok && after > 40
    })
    .await;
}

#[tokio::test]
async fn failed_replacements_are_undone() {
    failing(20, 1, |env, after| async move {
        let output = env.run(&["install", "owner/tool@v1.0", "--force"]).await;
        let _ = env.fs.fail(0, 0);

        assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0/tool")]), "{after}");
        let verified = env.run(&["verify"]).await.stdout;
        assert_eq!(verified, "tool 1.0: ok\n", "{after}: {output:#?}");
        output.ok && after > 40
    })
    .await;
}

#[tokio::test]
async fn failed_switches_are_undone() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    env.release("tool", "2.0");
    env.ok(&["update"]).await;

    let (one, two) = (
        pairs(&[("tool", "tool/1.0/tool")]),
        pairs(&[("tool", "tool/2.0/tool")]),
    );

    let mut failed = 0;

    for after in 0..40 {
        let _ = env.fs.fail(after, 1);
        let output = env.run(&["use", "tool@1.0"]).await;
        let _ = env.fs.fail(0, 0);
        env.ok(&["verify"]).await;

        if output.ok {
            assert_eq!(env.bin(), one, "{after}: {output:#?}");
            env.ok(&["use", "tool@2.0"]).await;
        } else {
            assert_eq!(env.bin(), two, "{after}: {output:#?}");
            failed += 1;
        }
    }

    assert!(failed > 4, "{failed}");
}

#[tokio::test]
async fn removing_can_be_retried() {
    failing(2, usize::MAX, |env, _| async move {
        let output = env.run(&["remove", "tool"]).await;
        let _ = env.fs.fail(0, 0);

        env.ok(&["install", "owner/tool@v1.0", "--force"]).await;
        assert_eq!(env.ok(&["verify"]).await.stdout, "tool 1.0: ok\n");
        env.ok(&["remove", "tool"]).await;
        assert_eq!(env.bin(), []);
        assert!(env.fs.list(env.package("")).is_empty());
        output.ok
    })
    .await;
}

impl Env {
    /// Install versions of a package one after the other, keeping all of them.
    async fn install_versions(&self, name: &str, versions: &[&str]) {
        self.configure("keep_versions = 100\n");

        for version in versions {
            self.release(name, version);
            self.ok(&["install", &format!("owner/{name}@v{version}")])
                .await;
        }

        self.configure("");
    }

    /// The versions of a package which are there, both recorded and on disk.
    async fn versions(&self, name: &str) -> Vec<String> {
        let output = self.ok(&["list"]).await.stdout;

        let listed = output
            .lines()
            .map(|line| line.trim_start_matches('*').split_whitespace())
            .filter_map(|mut columns| (columns.next()? == name).then(|| columns.next())?)
            .map(str::to_owned)
            .collect::<Vec<_>>();

        for version in &listed {
            assert!(self.exists(self.package(name).join(version)), "{version}");
        }

        let mut on_disk = self
            .fs
            .list(self.package(name))
            .into_iter()
            .filter_map(|path| {
                let path = path.strip_prefix(self.package(name)).ok()?.to_owned();
                Some(path.iter().next()?.to_str()?.to_owned())
            })
            .filter(|version| version != "current")
            .collect::<Vec<_>>();

        on_disk.sort();
        on_disk.dedup();
        let mut sorted = listed.clone();
        sorted.sort();
        assert_eq!(on_disk, sorted);
        listed
    }
}

#[tokio::test]
async fn prunes_old_versions() {
    let env = Env::new().await;
    env.install_versions("tool", &["1.0", "2.0", "3.0", "4.0"])
        .await;
    env.install_versions("other", &["1.0", "2.0", "3.0"]).await;
    env.configure("keep_archives = 100\n");

    // Installing never removes anything, whatever the configuration is.
    env.release("tool", "5.0");
    env.ok(&["install", "owner/tool"]).await;
    assert_eq!(env.versions("tool").await.len(), 5);

    let output = env.fails(&["prune", "other", "tool@1.0"], "").await;
    assert_eq!(
        output.hints(),
        ["use `stuva remove tool@1.0` to remove a specific version"]
    );
    env.fails(&["prune", "other", "missing"], "missing is not installed")
        .await;
    assert_eq!(env.versions("other").await.len(), 3);

    // Each version is a program of 67 bytes, along with files of 6 and 8.
    let output = env.ok(&["prune", "tool"]).await;
    assert_eq!(
        output.notes(),
        [
            "Removed tool 1.0\n  removed directory /root/share/stuva/packages/tool/1.0",
            "Removed tool 2.0\n  removed directory /root/share/stuva/packages/tool/2.0",
            "Removed tool 3.0\n  removed directory /root/share/stuva/packages/tool/3.0",
            "Freed 243 B",
        ]
    );
    assert_eq!(env.versions("tool").await, ["4.0", "5.0"]);
    assert_eq!(env.versions("other").await.len(), 3);
    assert_eq!(env.bin().len(), 2);

    let output = env.ok(&["prune"]).await;
    assert!(output.stderr.contains("Removed other 1.0"), "{output:#?}");
    assert_eq!(env.versions("other").await, ["2.0", "3.0"]);

    let output = env.ok(&["prune"]).await;
    assert_eq!(output.notes(), ["There is nothing to remove"]);
    env.ok(&["verify"]).await;
}

#[tokio::test]
async fn pruning_keeps_the_active_version() {
    let env = Env::new().await;
    env.install_versions("tool", &["1.0", "2.0", "3.0"]).await;
    env.ok(&["use", "tool@1.0"]).await;

    // The other one is what was used before switching.
    env.ok(&["prune"]).await;
    assert_eq!(env.versions("tool").await, ["1.0", "3.0"]);
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0/tool")]));

    env.configure("keep_versions = 1\n");
    env.ok(&["prune"]).await;
    assert_eq!(env.versions("tool").await, ["1.0"]);
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0/tool")]));
}

#[tokio::test]
async fn pruning_takes_archives_along() {
    let env = Env::new().await;
    env.install_versions("tool", &["1.0", "2.0", "3.0"]).await;
    let name = |version: &str| format!("tool-{version}-{}.tar.gz", target());

    // Still among the last installations.
    env.ok(&["prune"]).await;
    assert_eq!(env.cached(), [name("1.0"), name("2.0"), name("3.0")]);

    env.configure("keep_archives = 0\n");
    let output = env.ok(&["prune"]).await;
    let [note, freed] = &output.notes()[..] else {
        panic!("{output:#?}");
    };
    assert!(note.starts_with("Removed 1 file ("), "{output:#?}");
    assert!(
        note.contains("\n  removed file /root/cache/stuva/archives/"),
        "{output:#?}"
    );
    assert!(freed.ends_with(" of it in the cache"), "{output:#?}");
    assert_eq!(env.cached(), [name("2.0"), name("3.0")]);

    // The same goes for what is removed by an update.
    env.release("tool", "4.0");
    let output = env.ok(&["update"]).await;
    assert!(output.stderr.contains("Removed tool 2.0"), "{output:#?}");
    assert!(output.stderr.contains(" of it in the cache"), "{output:#?}");
    assert_eq!(env.cached(), [name("3.0"), name("4.0")]);
}

#[tokio::test]
async fn pruning_leaves_changed_versions_alone() {
    let env = Env::new().await;
    env.install_versions("tool", &["1.0", "2.0", "3.0", "4.0"])
        .await;
    env.put(env.package("tool/1.0/README.md"), b"changed");
    env.put(env.package("tool/1.0/new"), [0; 1000]);

    let output = env
        .fails(&["prune"], "tool 1.0 has changed since it was installed")
        .await;
    assert!(output.stderr.contains("README.md (modified)"));
    assert!(output.stderr.contains("Removed tool 2.0"), "{output:#?}");
    assert!(output.stderr.contains("Freed 81 B"), "{output:#?}");
    assert_eq!(env.versions("tool").await, ["1.0", "3.0", "4.0"]);

    // Nothing that an update fails over.
    env.release("tool", "5.0");
    let output = env.ok(&["update"]).await;
    assert!(output.stderr.contains("tool 1.0 has changed"));
    assert!(output.stderr.contains("Removed tool 3.0"), "{output:#?}");
    assert!(!output.stderr.contains("error"), "{output:#?}");
    assert_eq!(env.versions("tool").await, ["1.0", "4.0", "5.0"]);

    // Counts what is there, rather than what was installed.
    let output = env.ok(&["prune", "--force"]).await;
    assert!(output.stderr.contains("Freed 1.1 KiB"), "{output:#?}");
    assert_eq!(env.versions("tool").await, ["4.0", "5.0"]);
}

#[tokio::test]
async fn updating_removes_old_versions() {
    let env = Env::new().await;
    env.install_versions("tool", &["1.0", "2.0", "3.0"]).await;
    env.install_versions("other", &["1.0", "2.0", "3.0"]).await;
    env.configure("keep_archives = 100\n");
    env.ok(&["use", "tool@1.0"]).await;

    env.ok(&["update"]).await;
    assert_eq!(env.versions("tool").await.len(), 3);

    // What was in use until now is kept, despite being the oldest. Nothing
    // else is touched.
    env.release("tool", "4.0");
    let output = env.ok(&["update"]).await;
    let notes = output.notes();
    assert!(
        notes.ends_with(&[
            "Installed tool 4.0, up from 3.0 (tool)",
            "Removed tool 2.0\n  removed directory /root/share/stuva/packages/tool/2.0",
            "Removed tool 3.0\n  removed directory /root/share/stuva/packages/tool/3.0",
            "Freed 162 B",
        ]),
        "{output:#?}"
    );
    assert_eq!(env.versions("tool").await, ["1.0", "4.0"]);
    assert_eq!(env.versions("other").await.len(), 3);

    env.ok(&["use", "tool@1.0"]).await;
    env.ok(&["use", "tool@4.0"]).await;

    env.configure("keep_versions = 1\n");
    env.release("tool", "5.0");
    env.ok(&["update"]).await;
    assert_eq!(env.versions("tool").await, ["5.0"]);
    assert_eq!(env.read(env.path("bin/tool")), program("5.0"));
    assert!(env.exists(env.path("share/man/man1/tool.1")));
}

#[tokio::test]
async fn failed_updates_remove_nothing() {
    let env = Env::new().await;
    env.install_versions("tool", &["1.0", "2.0", "3.0"]).await;

    let name = format!("tool-4.0-{}.tar.gz", target());
    let asset = Asset::new(&name, b"not an archive".to_vec());
    env.server.release("owner/tool", "v4.0", vec![asset]);

    let output = env.fails(&["update"], "").await;
    let update = output.described.group("update").task("tool");
    assert_eq!(update.error(), Some("reading the archive"), "{output:#?}");
    assert_eq!(env.versions("tool").await, ["1.0", "2.0", "3.0"]);
}

#[tokio::test]
async fn failing_to_remove_old_versions_does_not_fail_updates() {
    // More than the number of changes there are to fail.
    const CHANGES: usize = 80;

    let mut warned = 0;

    for after in 0..=CHANGES {
        let env = Env::new().await;
        env.configure("keep_versions = 1\nkeep_archives = 0\n");
        env.release("tool", "1.0");
        env.ok(&["install", "owner/tool"]).await;
        env.release("tool", "2.0");

        let _ = env.fs.fail(after, 1);
        let output = env.run(&["update"]).await;
        let _ = env.fs.fail(0, 0);

        // Otherwise it was the update itself that failed.
        if output.stderr.contains("Installed tool 2.0") {
            assert!(output.ok, "{after}: {output:#?}");
            assert_eq!(env.bin(), pairs(&[("tool", "tool/2.0/tool")]), "{after}");
            assert!(env.exists(env.path("share/man/man1/tool.1")), "{after}");
            env.ok(&["verify", "tool@2.0"]).await;

            if output.stderr.contains("could not clean up old installs") {
                warned += 1;
            }
        }

        if after == CHANGES {
            assert!(!output.stderr.contains("could not"), "{output:#?}");
            assert_eq!(env.versions("tool").await, ["2.0"]);
            assert_eq!(env.cached().len(), 1);
        }
    }

    // Both the version and its archive.
    assert!(warned >= 2, "{warned}");
}

#[tokio::test]
async fn warnings_show_what_can_be_done() {
    let env = Env::new().await;
    env.configure("keep_versions = 1\n");
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    env.put(env.package("tool/1.0/notes.txt"), "mine");
    env.release("tool", "2.0");

    let output = env.ok(&["update"]).await;
    let warnings = output.described.warnings();
    let [left, warning] = &warnings[..] else {
        panic!("{output:#?}");
    };

    let expected = "tool: these were added or changed in 1.0, and are not in 2.0: notes.txt";
    assert_eq!(left.message(), expected);
    assert_eq!(
        warning.message(),
        "could not clean up old installs: tool 1.0 has changed since it was installed:\n  notes.txt (added)",
    );
    assert_eq!(
        warning.hints(),
        [
            "use `stuva files keep tool notes.txt` to keep what was added or changed in the version that is in use, or `stuva files ignore tool notes.txt` if it does not matter",
            "use `stuva files edit tool` to choose for each of them",
            "use `stuva prune tool --force` to remove it anyway",
            "use `stuva prune` to try again",
        ]
    );
}

/// What is asked about a project which is only for Windows.
const ASKS_WINDOWS: &str = "install it to be run through Wine?";
const ASKS_DESKTOP: &str = "add vodka-launcher to the menu of applications?";

/// The image in the icon of the launcher, and the icon itself.
fn icon(color: u8) -> (Vec<u8>, Vec<u8>) {
    let pixels = [color, 0, 0, 255].repeat(32 * 32);
    let image = ico::IconImage::from_rgba_data(32, 32, pixels.clone());
    let entry = ico::IconDirEntry::encode_as_png(&image).unwrap();
    (pixels, entry.data().to_vec())
}

/// An archive which is structured like `vodka-win64.zip` of skuza-oss/vodka: a
/// program to run in a terminal, and a graphical one which starts it.
fn vodka_zip(color: u8) -> Vec<u8> {
    let (_, image) = icon(color);
    let program = windows_program(false, None, &[]);
    let launcher = windows_program(true, Some("VODKA"), &[(32, &image)]);

    zip(&[
        Item::File("vodka.exe", &program),
        Item::File("vodka-launcher.exe", &launcher),
        Item::File("README.md", b"readme"),
        Item::File("scripts/get-runtimes.ps1", b"param()"),
        Item::File("shader-replace/002e93a6cc2aa355.compute.dxil", b"DXBC"),
    ])
}

/// A program with several icons, where the third one is damaged, along with
/// another one that has an icon.
fn game_zip() -> Vec<u8> {
    let [(_, a), (_, b), (_, c)] = [icon(1), icon(2), icon(3)];

    let game = windows_program_with(
        true,
        Some("Game"),
        &[
            (Id::Text("MAIN"), &[(32, &a)]),
            (Id::Number(2), &[(32, &b)]),
            (Id::Number(3), &[(32, b"damaged")]),
            (Id::Number(40), &[(32, &c)]),
        ],
    );

    zip(&[
        Item::File("game.exe", &game),
        Item::File(
            "extra/tool.dat.exe",
            &windows_program(false, None, &[(32, &a)]),
        ),
        Item::File("README.md", b"readme"),
    ])
}

fn release_vodka(env: &Env, version: &str, color: u8) {
    let assets = vec![
        Asset::new("SHA256SUMS.txt", b"sums".to_vec()),
        Asset::new("VODKA-Setup.exe", windows_program(true, None, &[])),
        Asset::new("vodka-win64.zip", vodka_zip(color)),
    ];
    env.server
        .release("owner/vodka", &format!("v{version}"), assets);
}

impl Env {
    /// What is in a file that is exposed, where paths are to the version in use
    /// if they go through `current`.
    fn text(&self, path: &str) -> String {
        let text = String::from_utf8(self.read(self.path(path))).unwrap();
        // Paths in scripts are relative to the home directory.
        let packages = "stuva/packages/";
        let mut parts = text.split(packages);
        let mut out = parts.next().unwrap().to_owned();

        for part in parts {
            out.push_str(packages);
            out.push_str(&self.versioned(part));
        }

        out
    }

    /// The names of what is exposed in `bin`.
    fn commands(&self) -> Vec<String> {
        self.bin().into_iter().map(|(name, _)| name).collect()
    }
}

const DESKTOP: &str = "share/applications/vodka-launcher.desktop";
const ICON: &str = "share/stuva/icons/vodka-launcher.png";

#[tokio::test]
async fn windows_is_asked_about_once() {
    let env = Env::new().await;
    release_vodka(&env, "0.6.1", 1);

    // There is no one to ask.
    let args = ["install", "owner/vodka"];
    let output = env
        .fails_hinting(&args, "", &["use --platform windows"])
        .await;
    assert!(output.stderr.contains("vodka-win64.zip"), "{output:#?}");
    assert!(output.asked.is_empty(), "{output:#?}");

    for answers in [
        &[(ASKS_WINDOWS, "n")][..],
        &[(ASKS_WINDOWS, "")],
        &[],
        &[(ASKS_WINDOWS, "what")],
    ] {
        let output = env.answer(&args, answers).await;
        assert!(!output.ok, "{output:#?}");
        assert!(output.asks(ASKS_WINDOWS), "{output:#?}");
        assert!(output.stderr.contains("declined"), "{output:#?}");
        assert!(env.bin().is_empty());
        assert_eq!(env.server.downloads(), 0);
    }

    let output = env
        .answer(&args, &[(ASKS_WINDOWS, "y"), (ASKS_DESKTOP, "Y")])
        .await;
    assert!(output.ok, "{output:#?}");
    assert_eq!(output.asked, [ASKS_WINDOWS, ASKS_DESKTOP]);
    assert_eq!(env.commands(), ["vodka", "vodka-launcher"]);

    let script = env.text("bin/vodka");
    let exe = env.unpacked("vodka/0.6.1/vodka.exe");
    assert!(script.starts_with("#!/bin/sh\n"), "{script}");
    assert_eq!(Path::new(&env.finds("bin/vodka", "program")), exe);
    assert!(script.contains("\ngraphical=no\n"), "{script}");
    let launcher = env.text("bin/vodka-launcher");
    assert!(launcher.contains("\ngraphical=yes\n"), "{launcher}");
    let metadata = env.fs.symlink_metadata(env.path("bin/vodka")).unwrap();
    assert!(metadata.executable());

    // Neither is asked about again, whatever is done with it.
    for args in [&args[..], &["install", "owner/vodka", "--force"]] {
        let output = env.answer(args, &[]).await;
        assert!(output.ok, "{output:#?}");
        assert!(output.asked.is_empty(), "{output:#?}");
        assert!(env.exists(env.path(DESKTOP)));
    }

    release_vodka(&env, "0.7.0", 2);
    assert_eq!(env.ok(&["outdated"]).await.stdout, "vodka  0.6.1  0.7.0\n");
    let output = env.answer(&["update"], &[]).await;
    assert!(output.ok, "{output:#?}");
    assert!(output.asked.is_empty(), "{output:#?}");
    assert!(env.text("bin/vodka").contains("vodka/0.7.0/vodka.exe"));
    assert!(env.text(DESKTOP).contains("vodka/0.7.0\n"));

    // It is once the package is gone.
    env.ok(&["remove", "vodka"]).await;
    let output = env.answer(&args, &[]).await;
    assert!(output.asks(ASKS_WINDOWS), "{output:#?}");
}

#[tokio::test]
async fn windows_is_agreed_to_up_front() {
    let env = Env::new().await;
    release_vodka(&env, "0.6.1", 1);

    let args = ["install", "owner/vodka", "--platform", "windows"];
    let output = env.ok(&args).await;
    assert!(output.stderr.contains("use --desktop"), "{output:#?}");
    assert!(!env.exists(env.path(DESKTOP)));

    release_vodka(&env, "0.7.0", 1);
    env.ok(&["update"]).await;
    assert!(env.text("bin/vodka").contains("vodka/0.7.0/vodka.exe"));

    // Files for this platform are not switched to on their own.
    let both = |version: &str| {
        env.server.release(
            "owner/vodka",
            &format!("v{version}"),
            vec![
                Asset::new("vodka-win64.zip", vodka_zip(3)),
                Asset::new(
                    &format!("vodka-{}.tar.gz", target()),
                    tar_gz(&[Item::Program("vodka", program("native"))]),
                ),
            ],
        );
    };

    both("0.8.0");
    env.ok(&["update"]).await;
    assert!(env.text("bin/vodka").contains("vodka/0.8.0/vodka.exe"));

    // Until that is asked for, which is remembered as well.
    both("0.9.0");
    let os = std::env::consts::OS;
    env.ok(&["install", "owner/vodka", "--platform", os]).await;
    assert_eq!(env.bin(), pairs(&[("vodka", "vodka/0.9.0/vodka")]));

    both("0.10.0");
    env.ok(&["update"]).await;
    assert_eq!(env.bin(), pairs(&[("vodka", "vodka/0.10.0/vodka")]));

    let args = ["stuva", "install", "a/b", "--platform", "vodka"];
    assert!(Opts::try_parse_from(args).is_err());
}

#[tokio::test]
async fn windows_from_a_file() {
    let env = Env::new().await;

    let path = env.path("vodka-0.6.1.zip");
    env.put(&path, vodka_zip(1));
    let path = path.to_str().unwrap();

    env.fails_hinting(&["install", path], "", &["use --platform windows"])
        .await;
    let output = env.ok(&["inspect", path]).await;
    assert!(output.stdout.contains("--platform windows"), "{output:#?}");

    let output = env
        .ok(&["inspect", path, "--platform", "windows", "--desktop"])
        .await;
    for expected in [
        "bin/vodka uses Wine to run vodka.exe",
        "vodka-launcher.desktop starts vodka-launcher.exe",
        "vodka-launcher.png is the icon of vodka-launcher.exe",
    ] {
        assert!(output.stdout.contains(expected), "{expected}: {output:#?}");
    }

    let output = env.answer(&["install", path], &[(ASKS_WINDOWS, "n")]).await;
    assert!(!output.ok, "{output:#?}");
    assert!(output.stderr.contains("declined"), "{output:#?}");

    // Input which ends decides nothing about the menu, so it is asked again.
    let output = env
        .answer(&["install", path], &[(ASKS_WINDOWS, "yes")])
        .await;
    assert!(output.ok, "{output:#?}");
    assert_eq!(output.asked, [ASKS_WINDOWS, ASKS_DESKTOP]);
    let instead = "use --desktop to add vodka-launcher to the menu of applications";
    let hints = output.hints();
    assert_eq!(
        hints.iter().filter(|h| **h == instead).count(),
        1,
        "{output:#?}"
    );
    assert!(!env.exists(env.path(DESKTOP)));

    let answers = [(ASKS_WINDOWS, "yes"), (ASKS_DESKTOP, "no")];
    let output = env.answer(&["install", path, "--force"], &answers).await;
    assert_eq!(output.asked, [ASKS_DESKTOP], "{output:#?}");
    assert!(output.ok, "{output:#?}");
    assert_eq!(env.commands(), ["vodka", "vodka-launcher"]);
    assert!(!env.exists(env.path(DESKTOP)));

    // Saying no is remembered as well.
    let output = env.answer(&["install", path, "--force"], &[]).await;
    assert!(output.ok, "{output:#?}");
    assert!(output.asked.is_empty(), "{output:#?}");
    assert!(!output.stderr.contains("--desktop"), "{output:#?}");
    assert!(!env.exists(env.path(DESKTOP)));
}

#[tokio::test]
async fn menu_entries_are_tracked() {
    let env = Env::new().await;
    release_vodka(&env, "0.6.1", 7);

    let install = ["install", "owner/vodka", "--platform", "windows"];
    env.ok(&[&install[..], &["--desktop"]].concat()).await;

    let dir = env.package("vodka/0.6.1");
    assert_eq!(
        env.text(DESKTOP),
        format!(
            "# stuva-package: vodka\n[Desktop Entry]\nType=Application\nName=VODKA\nExec={}\nIcon={}\nPath={}\nStartupWMClass=vodka-launcher.exe\n",
            env.path("bin/vodka-launcher").display(),
            env.path(ICON).display(),
            dir.display()
        )
    );

    let png = env.read(env.path(ICON));
    let image = ico::IconImage::read_png(io::Cursor::new(png)).unwrap();
    assert_eq!(image.rgba_data(), icon(7).0);

    // Only the graphical program has one.
    assert_eq!(env.fs.list(env.path("share/applications")).len(), 1);
    assert_eq!(env.ok(&["verify"]).await.stdout, "vodka 0.6.1: ok\n");

    // Everything that was generated is checked, and restored.
    for path in ["bin/vodka", DESKTOP, ICON] {
        let path = env.path(path);
        let before = env.read(&path);

        let mut data = before.clone();
        data.push(b'\n');
        env.put(&path, data);

        let output = env.run(&["verify"]).await;
        assert!(!output.ok);
        let expected = format!("vodka 0.6.1: changed\n  replaced {}\n", path.display());
        assert_eq!(output.stdout, expected);

        env.remove(&path);
        assert!(!env.run(&["verify"]).await.ok);

        env.ok(&["install", "owner/vodka", "--force"]).await;
        assert_eq!(env.read(&path), before);
        assert_eq!(env.ok(&["verify"]).await.stdout, "vodka 0.6.1: ok\n");
    }

    // It can be changed without unpacking anything again, so what programs
    // have put next to themselves is left alone.
    env.put(env.package("vodka/0.6.1/settings.ini"), b"mine");
    env.ok(&["install", "owner/vodka", "--no-desktop"]).await;
    assert!(!env.exists(env.path(DESKTOP)));
    assert!(!env.exists(env.path(ICON)));
    assert_eq!(env.commands(), ["vodka", "vodka-launcher"]);

    env.ok(&["install", "owner/vodka", "--desktop"]).await;
    assert!(env.exists(env.path(DESKTOP)));
    assert!(env.exists(env.path(ICON)));
    assert_eq!(env.read(env.package("vodka/0.6.1/settings.ini")), b"mine");

    // Switching versions takes them along.
    release_vodka(&env, "0.7.0", 8);
    env.ok(&["update"]).await;
    let newer = env.read(env.path(ICON));
    env.ok(&["use", "vodka@0.6.1"]).await;
    assert_ne!(env.read(env.path(ICON)), newer);
    assert!(env.text(DESKTOP).contains("vodka/0.6.1\n"));

    // Nothing is left behind, apart from what someone else has put there.
    env.remove(env.path(ICON));
    env.put(env.path(ICON), b"mine");
    env.ok(&["remove", "vodka", "--force"]).await;
    assert!(env.bin().is_empty());
    assert!(!env.exists(env.path(DESKTOP)));
    assert_eq!(env.read(env.path(ICON)), b"mine");
}

#[tokio::test]
async fn menu_entries_do_not_replace_others() {
    let env = Env::new().await;
    release_vodka(&env, "0.6.1", 1);
    env.put(env.path(DESKTOP), b"mine");

    let args = [
        "install",
        "owner/vodka",
        "--platform",
        "windows",
        "--desktop",
    ];
    let output = env.ok(&args).await;
    assert!(output.hints().contains(&REPLACE), "{output:#?}");
    assert_eq!(env.text(DESKTOP), "mine");
    assert_eq!(env.commands(), ["vodka", "vodka-launcher"]);
    env.verifies().await;
}

#[tokio::test]
async fn reads_compressed_responses() {
    let env = Env::new().await;
    env.server.compress();
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    env.release("tool", "2.0");
    assert!(env.ok(&["outdated"]).await.stdout.contains("2.0"));
    env.ok(&["update"]).await;
    assert_eq!(env.read(env.path("bin/tool")), program("2.0"));
}

/// Line up the cells of `rows`, two spaces apart.
fn aligned(rows: Vec<Vec<String>>) -> String {
    let mut widths = Vec::new();

    for row in &rows {
        widths.resize(widths.len().max(row.len()), 0);

        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }

    rows.iter().fold(String::new(), |mut out, row| {
        let line = row
            .iter()
            .zip(&widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect::<Vec<_>>()
            .join("  ");

        out.push_str(line.trim_end());
        out.push('\n');
        out
    })
}

/// Making a file in memory executable or not.
trait Executable {
    fn set_executable(&self, path: impl AsRef<Path>, executable: bool) -> io::Result<()>;
}

impl Executable for Memory {
    fn set_executable(&self, path: impl AsRef<Path>, executable: bool) -> io::Result<()> {
        let mode = if executable { 0o755 } else { 0o644 };
        self.set_permissions(path, Permissions::from_mode(mode))
    }
}

#[path = "../support/memory.rs"]
mod test_memory;
