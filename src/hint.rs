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

/// What hints are logged as coming from, which is how they are told apart from
/// everything else.
pub const TARGET: &str = "stuva::hint";

/// Tell the user what they can do next. This is the only way that should be done,
/// so that all of them look the same.
macro_rules! hint {
    ($($arg:tt)*) => {
        tracing::info!(target: $crate::hint::TARGET, $($arg)*)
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

/// What can be changed, and the commands which do so.
#[derive(Default)]
pub struct Hints {
    rows: Vec<(&'static str, String)>,
}

impl Hints {
    pub fn add(&mut self, what: &'static str, command: impl Into<String>) {
        self.rows.push((what, command.into()));
    }

    /// Add a command for each of `names`, or a single one if there are many.
    pub fn each<'a>(
        &mut self,
        what: &'static str,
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
    /// tell about that.
    pub fn allowed(&mut self, package: &str, program: &Capable) {
        if program.describe().is_none() {
            return;
        }

        if let Some(choice) = program.choice() {
            let option = format!("--capabilities {choice}");
            self.add("allowed", choose(package, &program.name, &option));
        }

        if program.chosen.is_none_or(|chosen| !chosen.is_empty()) {
            self.add(
                "allowed",
                choose(package, &program.name, "--no-capabilities"),
            );
        }
    }

    /// Add how to choose what programs of a package are run with, which are those
    /// that use Wine in some way.
    pub fn wine(&mut self, package: &str, programs: &[(&str, LinkKind, Choices)]) {
        type Program<'a> = (&'a str, LinkKind, Choices);

        let mut add = |what, option: &str, is_for: fn(&Program<'_>) -> bool| {
            let mut names = programs.iter().filter(|p| is_for(p)).map(|p| p.0);

            if let Some(first) = names.next() {
                let name = only(iter::once(first).chain(names));
                let package = argument(package);
                self.add(what, format!("stuva entry edit {package} {name} {option}"));
            }
        };

        // Scripts choose on their own.
        let wine = format!("--wine {RUNNERS}");
        add("wine", &wine, |(_, kind, _)| *kind == LinkKind::Wine);
        add("wine", "--no-wine", |(.., choices)| choices.wine.is_some());
        add("prefix", "--prefix <DIR>", |_| true);
        add("prefix", "--no-prefix", |(.., choices)| {
            choices.prefix.is_some()
        });
    }

    /// Add how to tell what files in a package are.
    pub fn classify(&mut self, package: &str, path: &str) {
        let path = match path {
            "<PATH>" => path.to_owned(),
            path => argument(path),
        };

        let kinds = Kind::value_variants();
        let kinds = kinds.iter().map(|kind| kind.as_str()).collect::<Vec<_>>();
        let (package, kinds) = (argument(package), kinds.join("|"));
        let command = format!("stuva classify {package} {path} --as <{kinds}>");
        self.add("classes", command);
    }

    /// Add how to go back to what stuva comes up with for a path.
    pub fn reset_class(&mut self, package: &str, path: &str) {
        self.each("classes", [path], "<PATH>", |path| {
            format!("stuva classify {} {path} --reset", argument(package))
        });
    }

    /// The same for everything that has been classified in a package.
    pub fn reset_classes(&mut self, package: &str, classified: &Classified) {
        let paths = classified.iter().map(|c| c.path.as_str());

        self.each("classes", paths, "<PATH>", |path| {
            format!("stuva classify {} {path} --reset", argument(package))
        });
    }

    /// Write all of them below everything else.
    pub fn write(&self, out: &mut String, theme: Theme) -> fmt::Result {
        if self.rows.is_empty() {
            return Ok(());
        }

        writeln!(out, "\n  {}", theme.paint_mark(Role::Hint, "to change"))?;
        let mut last = None;

        for (what, command) in &self.rows {
            let label = if last == Some(what) { "" } else { what };
            let command = theme.paint(Role::Hint, &sanitize(command));
            writeln!(out, "    {label:<10}{command}")?;
            last = Some(what);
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

/// The command which installs the same thing again, for options to be added to.
/// With `same_file`, it is sure to be from the same file of a release.
pub fn install<'a>(install: impl Into<Origin<'a>>, host: &Host, same_file: bool) -> String {
    let install = install.into();

    let mut segments = Url::parse(install.url)
        .map(|url| source::segments(&url))
        .unwrap_or_default();

    let last = segments.pop().unwrap_or_default();
    let file = install.asset.unwrap_or(&last);

    let package = Archive::split_name(file).is_some_and(|(_, archive)| archive.is_package());

    // Only going by its name, it can be for something else than it says in it.
    let picked = [*host, host.with(Platform::WINDOWS)]
        .iter()
        .any(|host| github::is_for(file, host));

    let source = match (install.repo, install.tag) {
        _ if package && same_file && !picked => install.url.to_owned(),
        (Some(repo), Some(tag)) => format!("{repo}@{tag}"),
        _ => install.url.to_owned(),
    };

    let mut out = format!("stuva install {}", argument(&source));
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
