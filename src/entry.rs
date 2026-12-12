//! What programs in packages are run by, and what the user has decided about
//! it.
//!
//! Entrypoints that a recipe or a strategy comes up with are automatic, and
//! those that the user has named are explicit. Both belong to a project rather
//! than to a version of it.

use std::collections::BTreeSet;
use std::io::{ErrorKind, Read};
use std::path::Path;

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use relative_path::{RelativePath, RelativePathBuf};

use crate::db::Policy;
use crate::format::{Format, HEAD, is_graphical};
use crate::fs::{self, Filesystem, optional};
use crate::platform::{Host, Os, Platform};
use crate::strategy::{Area, Link, LinkKind, Plan};
use crate::tree::Tree;

/// How something in a package is run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Kind {
    /// Through a symbolic link, which is for programs.
    Link,
    /// By its real path, which is for scripts.
    Script,
    /// Through Wine, which is for programs for Windows.
    Wine,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Link => "link",
            Self::Script => "script",
            Self::Wine => "wine",
        }
    }

    /// The inverse of [`Self::as_str`].
    pub fn from_text(text: &str) -> Option<Self> {
        [Self::Link, Self::Script, Self::Wine]
            .into_iter()
            .find(|kind| kind.as_str() == text)
    }

    /// What it is exposed as, where scripts might have to be told which Wine
    /// prefix to use.
    pub fn link(self, wine_prefix: bool) -> LinkKind {
        match self {
            Self::Link => LinkKind::Symlink,
            Self::Script if wine_prefix => LinkKind::WineWrapper,
            Self::Script => LinkKind::Wrapper,
            Self::Wine => LinkKind::Wine,
        }
    }

    /// The inverse of [`Self::link`], for what is a program.
    pub fn of(kind: LinkKind) -> Option<Self> {
        match kind {
            LinkKind::Symlink => Some(Self::Link),
            LinkKind::Wrapper | LinkKind::WineWrapper => Some(Self::Script),
            LinkKind::Wine => Some(Self::Wine),
            LinkKind::Desktop | LinkKind::Launcher | LinkKind::Icon => None,
        }
    }
}

/// Something that the user has named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entrypoint {
    pub name: String,
    /// What it runs, relative to the root of the package.
    pub path: RelativePathBuf,
    /// How to run it, unless that is worked out from what it is.
    pub kind: Option<Kind>,
    /// Whether to add it to the menu of applications, unless that is up to
    /// what has been decided about the project.
    pub desktop: Option<bool>,
}

/// What the user has decided about the entrypoints of a project.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Entrypoints {
    pub explicit: Vec<Entrypoint>,
    /// The names of automatic ones which are not to be exposed.
    pub removed: BTreeSet<String>,
}

/// An explicit entrypoint which can't be exposed, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missing {
    pub name: String,
    pub reason: String,
}

/// A version of a project, as far as it matters for what it exposes.
pub struct Target<'a> {
    /// The platform that stuva runs on.
    pub host: &'a Host,
    pub policy: &'a Policy,
    /// What a recipe or a strategy came up with.
    pub planned: &'a [Link],
    /// Whether its scripts are to use the Wine prefix of the project.
    pub wine_prefix: bool,
}

/// What a version of a project exposes.
#[derive(Debug, Default)]
pub struct Exposure {
    pub links: Vec<Link>,
    pub missing: Vec<Missing>,
}

/// A file in a package, as far as it matters for running it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub format: Format,
    pub executable: bool,
    /// Whether it is a program for Windows which has a window.
    pub graphical: bool,
}

/// Looks up files by their path in a package, following links.
pub type Look<'a> = &'a dyn Fn(&RelativePath) -> Result<Option<File>>;

impl File {
    /// Look for a file in an archive.
    pub fn in_tree(tree: &Tree, path: &RelativePath) -> Option<Self> {
        let (format, node) = tree.file(path)?;

        Some(Self {
            format: format.clone(),
            executable: node.executable,
            graphical: node.graphical,
        })
    }

    /// Look for a file in the directory of a package.
    pub fn on_disk(fs: &dyn Filesystem, dir: &Path, path: &RelativePath) -> Result<Option<Self>> {
        let full = path.to_path(dir);
        let context = || format!("reading {}", full.display());

        let real = match fs.canonicalize(&full) {
            // What leads up to it is a file.
            Err(e) if e.kind() == ErrorKind::NotADirectory => None,
            result => optional(result).with_context(context)?,
        };

        let Some(real) = real else {
            return Ok(None);
        };

        if !real.starts_with(fs.canonicalize(dir).with_context(context)?) {
            bail!("{path} leads to something outside of the package");
        }

        let metadata = fs.metadata(&real).with_context(context)?;

        if metadata.kind != fs::Kind::File {
            return Ok(None);
        }

        let mut head = Vec::new();

        fs.open(&real)
            .and_then(|file| file.take(HEAD as u64).read_to_end(&mut head))
            .with_context(context)?;

        let name = real.file_name().unwrap_or_default().to_string_lossy();

        Ok(Some(Self {
            format: Format::detect(&name, &head),
            executable: metadata.executable,
            graphical: is_graphical(&head),
        }))
    }

    /// Work out how to run it from what it is, or else why it can't be run.
    /// The project is installed for `platform`, if that has been decided.
    pub fn kind(&self, host: &Host, platform: Option<Platform>) -> Result<Kind, String> {
        let hosts = [
            *host,
            host.with(platform.unwrap_or_default()),
            host.with(Platform::WINDOWS),
        ];

        if let Some(host) = hosts.iter().find(|host| self.format.runs_on(host)) {
            return Ok(match host.os {
                Os::Windows => Kind::Wine,
                _ => Kind::Link,
            });
        }

        Err(match &self.format {
            Format::Script if self.executable => return Ok(Kind::Script),
            Format::Script => String::from("is not marked as something that can be run"),
            Format::Program(os, arch) => format!("is for {arch}-{os}, not {host}"),
            Format::Library => String::from("is native code, but not a program"),
            _ => String::from("is not a program"),
        })
    }
}

impl Entrypoint {
    /// What is exposed for it, or else why nothing can be.
    fn links(&self, file: Option<File>, target: &Target<'_>) -> Result<Vec<Link>, String> {
        let path = &self.path;
        let file = file.ok_or_else(|| format!("there is no file at {path}"))?;

        let kind = match self.kind {
            Some(kind) => kind,
            None => file
                .kind(target.host, target.policy.platform)
                .map_err(|reason| format!("{path} {reason}"))?,
        };

        let program = Link {
            area: Area::Bin,
            dest: RelativePathBuf::from(self.name.as_str()),
            source: path.clone(),
            kind: kind.link(target.wine_prefix),
        };

        let mut plan = Plan::default();
        plan.links.push(program.clone());

        if kind == Kind::Wine
            && file.graphical
            && self.desktop.or(target.policy.desktop) == Some(true)
        {
            plan.launch(&program);
        }

        Ok(plan.links)
    }
}

impl Entrypoints {
    /// Whether something that was planned is not exposed because of what the
    /// user has decided about the program that it is, or is for.
    pub fn overrides(&self, link: &Link) -> bool {
        link.program().is_some_and(|name| {
            self.removed.contains(name) || self.explicit.iter().any(|entry| entry.name == name)
        })
    }

    /// Decide what a version exposes. What the user has named goes first,
    /// then what they have removed or that it is only stowed, and then what
    /// was planned by a recipe or else a strategy.
    pub fn expose(&self, target: &Target<'_>, look: Look<'_>) -> Result<Exposure> {
        let mut out = Exposure::default();
        let mut decided = Self {
            explicit: Vec::new(),
            removed: self.removed.clone(),
        };

        for entry in &self.explicit {
            match entry.links(look(&entry.path)?, target) {
                Ok(links) => {
                    out.links.extend(links);
                    decided.explicit.push(entry.clone());
                }
                Err(reason) => out.missing.push(Missing {
                    name: entry.name.clone(),
                    reason,
                }),
            }
        }

        if target.policy.stow {
            return Ok(out);
        }

        for link in target.planned {
            let taken = out
                .links
                .iter()
                .any(|l| l.area == link.area && l.dest == link.dest);

            if !taken && !decided.overrides(link) {
                out.links.push(link.clone());
            }
        }

        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use relative_path::RelativePath;

    use super::{File, Kind};
    use crate::format::Format;
    use crate::fs::{Filesystem, MemoryFs};
    use crate::platform::{Arch, Host, Libc, Os, Platform};

    const HOST: Host = Host {
        os: Os::Linux,
        arch: Arch::X86_64,
        libc: Libc::Gnu,
    };

    #[test]
    fn kinds() {
        let kind = |format, executable, platform| {
            let file = File {
                format,
                executable,
                graphical: false,
            };

            file.kind(&HOST, platform)
        };

        let program = Format::Program;
        let windows = Some(Platform::WINDOWS);

        for platform in [None, windows] {
            let kind = |format| kind(format, true, platform);
            assert_eq!(kind(program(Os::Linux, Arch::X86_64)), Ok(Kind::Link));
            assert_eq!(kind(program(Os::Windows, Arch::X86)), Ok(Kind::Wine));
            assert_eq!(kind(Format::Script), Ok(Kind::Script));
            assert!(kind(Format::Library).is_err());
            assert!(kind(Format::Other).is_err());

            let reason = kind(program(Os::Macos, Arch::Aarch64)).unwrap_err();
            assert!(reason.contains("is for aarch64-macos, not x86_64-linux"));
        }

        assert!(kind(Format::Script, false, None).is_err());

        // Something else can run it, since it was asked for.
        let arm = Platform {
            arch: Some(Arch::Aarch64),
            ..Platform::default()
        };
        let format = program(Os::Linux, Arch::Aarch64);
        assert!(kind(format.clone(), true, None).is_err());
        assert_eq!(kind(format, true, Some(arm)), Ok(Kind::Link));
    }

    #[test]
    fn stays_inside() {
        let fs = MemoryFs::new();
        fs.put("/p/a/run", b"#!/bin/sh\n").unwrap();
        fs.put("/outside", b"#!/bin/sh\n").unwrap();

        for (target, path) in [("a", "/p/b"), ("a/run", "/p/c"), ("/outside", "/p/d")] {
            fs.symlink(Path::new(target), Path::new(path)).unwrap();
        }

        let look = |path| File::on_disk(&fs, Path::new("/p"), RelativePath::new(path));

        for path in ["a/run", "b/run", "c"] {
            assert_eq!(look(path).unwrap().unwrap().format, Format::Script);
        }

        for path in ["", "a", "b", "e", "a/run/e"] {
            assert_eq!(look(path).unwrap(), None, "{path}");
        }

        for path in ["d", "../outside"] {
            let error = look(path).unwrap_err().to_string();
            assert!(error.contains("outside of the package"), "{error}");
        }
    }
}
