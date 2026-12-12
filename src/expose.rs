//! Exposing what is in packages to the rest of the system.

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};

use crate::db::{Checksum, Placed};
use crate::dirs::Dirs;
use crate::strategy::{Area, Link, LinkKind};
use crate::unpack::checksum;

/// Starts the line in generated files which tells which package they are for.
const MARKER: &str = "# stuva-package: ";

/// Something which is ready to be put in place.
pub struct Ready {
    pub link: Link,
    pub path: PathBuf,
    content: Content,
}

enum Content {
    Symlink(PathBuf),
    File { text: String, mode: u32 },
}

impl Ready {
    /// The checksum of the file, if one is generated.
    pub fn checksum(&self) -> Option<Checksum> {
        match &self.content {
            Content::Symlink(..) => None,
            Content::File { text, .. } => Some(checksum(text.as_bytes())),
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

    for link in links {
        let source = link.source.to_path(package);

        let content = match link.kind {
            LinkKind::Symlink => Content::Symlink(source),
            LinkKind::Wrapper => Content::File {
                text: wrapper(name, &source)?,
                mode: 0o755,
            },
            LinkKind::Desktop => {
                let path = link.source.to_path(dir);

                let text = fs::read_to_string(&path)
                    .with_context(|| format!("reading {}", path.display()))?;

                let Some(text) = desktop(name, &text, &program) else {
                    tracing::warn!(
                        "leaving out {}, since it does not run any of the programs in {name}",
                        link.source
                    );
                    continue;
                };

                Content::File { text, mode: 0o644 }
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
pub fn occupant(dirs: &Dirs, name: &str, path: &Path) -> Result<Occupant> {
    let context = || format!("reading {}", path.display());

    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Occupant::Nothing),
        Err(e) => return Err(e).with_context(context),
    };

    if metadata.is_dir() {
        return Ok(Occupant::Directory);
    }

    let ours = if metadata.is_symlink() {
        fs::read_link(path)
            .with_context(context)?
            .starts_with(dirs.packages.join(name))
    } else if metadata.is_file() {
        let mut head = Vec::new();

        fs::File::open(path)
            .and_then(|file| file.take(4096).read_to_end(&mut head))
            .with_context(context)?;

        String::from_utf8_lossy(&head)
            .lines()
            .any(|line| line.strip_prefix(MARKER) == Some(name))
    } else {
        false
    };

    Ok(if ours {
        Occupant::Ours
    } else {
        Occupant::Other
    })
}

/// Put something in place, replacing whatever is there in one go.
pub fn place(ready: &Ready) -> Result<()> {
    let path = &ready.path;
    let context = || format!("creating {}", path.display());

    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent", path.display()))?;

    fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;

    let temporary = parent.join(format!(".stuva-{}", std::process::id()));

    match fs::remove_file(&temporary) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e).with_context(context),
        _ => {}
    }

    let result = match &ready.content {
        Content::Symlink(target) => std::os::unix::fs::symlink(target, &temporary),
        Content::File { text, mode } => fs::File::options()
            .write(true)
            .create_new(true)
            .mode(*mode)
            .open(&temporary)
            .and_then(|mut file| file.write_all(text.as_bytes())),
    }
    .and_then(|()| fs::rename(&temporary, path));

    if result.is_err() {
        _ = fs::remove_file(&temporary);
    }

    result.with_context(context)
}

/// Remove something that was exposed, unless it has been replaced since.
pub fn remove(dirs: &Dirs, name: &str, path: &Path) -> Result<()> {
    match occupant(dirs, name, path)? {
        Occupant::Nothing => Ok(()),
        Occupant::Ours => {
            fs::remove_file(path).with_context(|| format!("removing {}", path.display()))
        }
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
pub fn intact(package: &Path, placed: &Placed) -> bool {
    let Some(path) = placed.path.as_deref().map(Path::new) else {
        return true;
    };

    match placed.checksum {
        Some(expected) => {
            fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
                && fs::read(path).is_ok_and(|data| checksum(&data) == expected)
        }
        None => {
            fs::read_link(path).is_ok_and(|target| target == placed.link.source.to_path(package))
        }
    }
}

/// A script which runs the program at `path` by its real path.
fn wrapper(name: &str, path: &Path) -> Result<String> {
    let path = path
        .to_str()
        .ok_or_else(|| anyhow!("{} is not valid unicode", path.display()))?;

    Ok(format!(
        "#!/bin/sh\n{MARKER}{name}\n# Generated by stuva, changes are going to be lost.\nexec {} \"$@\"\n",
        quote_shell(path)
    ))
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
            c => out.push(c),
        }
    }

    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{desktop, quote_exec, wrapper};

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
    fn exec_quoting() {
        assert_eq!(quote_exec("/a/b-1.0"), "/a/b-1.0");
        assert_eq!(quote_exec("/a b/100%"), "\"/a b/100%%\"");
        assert_eq!(quote_exec("/a$b"), r#""/a\\$b""#);
    }
}
