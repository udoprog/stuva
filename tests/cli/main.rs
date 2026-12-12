//! Runs stuva against a local server which pretends to be GitHub, with
//! everything it does confined to a temporary directory through the XDG
//! environment variables.

mod fixtures;
mod server;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::fixtures::{Item, program, tar_gz, target, zip};
use crate::server::{Asset, Server};

struct Env {
    dir: tempfile::TempDir,
    server: Server,
}

#[derive(Debug)]
struct Output {
    ok: bool,
    stdout: String,
    stderr: String,
}

impl Env {
    fn new() -> Self {
        let server = Server::start();
        let dir = tempfile::tempdir().unwrap();
        let env = Self { dir, server };
        env.configure("");
        env
    }

    fn configure(&self, extra: &str) {
        let config = self.path("config/stuva");
        fs::create_dir_all(&config).unwrap();
        let text = format!("github_api = {:?}\n{extra}", self.server.url("api"));
        fs::write(config.join("config.toml"), text).unwrap();
    }

    fn path(&self, path: &str) -> PathBuf {
        self.dir.path().join(path)
    }

    fn package(&self, path: &str) -> PathBuf {
        self.path("share/stuva/packages").join(path)
    }

    fn run(&self, args: &[&str]) -> Output {
        // Nothing of what is set outside of the test gets to matter, least of
        // all the home directory.
        let output = Command::new(env!("CARGO_BIN_EXE_stuva"))
            .args(args)
            .env_clear()
            .env("PATH", self.path("bin"))
            .env("XDG_DATA_HOME", self.path("share"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .current_dir(self.dir.path())
            .output()
            .unwrap();

        Output {
            ok: output.status.success(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }

    #[track_caller]
    fn ok(&self, args: &[&str]) -> Output {
        let output = self.run(args);
        assert!(output.ok, "{args:?}: {output:#?}");
        output
    }

    #[track_caller]
    fn fails(&self, args: &[&str], expected: &str) -> Output {
        let output = self.run(args);
        assert!(!output.ok, "{args:?}: {output:#?}");
        assert!(output.stderr.contains(expected), "{args:?}: {output:#?}");
        output
    }

    /// What is exposed in `bin`, and what those are links to.
    fn bin(&self) -> Vec<(String, String)> {
        let Ok(dir) = fs::read_dir(self.path("bin")) else {
            return Vec::new();
        };

        let packages = self.package("");

        let mut out = dir
            .map(|entry| {
                let path = entry.unwrap().path();
                let target = fs::read_link(&path).unwrap_or_default();
                let target = target.strip_prefix(&packages).unwrap_or(&target);
                (
                    path.file_name().unwrap().to_str().unwrap().to_owned(),
                    target.to_str().unwrap().to_owned(),
                )
            })
            .collect::<Vec<_>>();

        out.sort();
        out
    }

    fn cached(&self) -> Vec<String> {
        let Ok(dir) = fs::read_dir(self.path("cache/stuva/archives")) else {
            return Vec::new();
        };

        let mut out = dir
            .map(|entry| {
                let name = entry.unwrap().file_name().into_string().unwrap();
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

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|&(a, b)| (a.to_owned(), b.to_owned()))
        .collect()
}

#[test]
fn life_cycle() {
    let env = Env::new();
    env.release("tool", "1.0.0");

    let output = env.ok(&["install", "owner/tool"]);
    assert!(output.stderr.contains("✓ Installed tool 1.0.0 (tool)"));
    assert!(!output.stderr.contains("PATH"), "{output:#?}");
    assert_eq!(output.stdout, "");
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0.0/tool")]));
    assert!(env.path("share/man/man1/tool.1").is_file());

    let mode = fs::metadata(env.path("bin/tool")).unwrap().permissions();
    assert_eq!(mode.mode() & 0o777, 0o755);

    let output = env.ok(&["install", "owner/tool"]);
    assert!(output.stderr.contains("already installed"));

    let output = env.ok(&["outdated"]);
    assert_eq!(output.stdout, "");

    env.release("tool", "1.1.0");
    env.release("tool", "1.10.0");

    let output = env.ok(&["outdated"]);
    assert_eq!(output.stdout, "tool  1.0.0  ->  1.10.0\n");

    env.ok(&["update"]);
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.10.0/tool")]));

    let output = env.ok(&["list"]);
    assert_eq!(
        output.stdout,
        "   tool  1.0.0   github.com/owner/tool\n*  tool  1.10.0  github.com/owner/tool\n"
    );

    env.fails(&["use", "tool"], "1.0.0, 1.10.0");
    env.fails(&["use", "tool@2"], "tool 2 is not installed");
    env.ok(&["use", "tool@1.0.0"]);
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0.0/tool")]));

    // Having switched back does not make it outdated again.
    assert_eq!(env.ok(&["outdated"]).stdout, "");

    env.ok(&["remove", "tool@1.10.0"]);
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0.0/tool")]));

    env.ok(&["remove", "tool"]);
    assert_eq!(env.bin(), []);
    assert!(!env.path("share/man/man1/tool.1").exists());
    assert!(!env.package("tool").exists());
    assert_eq!(env.ok(&["list"]).stdout, "");
    env.fails(&["remove", "tool"], "tool is not installed");
}

#[test]
fn several_at_once() {
    let env = Env::new();
    let names = ["a1", "b2", "c3", "d4", "e5", "f6", "g7", "h8"];

    for name in names {
        env.release(name, "1.0");
    }

    let sources = names.map(|name| format!("owner/{name}"));
    let mut args = vec!["install", "owner/missing"];
    args.extend(sources.iter().map(String::as_str));

    // One of them failing does not affect the rest.
    env.fails(&args, "owner/missing does not exist or has no releases");
    assert_eq!(env.bin().len(), names.len());
    assert_eq!(env.ok(&["verify"]).stdout.matches(": ok").count(), 8);
}

#[test]
fn detects_changes() {
    let env = Env::new();
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]);

    let dir = env.package("tool/1.0");

    // The same size, so only the checksum tells.
    fs::write(dir.join("README.md"), b"README").unwrap();
    fs::write(dir.join("doc/new"), b"").unwrap();
    fs::remove_file(env.path("share/man/man1/tool.1")).unwrap();

    let output = env.run(&["verify"]);
    assert!(!output.ok);
    assert_eq!(
        output.stdout,
        format!(
            "tool 1.0: changed\n  modified README.md\n  added    doc/new\n  replaced {}\n",
            env.path("share/man/man1/tool.1").display()
        )
    );

    env.fails(&["remove", "tool"], "README.md (modified)");
    assert!(dir.exists());

    // Restores everything.
    env.ok(&["install", "owner/tool", "--force"]);
    assert_eq!(env.ok(&["verify"]).stdout, "tool 1.0: ok\n");
    assert!(!dir.join("doc/new").exists());

    fs::set_permissions(dir.join("tool"), fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!env.run(&["verify"]).ok);
    env.ok(&["remove", "tool", "--force"]);
    assert!(!dir.exists());
}

#[test]
fn leaves_others_alone() {
    let env = Env::new();
    env.release("tool", "1.0");

    fs::create_dir_all(env.path("bin")).unwrap();
    fs::write(env.path("bin/tool"), b"mine").unwrap();

    env.fails(&["install", "owner/tool"], "exists, use --force");
    assert_eq!(fs::read(env.path("bin/tool")).unwrap(), b"mine");
    assert_eq!(env.ok(&["list"]).stdout, "");
    assert!(!env.package("tool").exists());
    assert!(!env.path("share/man").exists());

    env.ok(&["install", "owner/tool", "--force"]);
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0/tool")]));

    // Not even --force takes something from another package.
    let args = ["install", "owner/tool", "--as", "other", "--force"];
    env.fails(&args, "belongs to tool");

    // Replaced since it was installed.
    fs::remove_file(env.path("bin/tool")).unwrap();
    fs::write(env.path("bin/tool"), b"mine").unwrap();
    let output = env.ok(&["remove", "tool"]);
    assert!(output.stderr.contains("alone"), "{output:#?}");
    assert_eq!(fs::read(env.path("bin/tool")).unwrap(), b"mine");
}

#[test]
fn same_name_from_elsewhere() {
    let env = Env::new();
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]);

    let path = env.path("tool-2.0.tar.gz");
    fs::write(&path, tar_gz(&[Item::Program("tool2", program("2"))])).unwrap();
    let path = path.to_str().unwrap();

    env.fails(
        &["install", path],
        "already is a tool from github.com/owner/tool",
    );
    env.ok(&["install", path, "--as", "tool2"]);
    assert_eq!(
        env.bin(),
        pairs(&[("tool", "tool/1.0/tool"), ("tool2", "tool2/2.0/tool2")])
    );
}

#[test]
fn cache_is_bounded() {
    let env = Env::new();
    env.configure("keep_archives = 2\n");

    for name in ["a1", "b2", "c3", "d4"] {
        env.release(name, "1.0");
        env.ok(&["install", &format!("owner/{name}")]);

        if name != "a1" {
            env.ok(&["remove", name]);
        }
    }

    // What is installed and the last two installations, as of the last one.
    let name = |name: &str| format!("{name}-1.0-{}.tar.gz", target());
    assert_eq!(env.cached(), [name("a1"), name("c3"), name("d4")]);

    // Using what is in the cache does not download it again.
    let before = env.server.downloads();
    env.ok(&["install", "owner/d4"]);
    assert_eq!(env.server.downloads(), before);

    env.ok(&["cache", "clear"]);
    assert!(env.cached().is_empty());
    assert_eq!(env.ok(&["cache", "list"]).stdout, "");

    env.ok(&["install", "owner/d4", "--force"]);
    assert_eq!(env.server.downloads(), before + 1);
}

#[test]
fn revalidates_urls() {
    let env = Env::new();
    let archive = |v: &str| tar_gz(&[Item::Program("tool", program(v))]);

    env.server.file("tool-1.0.tar.gz", archive("1"));
    let url = env.server.url("files/tool-1.0.tar.gz");

    env.ok(&["install", &url]);
    assert_eq!(env.server.downloads(), 1);

    env.ok(&["install", &url]);
    assert_eq!(env.server.downloads(), 1);

    // Something else by the same name.
    env.server.file("tool-1.0.tar.gz", archive("2"));
    env.fails(&["install", &url], "installed from a different archive");
    env.ok(&["install", &url, "--force"]);
    assert_eq!(env.server.downloads(), 2);
    assert_eq!(env.cached().len(), 1);

    let installed = fs::read(env.package("tool/1.0/tool")).unwrap();
    assert_eq!(installed, program("2"));
}

#[test]
fn rejects_wrong_digests() {
    let env = Env::new();

    let mut asset = Asset::new(
        &format!("tool-1.0-{}.tar.gz", target()),
        tar_gz(&[Item::Program("tool", program("1"))]),
    );
    asset.digest = Some(format!("sha256:{}", "0".repeat(64)));
    env.server.release("owner/tool", "v1.0", vec![asset]);

    env.fails(&["install", "owner/tool"], "its checksum differs");
    assert!(env.cached().is_empty());
    assert!(env.bin().is_empty());
}

#[test]
fn rejects_unsafe_archives() {
    let env = Env::new();
    let outside = env.path("outside");

    for (name, items) in [
        ("parent", vec![Item::Raw("../../../../../outside", b"x")]),
        ("absolute", vec![Item::Raw(outside.to_str().unwrap(), b"x")]),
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

        let path = env.path(&format!("{name}-1.0.tar.gz"));
        fs::write(&path, tar_gz(&all)).unwrap();
        env.fails(
            &["install", path.to_str().unwrap()],
            "entries which can't be unpacked",
        );
    }

    assert!(!outside.exists());
    assert!(env.bin().is_empty());
}

#[test]
fn explains_what_it_does_not_know() {
    let env = Env::new();
    let path = env.path("sources.zip");
    let items = [
        Item::File("dir/Cargo.toml", b"[package]"),
        Item::File("dir/src/main.rs", b"fn main() {}"),
    ];
    fs::write(&path, zip(&items)).unwrap();
    let path = path.to_str().unwrap();

    let output = env.fails(&["install", path], "does not know how to install");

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
    assert!(env.ok(&["inspect", path]).stdout.contains("source code"));
}

#[test]
fn prefix_with_scripts() {
    let env = Env::new();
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

    fs::write(&path, zip(&items)).unwrap();
    env.ok(&["install", path.to_str().unwrap()]);

    for name in ["tool", "alias"] {
        let output = Command::new(env.path("bin").join(name))
            .arg("a b")
            .output()
            .unwrap();
        assert_eq!(output.stdout, b"a b hello\n", "{name}: {output:?}");
    }

    let link = env.package("tool/1.0/bin/alias");
    assert_eq!(fs::read_link(link).unwrap(), Path::new("tool"));

    let path = env.path("share/applications/tool.desktop");
    let desktop = fs::read_to_string(&path).unwrap();
    let exec = format!("Exec={} %U\n", env.path("bin/tool").display());
    assert!(desktop.contains(&exec), "{desktop}");

    env.ok(&["verify"]);
    fs::write(&path, desktop + "X=y\n").unwrap();
    assert!(!env.run(&["verify"]).ok);

    env.ok(&["remove", "tool"]);
    assert!(!path.exists());
    assert!(env.bin().is_empty());
}

#[test]
fn updates_stay_with_the_same_project() {
    let env = Env::new();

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
    env.ok(&["install", "owner/mono@one-1.0"]);

    release("two-5.0", false);
    release("one-2.0-rc.1", true);
    assert_eq!(env.ok(&["outdated"]).stdout, "");
    assert_eq!(
        env.ok(&["outdated", "--pre"]).stdout,
        "one  1.0  ->  2.0-rc.1\n"
    );

    // There is nothing in it for this platform yet.
    env.server.release("owner/mono", "one-3.0", vec![]);
    release("one-2.0", false);
    env.ok(&["update", "one"]);
    assert_eq!(env.bin(), pairs(&[("one", "one/2.0/one")]));
}

#[test]
fn interrupted_installations_are_cleaned_up() {
    let env = Env::new();
    env.release("tool", "1.0");

    // As left behind by being killed before and after moving it into place.
    for dir in [".staging/0/a", "tool/1.0/b"] {
        fs::create_dir_all(env.package(dir)).unwrap();
        fs::write(env.package(dir).join("file"), b"x").unwrap();
    }

    env.ok(&["install", "owner/tool"]);
    assert_eq!(env.ok(&["verify"]).stdout, "tool 1.0: ok\n");
    assert!(!env.package("tool/1.0/b").exists());
    assert!(!env.package(".staging/0").exists());
}
