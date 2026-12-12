//! Exposing what is in packages to the rest of the system.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};

use crate::db::{Checksum, Placed};
use crate::dirs::{Dirs, Prefix};
use crate::exe;
use crate::format::{HEAD, is_graphical};
use crate::fs::{Filesystem, Kind, optional};
use crate::strategy::{Area, Link, LinkKind};
use crate::unpack::checksum;

/// Starts the line in generated files which tells which package they are for.
const MARKER: &str = "# stuva-package: ";

/// Runs `$program` through Wine or Proton, depending on if it is `$graphical`,
/// with `$wine_prefix` or `$proton_prefix`.
const WINE: &str = include_str!("expose/wine.sh");

/// Sets `WINEPREFIX` to `$wine_prefix`.
const WINE_WRAPPER: &str = r#"# Any WINEPREFIX which already is set is for something else, so only
# STUVA_PREFIX changes which prefix is used.
export WINEPREFIX="${STUVA_PREFIX:-$wine_prefix}"
mkdir -p "$WINEPREFIX" || exit
"#;

/// Something which is ready to be put in place.
pub struct Ready {
    pub link: Link,
    pub path: PathBuf,
    content: Content,
}

enum Content {
    Symlink(PathBuf),
    File { data: Vec<u8>, executable: bool },
}

impl Ready {
    /// The checksum of the file, if one is generated.
    pub fn checksum(&self) -> Option<Checksum> {
        match &self.content {
            Content::Symlink(..) => None,
            Content::File { data, .. } => Some(checksum(data)),
        }
    }
}

/// What is in the place where something is to be exposed.
#[derive(Debug, PartialEq, Eq)]
pub enum Occupant {
    Nothing,
    /// Something which stuva has put there for the same project.
    Ours,
    Directory,
    Other,
}

/// Determine where links go and what they contain. `dir` is where the package
/// is at the moment, and `package` where it is going to be.
pub fn prepare(
    fs: &dyn Filesystem,
    dirs: &Dirs,
    name: &str,
    dir: &Path,
    package: &Path,
    links: &[Link],
) -> Result<Vec<Ready>> {
    let programs = links
        .iter()
        .filter(|link| link.area == Area::Bin)
        .map(|link| (link.dest.as_str(), link.dest.to_path(&dirs.bin)))
        .collect::<Vec<_>>();

    let program = |name: &str| {
        programs
            .iter()
            .find(|(program, _)| *program == name)
            .map(|(_, path)| path.as_path())
    };

    let mut out = Vec::new();
    let mut bundled = HashMap::new();

    for link in links {
        let source = link.source.to_path(package);

        let content = match link.kind {
            LinkKind::Symlink => Content::Symlink(source),
            LinkKind::Wrapper => Content::File {
                data: wrapper(name, &source)?.into_bytes(),
                executable: true,
            },
            LinkKind::WineWrapper => Content::File {
                data: wine_wrapper(name, &source, &dirs.prefix(name))?.into_bytes(),
                executable: true,
            },
            LinkKind::Wine => {
                let path = link.source.to_path(dir);
                let mut head = Vec::new();

                fs.open(&path)
                    .and_then(|file| file.take(HEAD as u64).read_to_end(&mut head))
                    .with_context(|| format!("reading {}", path.display()))?;

                Content::File {
                    data: wine(name, &source, is_graphical(&head), &dirs.prefix(name))?
                        .into_bytes(),
                    executable: true,
                }
            }
            LinkKind::Desktop => {
                let path = link.source.to_path(dir);

                let text = fs
                    .read_to_string(&path)
                    .with_context(|| format!("reading {}", path.display()))?;

                let Some(text) = desktop(name, &text, &program) else {
                    tracing::warn!(
                        "leaving out {}, since it does not run any of the programs in {name}",
                        link.source
                    );
                    continue;
                };

                Content::File {
                    data: text.into_bytes(),
                    executable: false,
                }
            }
            LinkKind::Launcher | LinkKind::Icon => {
                let found = match bundled.entry(&link.source) {
                    Entry::Occupied(entry) => entry.into_mut(),
                    Entry::Vacant(entry) => {
                        let path = link.source.to_path(dir);
                        let data = fs
                            .read(&path)
                            .with_context(|| format!("reading {}", path.display()))?;
                        entry.insert(exe::read(&data, &format!("\n{MARKER}{name}\n")))
                    }
                };

                let data = if link.kind == LinkKind::Icon {
                    let Some(icon) = &found.icon else {
                        tracing::debug!("{} has no icon", link.source);
                        continue;
                    };

                    icon.clone()
                } else {
                    let sibling = |area, kind: &[LinkKind]| {
                        links
                            .iter()
                            .find(|l| {
                                l.area == area && kind.contains(&l.kind) && l.source == link.source
                            })
                            .map(|l| (l.dest.as_str(), l.dest.to_path(dirs.area(area))))
                    };

                    let Some((command, program)) = sibling(Area::Bin, &[LinkKind::Wine]) else {
                        continue;
                    };

                    let icon = match &found.icon {
                        Some(..) => sibling(Area::Data, &[LinkKind::Icon]),
                        None => None,
                    };

                    launcher(
                        name,
                        found.title.as_deref().unwrap_or(command),
                        &program,
                        icon.as_ref().map(|(_, path)| path.as_path()),
                        &source,
                    )?
                    .into_bytes()
                };

                Content::File {
                    data,
                    executable: false,
                }
            }
        };

        out.push(Ready {
            path: link.dest.to_path(dirs.area(link.area)),
            link: link.clone(),
            content,
        });
    }

    Ok(out)
}

/// Determine what is at `path`, and if it was put there for the project `name`.
pub fn occupant(fs: &dyn Filesystem, dirs: &Dirs, name: &str, path: &Path) -> Result<Occupant> {
    let context = || format!("reading {}", path.display());

    let Some(metadata) = optional(fs.metadata(path)).with_context(context)? else {
        return Ok(Occupant::Nothing);
    };

    let ours = match metadata.kind {
        Kind::Dir => return Ok(Occupant::Directory),
        Kind::Symlink => fs
            .read_link(path)
            .with_context(context)?
            .starts_with(dirs.packages.join(name)),
        Kind::File => {
            let mut head = Vec::new();

            fs.open(path)
                .and_then(|file| file.take(4096).read_to_end(&mut head))
                .with_context(context)?;

            String::from_utf8_lossy(&head)
                .lines()
                .any(|line| line.strip_prefix(MARKER) == Some(name))
        }
        Kind::Other => false,
    };

    Ok(if ours {
        Occupant::Ours
    } else {
        Occupant::Other
    })
}

/// Put something in place, replacing whatever is there in one go.
pub fn place(fs: &dyn Filesystem, ready: &Ready) -> Result<()> {
    let path = &ready.path;
    let context = || format!("creating {}", path.display());

    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent", path.display()))?;

    fs.create_dir_all(parent)
        .with_context(|| format!("creating {}", parent.display()))?;

    let temporary = parent.join(format!(".stuva-{}", std::process::id()));

    optional(fs.remove_file(&temporary)).with_context(context)?;

    let result = match &ready.content {
        Content::Symlink(target) => fs.symlink(target, &temporary),
        Content::File { data, executable } => fs.write_new(&temporary, data, *executable),
    }
    .and_then(|()| fs.rename(&temporary, path));

    if result.is_err() {
        _ = fs.remove_file(&temporary);
    }

    result.with_context(context)
}

/// Remove something that was exposed, unless it has been replaced since.
pub fn remove(fs: &dyn Filesystem, dirs: &Dirs, name: &str, path: &Path) -> Result<()> {
    match occupant(fs, dirs, name, path)? {
        Occupant::Nothing => Ok(()),
        Occupant::Ours => fs
            .remove_file(path)
            .with_context(|| format!("removing {}", path.display())),
        Occupant::Directory | Occupant::Other => {
            tracing::warn!(
                "leaving {} alone, since it is no longer what stuva put there",
                path.display()
            );
            Ok(())
        }
    }
}

/// Test if something is still exposed the way it was.
pub fn intact(fs: &dyn Filesystem, package: &Path, placed: &Placed) -> bool {
    let Some(path) = placed.path.as_deref().map(Path::new) else {
        return true;
    };

    match placed.checksum {
        Some(expected) => {
            fs.metadata(path).is_ok_and(|m| m.kind == Kind::File)
                && fs.read(path).is_ok_and(|data| checksum(&data) == expected)
        }
        None => fs
            .read_link(path)
            .is_ok_and(|target| target == placed.link.source.to_path(package)),
    }
}

/// A script which runs the program at `path` by its real path.
fn wrapper(name: &str, path: &Path) -> Result<String> {
    let path = quote_path(path)?;
    Ok(format!("{}exec {path} \"$@\"\n", script(name)))
}

/// A script which runs the one at `path` by its real path, with the prefix that
/// it is to use for what it runs through Wine.
fn wine_wrapper(name: &str, path: &Path, prefix: &Prefix) -> Result<String> {
    let path = quote_path(path)?;
    let prefix = quote_path(&prefix.scripts)?;

    Ok(format!(
        "{}wine_prefix={prefix}\n\n{WINE_WRAPPER}exec {path} \"$@\"\n",
        script(name)
    ))
}

/// A script which runs the program for Windows at `path` through Wine.
fn wine(name: &str, path: &Path, graphical: bool, prefix: &Prefix) -> Result<String> {
    let path = quote_path(path)?;
    let wine = quote_path(&prefix.wine)?;
    let proton = quote_path(&prefix.proton)?;
    let graphical = if graphical { "yes" } else { "no" };

    Ok(format!(
        "{}program={path}\ngraphical={graphical}\nwine_prefix={wine}\nproton_prefix={proton}\n\n{WINE}",
        script(name)
    ))
}

/// The start of a generated script.
fn script(name: &str) -> String {
    format!("#!/bin/sh\n{MARKER}{name}\n# Generated by stuva, changes are going to be lost.\n")
}

fn quote_path(path: &Path) -> Result<String> {
    path.to_str()
        .map(quote_shell)
        .ok_or_else(|| anyhow!("{} is not valid unicode", path.display()))
}

fn quote_shell(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Rewrite a desktop entry to run the exposed programs by their full path,
/// since `~/.local/bin` is not always in the `PATH` of desktops. `None` if what
/// it runs is not one of them.
fn desktop<'a>(
    name: &str,
    text: &str,
    program: &dyn Fn(&str) -> Option<&'a Path>,
) -> Option<String> {
    let mut out = format!("{MARKER}{name}\n");
    let mut group = None;
    let mut runs = false;

    for line in text.lines() {
        if let Some(header) = line.trim().strip_prefix('[') {
            group = Some(header.trim_end_matches(']').to_owned());
        }

        match line.split_once('=').map(|(k, v)| (k.trim(), v.trim())) {
            Some((key @ ("Exec" | "TryExec"), value)) => {
                let (command, rest) = split_command(value);
                let path = command.rsplit('/').next().and_then(program)?.to_str()?;

                // Only `Exec` supports quoting.
                let path = if key == "Exec" {
                    quote_exec(path)
                } else {
                    path.to_owned()
                };

                runs |= key == "Exec" && group.as_deref() == Some("Desktop Entry");
                out.push_str(&format!("{key}={path}{rest}\n"));
            }
            // Needs a service to be installed along with it.
            Some(("DBusActivatable", _)) => {}
            _ => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }

    runs.then_some(out)
}

/// A desktop entry for the program for Windows at `source`, which is run by
/// `program`.
fn launcher(
    name: &str,
    title: &str,
    program: &Path,
    icon: Option<&Path>,
    source: &Path,
) -> Result<String> {
    let text = |path: &Path| {
        path.to_str()
            .map(escape)
            .ok_or_else(|| anyhow!("{} is not valid unicode", path.display()))
    };

    let exec = program
        .to_str()
        .map(quote_exec)
        .ok_or_else(|| anyhow!("{} is not valid unicode", program.display()))?;

    let mut out = format!(
        "{MARKER}{name}\n[Desktop Entry]\nType=Application\nName={}\nExec={exec}\n",
        escape(title)
    );

    if let Some(icon) = icon {
        out.push_str(&format!("Icon={}\n", text(icon)?));
    }

    // Programs for Windows are used to being started where they are.
    if let Some(dir) = source.parent() {
        out.push_str(&format!("Path={}\n", text(dir)?));
    }

    // What Wine calls their windows.
    if let Some(file) = source.file_name() {
        let class = file.to_string_lossy().to_lowercase();
        out.push_str(&format!("StartupWMClass={}\n", escape(&class)));
    }

    Ok(out)
}

/// Escape the value of a desktop entry, where a line break would otherwise
/// start another one.
fn escape(text: &str) -> String {
    text.replace('\\', r"\\")
        .replace('\n', r"\n")
        .replace('\r', r"\r")
}

/// Split the command off of the value of `Exec`.
fn split_command(value: &str) -> (&str, &str) {
    if let Some(rest) = value.strip_prefix('"')
        && let Some((command, rest)) = rest.split_once('"')
    {
        return (command, rest);
    }

    let at = value.find(char::is_whitespace).unwrap_or(value.len());
    value.split_at_checked(at).unwrap_or((value, ""))
}

fn quote_exec(path: &str) -> String {
    // Starts a field code.
    let path = path.replace('%', "%%");

    let plain = path
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '/' | '.' | '-' | '_' | '+' | '%'));

    if plain {
        return path;
    }

    let mut out = String::from("\"");

    for c in path.chars() {
        match c {
            // Values are unescaped once more before being interpreted.
            '\\' => out.push_str(r"\\\\"),
            '"' | '`' | '$' => {
                out.push_str(r"\\");
                out.push(c);
            }
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            c => out.push(c),
        }
    }

    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{Duration, SystemTime};

    use tempfile::TempDir;

    use super::{desktop, launcher, quote_exec, wrapper};
    use crate::dirs::Prefix;

    /// Write a script which tells how it was run.
    fn fake(path: &Path, text: &str) {
        fake_script(path, &format!("echo \"{text}\" \"$@\"\n"));
    }

    /// Write something which sets up prefixes like Proton does, and keeps track
    /// of every time.
    fn fake_proton(path: &Path, name: &str) {
        let text = format!(
            r#"if [ "$1" != runinprefix ]; then
    echo "$1" >> "$STEAM_COMPAT_DATA_PATH/setups"
    echo "${{0%/proton}}/files/lib/" > "$STEAM_COMPAT_DATA_PATH/config_info"
    echo 1 > "$STEAM_COMPAT_DATA_PATH/version"
fi

echo "{name}: $STEAM_COMPAT_DATA_PATH" "$@"
"#
        );
        fake_script(path, &text);

        // Long before any prefix is set up.
        set_modified(path, SystemTime::UNIX_EPOCH);
    }

    fn fake_script(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("#!/bin/sh\n{text}")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn set_modified(path: &Path, at: SystemTime) {
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(at).unwrap();
    }

    /// Somewhere to run the script for Wine, where none of what is actually
    /// installed is found.
    struct Scripts {
        dir: TempDir,
    }

    impl Scripts {
        fn new() -> Self {
            let this = Self {
                dir: tempfile::tempdir().unwrap(),
            };

            fs::create_dir_all(this.path("home")).unwrap();
            fs::create_dir_all(this.path("bin")).unwrap();

            for tool in ["sed", "sort", "tail", "cut", "mkdir", "grep"] {
                let path = ["/usr/bin", "/bin"]
                    .map(|dir| Path::new(dir).join(tool))
                    .into_iter()
                    .find(|path| path.exists())
                    .unwrap();
                symlink(path, this.path("bin").join(tool)).unwrap();
            }

            this
        }

        fn path(&self, path: &str) -> PathBuf {
            self.dir.path().join(path)
        }

        fn prefix(&self) -> Prefix {
            let dir = self.path("it's a prefix");

            Prefix {
                wine: dir.join("wine"),
                proton: dir.join("proton"),
                scripts: dir.join("scripts"),
                dir,
            }
        }

        fn run(&self, graphical: bool, wine: Option<&str>) -> String {
            self.run_with(graphical, wine, None)
        }

        fn run_with(&self, graphical: bool, wine: Option<&str>, prefix: Option<&Path>) -> String {
            let system = self.path("system");
            let script = super::wine("a", Path::new("/o'a b/x.exe"), graphical, &self.prefix())
                .unwrap()
                .replace("/usr/share/steam", system.to_str().unwrap());
            let path = self.path("script");
            fs::write(&path, script).unwrap();

            let mut command = Command::new("/bin/sh");

            command
                .arg(&path)
                .args(["1 2", "3"])
                .env_clear()
                .env("HOME", self.path("home"))
                .env("PATH", self.path("bin"))
                // Those of something else.
                .env("WINEPREFIX", self.path("other"))
                .env("STEAM_COMPAT_DATA_PATH", self.path("other"));

            if let Some(prefix) = prefix {
                command.env("STUVA_PREFIX", prefix);
            }

            if let Some(wine) = wine {
                command.env("STUVA_WINE", wine);
            }

            let output = command.output().unwrap();
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert_eq!(output.status.success(), stderr.is_empty(), "{stderr}");
            String::from_utf8(output.stdout).unwrap() + &stderr
        }
    }

    #[test]
    fn finds_wine() {
        let scripts = Scripts::new();
        let run = |wine: Option<&str>| scripts.run(true, wine);

        assert!(run(None).contains("needs Wine"));

        // Something else which is called the same.
        fake(&scripts.path("bin/proton"), "profiler");
        assert!(run(None).contains("needs Wine"));

        let prefix = scripts.prefix();

        let finds = |path: &Path| {
            let name = path.file_name().unwrap().to_str().unwrap();
            fake_proton(&path.join("proton"), name);

            assert_eq!(
                run(None),
                format!(
                    "{name}: {} run /o'a b/x.exe 1 2 3\n",
                    prefix.proton.display()
                )
            );
        };

        // Does not need Steam to have been started.
        finds(&scripts.path("system/compatibilitytools.d/A-Proton"));

        let steam = scripts.path("home/.local/share/Steam");
        let library = scripts.path("a library");
        fs::create_dir_all(steam.join("steamapps")).unwrap();

        let list = format!(
            "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t\t\"label\"\t\t\"\"\n\t}}\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"/not/mounted\"\n\t}}\n}}\n",
            library.display()
        );
        fs::write(steam.join("steamapps/libraryfolders.vdf"), list).unwrap();

        // Every one of these goes before those which are already there.
        for path in [
            steam.join("compatibilitytools.d/GE-Proton10-4"),
            library.join("steamapps/common/Proton - Experimental"),
            steam.join("steamapps/common/Proton 9.0 (Beta)"),
            library.join("steamapps/common/Proton 10.0"),
        ] {
            finds(&path);
        }

        fake(&scripts.path("bin/wine"), "wine");
        assert_eq!(run(None), "wine /o'a b/x.exe 1 2 3\n");
        assert!(run(Some("proton")).starts_with("Proton 10.0: "));

        let other = scripts.path("other/proton");
        fake(&other, "other");
        assert_eq!(run(other.to_str()), "other run /o'a b/x.exe 1 2 3\n");

        let other = scripts.path("other/wine");
        fake(&other, "wine 2");
        assert_eq!(run(other.to_str()), "wine 2 /o'a b/x.exe 1 2 3\n");
    }

    #[test]
    fn uses_its_own_prefix() {
        let scripts = Scripts::new();
        let prefix = scripts.prefix();
        let chosen = scripts.path("chosen/by me");

        let wine = scripts.path("wine");
        fake(&wine, "$WINEPREFIX:");
        let proton = scripts.path("proton");
        fake_proton(&proton, "proton");

        for (program, own) in [(&wine, &prefix.wine), (&proton, &prefix.proton)] {
            for graphical in [true, false] {
                assert!(!own.exists() || !graphical);
                let output = scripts.run(graphical, program.to_str());
                assert!(output.contains(&format!("{}", own.display())), "{output}");
                assert!(own.is_dir());

                let output = scripts.run_with(graphical, program.to_str(), Some(&chosen));
                assert!(
                    output.contains(&format!("{}", chosen.display())),
                    "{output}"
                );
                assert!(chosen.is_dir());
            }
        }

        assert!(!scripts.path("other").exists());
    }

    #[test]
    fn tells_scripts_which_prefix_to_use() {
        let scripts = Scripts::new();
        let prefix = scripts.prefix();
        let chosen = scripts.path("chosen/by me");

        let target = scripts.path("it's/run.sh");
        fake(&target, "$0 $WINEPREFIX:");

        let text = super::wine_wrapper("a", &target, &prefix).unwrap();
        assert!(text.contains("\n# stuva-package: a\n"), "{text}");
        let path = scripts.path("script");
        fs::write(&path, text).unwrap();

        for (own, expected) in [(None, &prefix.scripts), (Some(&chosen), &chosen)] {
            let mut command = Command::new("/bin/sh");
            command
                .arg(&path)
                .args(["1 2", "3"])
                .env_clear()
                .env("PATH", scripts.path("bin"))
                .env("WINEPREFIX", scripts.path("other"));

            if let Some(own) = own {
                command.env("STUVA_PREFIX", own);
            }

            let output = command.output().unwrap();
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                format!("{} {}: 1 2 3\n", target.display(), expected.display())
            );
            assert!(expected.is_dir());
        }

        assert!(!scripts.path("other").exists());
    }

    #[test]
    fn sets_up_proton_for_terminals() {
        let scripts = Scripts::new();
        let prefix = scripts.prefix().proton;

        let [a, b] = ["a", "b"].map(|name| {
            let path = scripts.path(name).join("proton");
            fake_proton(&path, name);
            path
        });

        let run = |proton: &Path| {
            let name = proton.parent().unwrap().file_name().unwrap();

            // What is written while setting up is not from the program.
            assert_eq!(
                scripts.run(false, proton.to_str()),
                format!(
                    "{}: {} runinprefix /o'a b/x.exe 1 2 3\n",
                    name.display(),
                    prefix.display()
                )
            );

            let setups = fs::read_to_string(prefix.join("setups")).unwrap();
            assert!(setups.lines().all(|line| line == "getcompatpath"));
            setups.lines().count()
        };

        // Only when it has not been done by the same one.
        assert_eq!([run(&a), run(&a)], [1, 1]);
        assert_eq!([run(&b), run(&b)], [2, 2]);

        // Updated since.
        set_modified(&b, SystemTime::now() + Duration::from_secs(60));
        assert_eq!(run(&b), 3);
    }

    #[test]
    fn wrappers() {
        let text = wrapper("a", Path::new("/home/o'a b/x")).unwrap();
        assert!(text.contains("\n# stuva-package: a\n"), "{text}");
        assert!(
            text.ends_with("exec '/home/o'\\''a b/x' \"$@\"\n"),
            "{text}"
        );
    }

    #[test]
    fn desktop_entries() {
        let program = |name: &str| (name == "nvim").then_some(Path::new("/h/bin/nvim"));

        let text = "[Desktop Entry]\nName=Neovim\nTryExec=nvim\nExec=/usr/bin/nvim --x %F\nDBusActivatable=true\n\n[Desktop Action new]\nExec=\"nvim\" new\n";

        assert_eq!(
            desktop("nvim", text, &program).as_deref(),
            Some(
                "# stuva-package: nvim\n[Desktop Entry]\nName=Neovim\nTryExec=/h/bin/nvim\nExec=/h/bin/nvim --x %F\n\n[Desktop Action new]\nExec=/h/bin/nvim new\n"
            )
        );

        for text in [
            "[Desktop Entry]\nExec=other\n",
            "[Desktop Entry]\nName=a\n",
            "[Other]\nExec=nvim\n",
        ] {
            assert_eq!(desktop("nvim", text, &program), None, "{text}");
        }
    }

    #[test]
    fn launchers() {
        let text = launcher(
            "a",
            r"A \ B",
            Path::new("/h/my bin/a"),
            Some(Path::new("/h/a.png")),
            Path::new("/p/a/1.0/A.exe"),
        );

        assert_eq!(
            text.unwrap(),
            "# stuva-package: a\n[Desktop Entry]\nType=Application\nName=A \\\\ B\nExec=\"/h/my bin/a\"\nIcon=/h/a.png\nPath=/p/a/1.0\nStartupWMClass=a.exe\n"
        );

        // Names in archives can have line breaks in them.
        let text = launcher(
            "a",
            "A",
            Path::new("/h/a\nExec=b"),
            Some(Path::new("/h/a\nExec=b.png")),
            Path::new("/p/a\r\nExec=b/A\nExec=b.exe"),
        )
        .unwrap();

        assert_eq!(text.lines().filter(|l| l.starts_with("Exec=")).count(), 1);
        assert!(text.contains("\nExec=\"/h/a\\nExec=b\"\n"), "{text}");
        assert!(text.contains("\nPath=/p/a\\r\\nExec=b\n"), "{text}");
    }

    #[test]
    fn exec_quoting() {
        assert_eq!(quote_exec("/a/b-1.0"), "/a/b-1.0");
        assert_eq!(quote_exec("/a b/100%"), "\"/a b/100%%\"");
        assert_eq!(quote_exec("/a$b"), r#""/a\\$b""#);
    }
}
