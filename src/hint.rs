//! Commands which change what is shown, for the user to copy.

use std::fmt::{self, Write};

use reqwest::Url;

use crate::archive::Archive;
use crate::db::Install;
use crate::expose::argument;
use crate::identify::{self, Evidence, Identity};
use crate::platform::Host;
use crate::source;
use crate::ui::sanitize;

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

    /// Add how to choose what programs for Windows are run with. This is only
    /// up to the environment, and not something that stuva remembers.
    pub fn wine(&mut self, program: &str, uses_wine: bool) {
        self.add("prefixes", format!("STUVA_PREFIX=<DIR> {program}"));

        // Scripts choose on their own.
        if uses_wine {
            self.add("wine", format!("STUVA_WINE=<wine|proton|PATH> {program}"));
        }
    }

    /// Write all of them below everything else.
    pub fn write(&self, out: &mut String) -> fmt::Result {
        if self.rows.is_empty() {
            return Ok(());
        }

        writeln!(out, "\n  to change")?;
        let mut last = None;

        for (what, command) in &self.rows {
            let label = if last == Some(what) { "" } else { what };
            writeln!(out, "    {label:<10}{}", sanitize(command))?;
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

/// The command which installs the same thing again, for options to be added to.
/// With `same_file`, it is sure to be from the same file of a release.
pub fn install(install: &Install, host: &Host, same_file: bool) -> String {
    let mut segments = Url::parse(&install.url)
        .map(|url| source::segments(&url))
        .unwrap_or_default();

    let last = segments.pop().unwrap_or_default();
    let file = install.asset.as_deref().unwrap_or(&last);

    let source = match (&install.repo, &install.tag) {
        (Some(repo), Some(tag)) => format!("{repo}@{tag}"),
        _ => install.url.clone(),
    };

    let mut out = format!("stuva install {}", argument(&source));
    let stem = Archive::split_name(file).map_or(file, |(stem, _)| stem);
    let parsed = identify::parse(stem);

    let identity = Identity::determine(&Evidence {
        file,
        repo: install.repo.as_deref(),
        tag: install.tag.as_deref(),
        segments: &segments,
        ..Evidence::default()
    });

    // Only the name of the archive is certain to go before what is in it, which
    // is not known here.
    let named = parsed.name.is_some() && identity.name.is_some_and(|n| n.value == install.name);
    let versioned = identity.version.is_some_and(|v| v.value == install.version);

    if !named || !versioned {
        let name = format!("{}@{}", install.name, install.version);
        out.push_str(&format!(" --as {}", argument(&name)));
    }

    // There can be others which would be picked over it.
    let variant =
        !parsed.extra.is_empty() || parsed.platform.libc.is_some_and(|libc| libc != host.libc);

    if same_file
        && variant
        && let Some(asset) = &install.asset
    {
        out.push_str(&format!(" --asset {}", argument(asset)));
    }

    out
}
