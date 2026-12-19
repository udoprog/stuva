//! Commands which change what is shown, for the user to copy.

use std::fmt::{self, Write};
use std::iter;

use clap::ValueEnum;
use reqwest::Url;

use crate::app::capabilities::{Capable, choose};
use crate::archive::Archive;
use crate::classify::Kind;
use crate::classify::chosen::Classified;
use crate::db::Install;
use crate::entry::Choices;
use crate::expose::argument;
use crate::github;
use crate::identify::{self, Evidence, Identity};
use crate::platform::{Host, Platform};
use crate::source;
use crate::strategy::LinkKind;
use crate::ui::{Line, Role, Theme, Tone, sanitize};
use crate::wine::RUNNERS;

/// Tell the user what they can do next in a [`Scope`]. This is the only way
/// that should be done, so that all of them look the same.
///
/// [`Scope`]: fanfare::Scope
macro_rules! hint {
    ($scope:expr, $($arg:tt)*) => {
        $scope.hint(format_args!($($arg)*))
    };
}

pub(crate) use hint;

/// A hint for when it is a part of the result of a command.
pub fn painted(text: impl Into<String>, theme: Theme) -> String {
    let line = Line {
        tone: Tone::Hint,
        origin: None,
        text: text.into(),
    };

    line.painted(theme)
}

/// How many names to write a command for each of, rather than one which takes
/// any of them.
pub const EACH: usize = 4;

/// The name of a program, how it is exposed, and what has been chosen for it.
pub type Program<'a> = (&'a str, LinkKind, Choices);

/// What can be done, in words, and the commands which do so.
#[derive(Default)]
pub struct Hints {
    rows: Vec<(String, Vec<String>)>,
    compact: bool,
}

impl Hints {
    /// Without empty lines in between, for when there are many of them.
    pub fn compact() -> Self {
        Self {
            compact: true,
            ..Self::default()
        }
    }

    /// Add a command. Those which achieve the same thing go together.
    pub fn add(&mut self, what: impl Into<String>, command: impl Into<String>) {
        let (what, command) = (what.into(), command.into());

        match self.rows.iter_mut().find(|(other, _)| *other == what) {
            Some((_, commands)) => commands.push(command),
            None => self.rows.push((what, vec![command])),
        }
    }

    /// Add a command for each of `names`, or a single one if there are many.
    pub fn each<'a>(
        &mut self,
        what: &str,
        names: impl IntoIterator<Item = &'a str>,
        placeholder: &str,
        command: impl Fn(&str) -> String,
    ) {
        let names = names.into_iter().map(argument).collect::<Vec<_>>();

        if names.len() > EACH {
            self.add(what, command(placeholder));
        } else {
            names.iter().for_each(|name| self.add(what, command(name)));
        }
    }

    /// Add how to choose what a program is allowed to do, if there is anything to
    /// tell about that. The program is called `it` in what is written.
    pub fn allowed(&mut self, program: &Capable, it: &str) {
        if program.describe().is_none() {
            return;
        }

        let has_chosen = program.chosen.is_some_and(|chosen| !chosen.is_empty());

        if let Some(choice) = program.choice() {
            let why = match has_chosen {
                true => "that you chose",
                false => "that are recommended",
            };

            self.add(
                format!("give {it} the special permissions (capabilities) {why}"),
                choose(&program.name, &format!("--capabilities {choice}")),
            );
        }

        if has_chosen || program.chosen.is_none() {
            let what = match has_chosen {
                true => {
                    format!("take back the special permissions (capabilities) that you gave {it}")
                }
                false => format!("have {it} do without special permissions (capabilities)"),
            };

            self.add(what, choose(&program.name, "--no-capabilities"));
        }
    }

    /// Add how to choose what programs of a package are run with, which are those
    /// that use Wine in some way. One of them is called `it` in what is written.
    pub fn wine(&mut self, programs: &[Program<'_>], it: &str) {
        // Scripts choose on their own.
        self.edit(
            format!("choose which Wine or Proton {it} is run with"),
            programs.iter().filter(|p| p.1 == LinkKind::Wine),
            &format!("--wine {RUNNERS}"),
        );

        self.edit(
            format!("choose where {it} keeps its files, which is its Wine prefix"),
            programs,
            "--prefix <DIR>",
        );
    }

    /// Add how to go back on what has been chosen to run programs with.
    pub fn reset_wine(&mut self, programs: &[Program<'_>], it: &str) {
        self.edit(
            format!("stop running {it} with the Wine or Proton that you chose"),
            programs.iter().filter(|p| p.2.wine.is_some()),
            "--no-wine",
        );

        self.edit(
            format!("stop using the Wine prefix that you chose for {it}"),
            programs.iter().filter(|p| p.2.prefix.is_some()),
            "--no-prefix",
        );
    }

    /// Add how to edit one of `programs`, if there are any.
    fn edit<'a>(
        &mut self,
        what: String,
        programs: impl IntoIterator<Item = &'a Program<'a>>,
        option: &str,
    ) {
        let mut names = programs.into_iter().map(|p| p.0);

        if let Some(first) = names.next() {
            let name = only(iter::once(first).chain(names));
            self.add(what, format!("stuva entry edit {name} {option}"));
        }
    }

    /// Add how to tell what files in a package are, which is any of them without
    /// a `path`.
    pub fn classify(&mut self, package: &str, path: Option<&str>) {
        let (what, path) = match path {
            Some(path) => ("choose what it is used as", argument(path)),
            None => ("choose what a file is used as", String::from("<PATH>")),
        };

        let kinds = Kind::value_variants();
        let kinds = kinds.iter().map(|kind| kind.as_str()).collect::<Vec<_>>();
        let (package, kinds) = (argument(package), kinds.join("|"));
        let command = format!("stuva classify {package} {path} --as <{kinds}>");
        self.add(what, command);
    }

    /// Add how to go back to what stuva comes up with for a path.
    pub fn reset_class(&mut self, package: &str, path: &str) {
        let (package, path) = (argument(package), argument(path));

        self.add(
            "forget what you chose to use it as",
            format!("stuva classify {package} {path} --reset"),
        );
    }

    /// The same for everything that has been classified in a package.
    pub fn reset_classes(&mut self, package: &str, classified: &Classified) {
        let paths = classified.iter().map(|c| c.path.as_str());

        self.each(
            "forget what you chose to use a file as",
            paths,
            "<PATH>",
            |path| format!("stuva classify {} {path} --reset", argument(package)),
        );
    }

    /// Write all of them below everything else.
    pub fn write(&self, out: &mut String, theme: Theme) -> fmt::Result {
        if self.rows.is_empty() {
            return Ok(());
        }

        writeln!(
            out,
            "\n  {}",
            theme.paint_mark(Role::Hint, "what you can do")
        )?;

        for (at, (what, commands)) in self.rows.iter().enumerate() {
            if at == 0 || !self.compact {
                writeln!(out)?;
            }

            writeln!(out, "    {}", sanitize(what))?;

            for command in commands {
                let command = theme.paint(Role::Hint, &sanitize(command));
                writeln!(out, "      {command}")?;
            }
        }

        Ok(())
    }
}

/// The one name there is, or else what to put there.
pub fn only<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    let mut names = names.into_iter();

    match (names.next(), names.next()) {
        (Some(name), None) => argument(name),
        _ => String::from("<NAME>"),
    }
}

/// Whether something was installed from a bundle, going by its name.
pub fn is_bundle(install: &Install) -> bool {
    let file = install.asset.as_deref().unwrap_or(&install.url);
    Archive::split_name(file).is_some_and(|(_, archive)| archive == Archive::MsixBundle)
}

/// What an install is of, and where it came from.
pub struct Origin<'a> {
    pub name: &'a str,
    pub version: &'a str,
    pub url: &'a str,
    pub repo: Option<&'a str>,
    pub tag: Option<&'a str>,
    pub asset: Option<&'a str>,
}

impl<'a> From<&'a Install> for Origin<'a> {
    fn from(install: &'a Install) -> Self {
        Self {
            name: &install.name,
            version: &install.version,
            url: &install.url,
            repo: install.repo.as_deref(),
            tag: install.tag.as_deref(),
            asset: install.asset.as_deref(),
        }
    }
}

/// What to install something from again. Where it was is not remembered if it
/// was on this computer, since it is often not there anymore.
pub fn source(url: &str) -> String {
    match source::local_name(url) {
        Some(_) => String::from("<PATH>"),
        None => argument(url),
    }
}

/// The command which installs the same thing again, for options to be added to.
/// With `same_file`, it is sure to be from the same file of a release.
pub fn install<'a>(install: impl Into<Origin<'a>>, host: &Host, same_file: bool) -> String {
    let install = install.into();

    let mut segments = Url::parse(install.url)
        .map(|url| source::segments(&url))
        .unwrap_or_default();

    let last = segments.pop().unwrap_or_default();

    // Where it was is not known, so it says nothing about what it is.
    if source::local_name(install.url).is_some() {
        segments.clear();
    }
    let file = install.asset.unwrap_or(&last);

    let package = Archive::split_name(file).is_some_and(|(_, archive)| archive.is_package());

    // Only going by its name, it can be for something else than it says in it.
    let picked = [*host, host.with(Platform::WINDOWS)]
        .iter()
        .any(|host| github::is_for(file, host));

    let mut out = match (install.repo, install.tag) {
        _ if package && same_file && !picked => format!("stuva install {}", source(install.url)),
        (Some(repo), Some(tag)) => format!("stuva install {}", argument(&format!("{repo}@{tag}"))),
        _ => format!("stuva install {}", source(install.url)),
    };
    let stem = Archive::split_name(file).map_or(file, |(stem, _)| stem);
    let parsed = identify::parse(stem);

    let identity = Identity::determine(&Evidence {
        file,
        repo: install.repo,
        tag: install.tag,
        segments: &segments,
        ..Evidence::default()
    });

    // Only the name of the archive is certain to go before what is in it, which
    // is not known here.
    let named = parsed.name.is_some() && identity.name.is_some_and(|n| n.value == install.name);
    let versioned = identity.version.is_some_and(|v| v.value == install.version);

    // What a package says about itself goes before that.
    if package || !named || !versioned {
        let name = format!("{}@{}", install.name, install.version);
        out.push_str(&format!(" --as {}", argument(&name)));
    }

    // There can be others which would be picked over it.
    let variant =
        !parsed.extra.is_empty() || parsed.platform.libc.is_some_and(|libc| libc != host.libc);

    if same_file
        && (variant || package)
        && (picked || !package)
        && let Some(asset) = install.asset
    {
        out.push_str(&format!(" --asset {}", argument(asset)));
    }

    out
}
