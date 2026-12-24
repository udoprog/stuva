//! The command line.

use std::collections::BTreeSet;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::builder::{NonEmptyStringValueParser, TypedValueParser};
use clap::{ArgAction, Args, Parser, Subcommand};
use fanfare::{Cell, Data, Scope, Table};
use serde_json::Value as Json;
use terrarium::Capabilities;

use crate::app::capabilities::Recommend;
use crate::app::{self, AddOptions, App, EditOptions, Options};
use crate::assets::{Address, Picked};
use crate::blocking::run_blocking;
use crate::classify;
use crate::config::Config;
use crate::current::How;
use crate::db::Install;
use crate::dirs::Dirs;
use crate::entry::{Choices, Kind, Wanted};
use crate::error::{Message, Result, fail};
use crate::expose::argument;
use crate::hint::hint;
use crate::identify;
use crate::info;
use crate::kept::Decision;
use crate::platform::Platform;
use crate::source::Source;
use crate::system::{Env, System};
use crate::tell::{self, Telling};
use crate::ui::{self, sanitize};
use crate::uri::Uri;
use crate::wine::{Origin, RUNNERS, VARIABLE, Wines};

/// Install prebuilt release archives into your home directory, and keep track
/// of them.
#[derive(Parser)]
#[command(version = crate::VERSION, about, max_term_width = 80)]
pub struct Opts {
    /// Show more of what is going on: every step, then debug and trace logs.
    /// Can be repeated.
    #[arg(short, long, global = true, action = ArgAction::Count)]
    pub verbose: u8,

    /// Only show that something was done, without what changed because of it.
    #[arg(short, long, global = true)]
    pub quiet: bool,

    /// Write one line at a time, even if there is a terminal to show progress
    /// in.
    #[arg(long, global = true)]
    pub plain: bool,

    #[command(subcommand)]
    command: Command,
}

impl Opts {
    /// What decides how much fanfare shows, and how.
    pub fn flags(&self) -> fanfare::Flags {
        let mut flags = fanfare::Flags::default();
        flags.plain = self.plain;
        flags.verbose = self.verbose >= 1;
        flags.debug = self.verbose >= 2;
        flags.trace = self.verbose >= 3;
        flags
    }
}

#[derive(Subcommand)]
enum Command {
    /// Set a GitHub update origin for an installed package, without reinstalling it.
    Origin {
        /// The name of the package, or one version of it as `NAME@VERSION`.
        package: String,
        /// OWNER/REPO, optionally followed by @TAG matching the installed version,
        /// which is the one in use if there are several.
        source: String,
        /// A pattern for which file of later releases to use. Without it the one
        /// there is stays, unless this is another repository.
        #[arg(long)]
        asset: Option<String>,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Install directories, archives, or the latest releases of projects.
    ///
    /// Each source is the URL or path of a .tar, .tar.gz, .zip, .tar.xz, .tar.zst
    /// or .rar archive, or of a .deb, .rpm, .msi, .msix or .msixbundle package, or a
    /// GitHub repository: <owner>/<repo>[@<tag>].
    /// Directories require an explicit version with --as NAME@VERSION.
    #[command(visible_alias = "add")]
    Install {
        /// What to install.
        #[arg(required = true, value_name = "SOURCE")]
        sources: Vec<String>,
        #[command(flatten)]
        identity: IdentityArgs,
        /// Only unpack it, without exposing anything in it.
        ///
        /// Use `stuva entry add` to name what to run in it. This is remembered
        /// for when the same thing is updated or installed again.
        #[arg(long, conflicts_with = "no_stow")]
        stow: bool,
        /// Expose what is in it after all, if it was only stowed before.
        #[arg(long)]
        no_stow: bool,
        /// Name something to run in it, like `stuva entry add` does for what is
        /// installed. Can be repeated.
        ///
        /// The path is relative to the directory of the install. Without a name
        /// it is run by that of the file. Put `./` before a path if there is a
        /// `=` in the first part of it.
        #[arg(long = "entry", value_name = "[NAME=]PATH")]
        entries: Vec<String>,
        /// How to make the directory that the version in use is run from.
        ///
        /// It is called `current` and stays in the same place between versions.
        /// This is remembered for when the same thing is updated or installed
        /// again.
        #[arg(long, value_name = "HOW")]
        current: Option<How>,
        #[command(flatten)]
        missing: MissingArgs,
        /// Replace the same version if it is already installed, and files
        /// which are in the way.
        #[arg(short, long)]
        force: bool,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Show what is in an archive or an install, what each file in it is used
    /// as, and how it would be installed.
    Inspect {
        /// What to look at, which is anything that can be installed, or what is
        /// installed as <name> or <name>@<version>.
        ///
        /// Something without a slash which is not a file is looked for among
        /// what is installed.
        source: String,
        #[command(flatten)]
        identity: IdentityArgs,
    },
    /// Pick which release asset to use, and configure the pattern for future
    /// updates.
    ///
    /// For an installed package this saves the asset pattern used by `stuva
    /// update`. For a GitHub repository it opens an interactive picker and
    /// installs the chosen asset.
    Pick {
        /// An installed package name, or a GitHub repository like
        /// <owner>/<repo>[@<tag>].
        target: String,
        /// Set the update pattern directly instead of picking interactively
        /// (for an installed package).
        #[arg(value_name = "PATTERN", conflicts_with = "reset")]
        pattern: Option<String>,
        /// Forget the remembered asset pattern for an installed package.
        #[arg(long)]
        reset: bool,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Add, change and remove assets, which are icons that can be used for what
    /// is in the menu of applications.
    Asset {
        #[command(subcommand)]
        command: AssetCommand,
    },
    /// List, change and disable recipes, which tell what files in a package are
    /// by what they are called.
    Recipe {
        #[command(subcommand)]
        command: RecipeCommand,
    },
    /// Pick which release to use, and configure the tag pattern for future
    /// updates.
    ///
    /// For an installed package this saves the release pattern used by `stuva
    /// update`. For a GitHub repository it opens an interactive release picker
    /// and installs the chosen release.
    Release {
        /// An installed package name, or a GitHub repository like
        /// <owner>/<repo>.
        target: String,
        /// Set the release tag pattern directly instead of picking
        /// interactively (for an installed package).
        #[arg(value_name = "PATTERN", conflicts_with = "reset")]
        pattern: Option<String>,
        /// Include prereleases.
        #[arg(long)]
        pre: bool,
        /// Forget the remembered release pattern for an installed package.
        #[arg(long)]
        reset: bool,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Show what files in a package are used as, or tell what they are.
    ///
    /// What you tell goes before what stuva comes up with, and is remembered for
    /// every version of the package. Everything that depends on it is made
    /// again, such as desktop entries and icons. `stuva inspect` shows what
    /// every file is used as.
    Classify {
        /// The name of the package. To only look at it, this can also be
        /// <name>@<version>.
        package: String,
        /// The files, relative to the directory of the install. This can also
        /// be a directory or a pattern, like for `stuva files keep`.
        path: String,
        /// What the files are, or `none` to not use them as anything.
        #[arg(long = "as", value_name = "CLASS", value_enum)]
        class: Option<classify::Kind>,
        /// Which one to use if there are several for the same thing, where the
        /// highest is. Without it, it goes before everything that stuva comes
        /// up with.
        #[arg(long, value_name = "N", requires = "class")]
        priority: Option<u32>,
        /// Go back to what stuva comes up with.
        #[arg(long, conflicts_with = "class")]
        reset: bool,
        /// Replace files which are in the way.
        #[arg(short, long)]
        force: bool,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// List what is installed.
    #[command(visible_alias = "list")]
    Ls,
    /// Show everything about what is installed.
    Info {
        /// What to show, as <name> for all versions or <name>@<version>.
        #[arg(required = true, value_name = "PACKAGE")]
        packages: Vec<String>,
    },
    /// Switch to another install of a package.
    Use {
        /// The install to use, as <name>@<version>.
        package: String,
        #[command(flatten)]
        missing: MissingArgs,
        /// Replace files which are in the way.
        #[arg(short, long)]
        force: bool,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Rename an installed package.
    ///
    /// Everything that the package exposes, along with anything else that
    /// depends on where it is, is generated again.
    #[command(visible_alias = "mv")]
    Rename {
        /// The name of the package.
        package: String,
        /// What to call it from now on.
        #[arg(value_name = "NAME")]
        name: String,
        /// Replace files which are in the way.
        #[arg(short, long)]
        force: bool,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Manage what packages are run by.
    ///
    /// What you name yourself is remembered for every version of a package, and
    /// goes before what stuva comes up with on its own.
    Entry {
        #[command(subcommand)]
        command: EntryCommand,
    },
    /// Decide about files that were added or changed in a package since it was
    /// installed, such as settings that a program saves next to itself.
    ///
    /// Every install, which is one version of a package, has a directory of its
    /// own. What you keep is moved along to whichever install is in use, and
    /// what you ignore is removed along with the install that it is in. One
    /// with anything else in it is not removed without --force.
    Files {
        #[command(subcommand)]
        command: FilesCommand,
    },
    /// Remove what is installed.
    ///
    /// Programs for Windows have a Wine prefix, which is removed along with the
    /// last install of the package. That includes anything which was saved in
    /// it.
    #[command(visible_alias = "remove")]
    Rm {
        /// What to remove, as <name>@<version> or <name> for all versions.
        #[arg(required = true, value_name = "PACKAGE")]
        packages: Vec<String>,
        /// Remove it even if it has changed since it was installed.
        #[arg(short, long)]
        force: bool,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Remove old installs of packages.
    ///
    /// This keeps the install in use and those that were used most recently, up
    /// to `keep_versions` in the configuration, which is 2 by default. It also
    /// removes the archives in the cache that are no longer needed.
    Prune {
        /// The names of the packages to remove old installs of, which is all of
        /// them by default.
        #[arg(value_name = "PACKAGE")]
        packages: Vec<String>,
        /// Remove them even if they have changed since they were installed.
        #[arg(short, long)]
        force: bool,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Check if anything has changed since it was installed.
    ///
    /// If everything has been moved to another directory, what is exposed is
    /// first corrected where it has the full path of where it was. Anything that
    /// you have changed is left as it is.
    ///
    /// Use `stuva files info` to see what is stored about the files, which is
    /// what they are compared to.
    Verify {
        /// What to check, which is everything by default.
        #[arg(value_name = "PACKAGE")]
        packages: Vec<String>,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// List what there are newer releases of.
    Outdated {
        /// What to look for, which is everything by default.
        #[arg(value_name = "PACKAGE")]
        packages: Vec<String>,
        /// Include pre-releases.
        #[arg(long)]
        pre: bool,
    },
    /// Install newer releases of what is installed.
    ///
    /// The version that was used before is kept, so that it is possible to
    /// switch back to it, while older ones are removed. How many to keep is
    /// `keep_versions` in the configuration.
    #[command(visible_alias = "upgrade")]
    Update {
        /// What to update, which is everything by default.
        #[arg(value_name = "PACKAGE")]
        packages: Vec<String>,
        /// Include pre-releases.
        #[arg(long)]
        pre: bool,
        #[command(flatten)]
        missing: MissingArgs,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Show what there is to run programs for Windows with, and add to it.
    ///
    /// Wine is found in your PATH and Proton in Steam. Programs look for them
    /// each time that they start, and use the first one unless `stuva wine
    /// default` has chosen another one. `stuva entry edit --wine` chooses one for
    /// a program, and STUVA_WINE goes before both.
    Wine {
        #[command(subcommand)]
        command: WineCommand,
    },
    /// Manage the cache of downloaded archives.
    Cache {
        #[command(subcommand)]
        command: CacheCommand,
    },
    /// Write the path that a `stuva://` URI stands for, for use in scripts.
    ///
    /// These are the same for everyone, wherever their directories are. `stuva
    /// paths` lists what there is. The path does not have to exist.
    Path {
        /// The URI, such as `stuva://package/<name>/current/<path>`.
        uri: String,
    },
    /// List what `stuva://` URIs stand for.
    Paths,
    /// List every setting of stuva as a whole, with the value that is used and
    /// where that is from.
    ///
    /// Values are written as JSON. They are from `~/.config/stuva/config.toml`
    /// (`file`), from what has been chosen with stuva itself (`chosen`), from
    /// the environment variable that is named, or otherwise the default.
    Config,
    /// Log in to GitHub to raise API rate limits when checking releases.
    ///
    /// Guides you through creating a read-only fine-grained personal access
    /// token, verifies it against the GitHub API, and saves it with owner-only
    /// permissions.
    Login {
        /// Read the token from standard input instead of prompting
        /// interactively.
        #[arg(long, conflicts_with = "status")]
        with_token: bool,
        /// Show whether a GitHub token is active and check its rate limit.
        #[arg(long)]
        status: bool,
    },
    /// Remove the saved GitHub token.
    Logout,
    /// Update stuva itself to the latest release.
    SelfUpdate {
        /// Install the latest release even if it is not newer.
        #[arg(short, long)]
        force: bool,
    },
}

/// What is told about a dry run of something that downloads things.
const APART_FROM_CACHE: &str = "nothing was changed apart from the cache, since this is a dry run";

/// Whether `stuva pick` and `stuva release` are to install something, rather than
/// being about a package which is installed.
fn is_source(target: &str) -> bool {
    target.contains('/') || target.contains("://")
}

impl Command {
    /// What to do about capabilities that are recommended for what it changes.
    fn recommend(&self) -> Recommend {
        match self {
            Self::Install { .. } | Self::Pick { .. } | Self::Release { .. } => Recommend::Ask,
            Self::Update { .. }
            | Self::Entry {
                command: EntryCommand::Add { .. },
            } => Recommend::Tell,
            _ => Recommend::Ignore,
        }
    }

    /// What to tell about not having changed anything, if that is what is asked
    /// for.
    fn dry_run(&self) -> Option<&'static str> {
        let (dry, text) = match self {
            Self::Install { dry, .. }
            | Self::Update { dry, .. }
            | Self::Wine {
                command: WineCommand::Install { dry, .. } | WineCommand::Update { dry, .. },
            } => (dry, APART_FROM_CACHE),
            Self::Pick { target, dry, .. } | Self::Release { target, dry, .. }
                if is_source(target) =>
            {
                (dry, APART_FROM_CACHE)
            }
            Self::Classify { dry, .. }
            | Self::Pick { dry, .. }
            | Self::Release { dry, .. }
            | Self::Origin { dry, .. }
            | Self::Use { dry, .. }
            | Self::Rename { dry, .. }
            | Self::Entry {
                command:
                    EntryCommand::Add { dry, .. }
                    | EntryCommand::Edit { dry, .. }
                    | EntryCommand::Rm { dry, .. }
                    | EntryCommand::Rename { dry, .. },
            }
            | Self::Files {
                command:
                    FilesCommand::Edit { dry, .. }
                    | FilesCommand::Keep { dry, .. }
                    | FilesCommand::Ignore { dry, .. }
                    | FilesCommand::Forget { dry, .. },
            }
            | Self::Rm { dry, .. }
            | Self::Prune { dry, .. }
            | Self::Verify { dry, .. }
            | Self::Wine {
                command:
                    WineCommand::Add { dry, .. }
                    | WineCommand::Rm { dry, .. }
                    | WineCommand::Default { dry, .. },
            }
            | Self::Asset {
                command:
                    AssetCommand::Add { dry, .. }
                    | AssetCommand::Edit { dry, .. }
                    | AssetCommand::Rm { dry, .. },
            }
            | Self::Recipe {
                command:
                    RecipeCommand::Edit { dry, .. }
                    | RecipeCommand::Rm { dry, .. }
                    | RecipeCommand::Enable { dry, .. }
                    | RecipeCommand::Disable { dry, .. },
            }
            | Self::Cache {
                command: CacheCommand::Clear { dry },
            } => (dry, "nothing was changed, since this is a dry run"),
            _ => return None,
        };

        dry.dry_run.then_some(text)
    }
}

#[derive(Subcommand)]
enum FilesCommand {
    /// Decide about files in your editor.
    ///
    /// It has a list of what is extra, changed or already decided on, where you
    /// change the word in front of each of them. How that works is told in there.
    /// The editor is what VISUAL or EDITOR is set to.
    Edit {
        /// The name of the package.
        package: String,
        /// Ask about each file that nothing has been decided about, instead of
        /// opening an editor.
        #[arg(short, long)]
        interactive: bool,
        /// Only list or ask about extra files, which are those that did not come
        /// with the package.
        #[arg(long)]
        extra: bool,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Keep files or directories when switching to another version.
    ///
    /// Those which are in another version than the one in use are moved to it,
    /// unless it has another one in place of them.
    Keep {
        /// The name of the package.
        package: String,
        /// What to keep, relative to the directory of the install. This can
        /// also be a pattern, where `*` is anything other than a `/`. There can
        /// be any number of them.
        #[arg(value_name = "PATH")]
        paths: Vec<String>,
        /// Keep every extra file that nothing has been decided about, which are
        /// those that did not come with the package.
        #[arg(long)]
        extra: bool,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Do not care about files or directories, like logs and caches.
    Ignore {
        /// The name of the package.
        package: String,
        /// What to ignore, like for `stuva files keep`.
        #[arg(value_name = "PATH")]
        paths: Vec<String>,
        /// Ignore every extra file that nothing has been decided about, which
        /// are those that did not come with the package.
        #[arg(long)]
        extra: bool,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Forget that something is kept or ignored.
    Forget {
        /// The name of the package.
        package: String,
        /// What to forget about, the way it was decided on.
        #[arg(required = true, value_name = "PATH")]
        paths: Vec<String>,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Show what is stored about the files of a package, such as their
    /// checksums.
    ///
    /// This is what was recorded when it was installed, so the files are not
    /// read and do not have to be there. Use `stuva verify` to compare them to
    /// it.
    Info {
        /// What to look at, as <name> for the install in use or
        /// <name>@<version>.
        package: String,
        /// Only show these files, and what is in these directories, relative to
        /// the directory of the install. These can also be patterns, like for
        /// `stuva files keep`.
        #[arg(value_name = "PATH")]
        paths: Vec<String>,
    },
    /// List every file that has been added, changed or removed.
    #[command(visible_alias = "list")]
    Ls {
        /// What to look at, as <name> for all versions or <name>@<version>. This
        /// is everything by default.
        #[arg(value_name = "PACKAGE")]
        packages: Vec<String>,
    },
}

#[derive(Subcommand)]
enum EntryCommand {
    /// Name something to run in a package.
    Add {
        /// The name of the package.
        package: String,
        /// The file to run, relative to the directory of the install. What
        /// looks like programs is listed if this is left out.
        path: Option<String>,
        /// What to run it by, instead of the name of the file.
        #[arg(long = "as", value_name = "NAME")]
        name: Option<String>,
        #[command(flatten)]
        choices: ChoiceArgs,
        /// Replace files which are in the way.
        #[arg(short, long)]
        force: bool,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Change something that a package is run by.
    ///
    /// For something which stuva came up with on its own, only what you change
    /// is remembered. The rest of it still is what each version comes with.
    Edit {
        /// What it is run by.
        name: String,
        /// What to run it by from now on.
        #[arg(long = "as", value_name = "NAME")]
        new_name: Option<String>,
        /// The file to run, relative to the directory of the install.
        #[arg(long)]
        path: Option<String>,
        #[command(flatten)]
        choices: ChoiceArgs,
        /// Go back to running it with what is found.
        #[arg(long, conflicts_with = "wine")]
        no_wine: bool,
        /// Go back to the Wine prefix that belongs to the package. What is in
        /// the other one is left as it is.
        #[arg(long, conflicts_with = "prefix")]
        no_prefix: bool,
        /// Stop setting an environment variable. Can be repeated.
        #[arg(long = "unset-env", value_name = "NAME", value_parser = env_name)]
        unset_env: Vec<String>,
        /// Stop setting any environment variables.
        #[arg(long, conflicts_with = "unset_env")]
        no_env: bool,
        /// Go back to how it was before any changes, apart from those which are
        /// made at the same time.
        ///
        /// This also brings back something that stuva came up with on its own
        /// after it has been removed.
        #[arg(long)]
        reset: bool,
        /// Replace files which are in the way.
        #[arg(short, long)]
        force: bool,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Show everything about something that a package is run by, and how to
    /// change it.
    Info {
        /// What it is run by.
        name: String,
    },
    /// List what packages are run by.
    #[command(visible_alias = "list")]
    Ls {
        /// The name of a package, which is all of them by default.
        package: Option<String>,
    },
    /// Remove something that a package is run by.
    ///
    /// Something which stuva came up with on its own stays removed when the
    /// package is updated.
    #[command(visible_alias = "remove")]
    Rm {
        /// What it is run by.
        name: String,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Give something that a package is run by another name.
    ///
    /// This is the same as `stuva entry edit <name> --as <new-name>`. The name
    /// is remembered for every version of the package, and what is in the menu
    /// of applications is renamed along with it.
    #[command(visible_alias = "mv")]
    Rename {
        /// What it is run by.
        name: String,
        /// What to run it by from now on.
        #[arg(value_name = "NEW_NAME")]
        new_name: String,
        /// Replace files which are in the way.
        #[arg(short, long)]
        force: bool,
        #[command(flatten)]
        dry: DryRunArgs,
    },
}

/// For every command that changes something.
#[derive(Args)]
struct DryRunArgs {
    /// Show what would be changed, without changing any of it.
    #[arg(long)]
    dry_run: bool,
}

#[derive(Args)]
struct MissingArgs {
    /// Go on without an entrypoint that you have added or changed, if what it
    /// runs is no longer there. It is forgotten. Can be repeated.
    #[arg(long = "allow-missing", value_name = "NAME")]
    allow_missing: Vec<String>,
}

#[derive(Args)]
struct MenuArgs {
    /// Add the graphical programs for Windows in it to the menu of
    /// applications, which is remembered as well.
    #[arg(long, conflicts_with = "no_desktop")]
    desktop: bool,
    /// Do not add anything to the menu of applications, nor ask about it.
    #[arg(long)]
    no_desktop: bool,
}

impl MenuArgs {
    fn desktop(&self) -> Option<bool> {
        (self.desktop || self.no_desktop).then_some(self.desktop)
    }
}

/// What can be chosen about a single entrypoint.
#[derive(Args)]
struct ChoiceArgs {
    /// How to run it, instead of what is determined from the file.
    #[arg(long, value_enum)]
    kind: Option<Kind>,
    /// Add it to the menu of applications, whatever kind of program it is.
    #[arg(long, conflicts_with = "no_desktop")]
    desktop: bool,
    /// Do not add it to the menu of applications.
    #[arg(long)]
    no_desktop: bool,
    /// What to call it in the menu of applications.
    #[arg(long, value_name = "TEXT", value_parser = title)]
    title: Option<String>,
    /// What to describe it as in the menu of applications.
    #[arg(long, value_name = "TEXT", value_parser = description)]
    description: Option<String>,
    /// The icon to have in the menu of applications, which is a file or the name
    /// of an asset.
    ///
    /// A file can be a PNG, SVG or .ico file, or a program for Windows. It is
    /// copied to the assets of the package, so it is not needed after that. Put
    /// `#` and the number or name of an icon after a program to use another one
    /// than its main icon, such as `app.exe#2`. `stuva inspect` lists those in a
    /// package. The path can also be relative to the directory of the install.
    ///
    /// `stuva asset list` shows what assets there are. Use the URI of one if
    /// there is something else by the same name.
    #[arg(long, value_name = "PATH[#ICON]|NAME|URI")]
    icon: Option<PathBuf>,
    /// What to run it with if it is for Windows, instead of what is found first.
    ///
    /// This is `wine`, `proton` for the best one there is, the name of one in
    /// `stuva wine list` or the path of one. Setting STUVA_WINE goes before it.
    #[arg(long, value_name = "WINE", value_parser = NonEmptyStringValueParser::new())]
    wine: Option<String>,
    /// The directory to use as its Wine prefix, instead of the one that belongs
    /// to the package.
    ///
    /// It is created if it is missing, and never removed by stuva. Setting
    /// STUVA_PREFIX goes before it.
    #[arg(long, value_name = "DIR", value_parser = NonEmptyStringValueParser::new().map(PathBuf::from))]
    prefix: Option<PathBuf>,
    /// Let it do some of what only root can, such as `cap_net_raw` to see what is
    /// sent over the network. Several of them have a comma in between.
    ///
    /// They are given to it by running `setcap` with sudo, which is done again
    /// when another version is used. Anything that you run can use the program
    /// to do the same. `man capabilities` has every one there is.
    #[arg(long, value_name = "NAMES", value_parser = capabilities, conflicts_with = "no_capabilities")]
    capabilities: Option<Capabilities>,
    /// Do not let it do anything that you can't, even if that is recommended.
    #[arg(long)]
    no_capabilities: bool,
    /// Set an environment variable when running it, as `NAME=VALUE`. Can be
    /// repeated.
    #[arg(long, value_name = "NAME=VALUE", value_parser = env_var)]
    env: Vec<(String, String)>,
}

impl ChoiceArgs {
    /// The icon still has to be stored if there is one.
    async fn choices(
        self,
        app: &App,
        system: &System,
        package: &str,
        is_new: bool,
    ) -> Result<(Choices, Option<Picked>)> {
        let picked = match self.icon {
            Some(path) => Some(app.choose_icon(&system.env, package, path).await?),
            None => None,
        };

        let wine = match self.wine {
            Some(wine) => Some(app.choose_wine(&system.env, wine).await?),
            None => None,
        };

        let prefix = match self.prefix {
            Some(prefix) => Some(app.choose_prefix(&system.env, prefix, is_new).await?),
            None => None,
        };

        let choices = Choices {
            wine,
            prefix,
            capabilities: self
                .capabilities
                .or(self.no_capabilities.then_some(Capabilities::NONE)),
            kind: self.kind,
            desktop: (self.desktop || self.no_desktop).then_some(self.desktop),
            title: self.title,
            description: self.description,
            icon: picked.as_ref().map(|picked| picked.asset.clone()),
            env: self.env.into_iter().collect(),
        };

        Ok((choices, picked))
    }
}

fn capabilities(text: &str) -> Result<Capabilities, String> {
    crate::capabilities::parse(text.split(','))
}

fn env_var(text: &str) -> Result<(String, String), String> {
    let Some((name, value)) = text.split_once('=') else {
        return Err(format!("expected NAME=VALUE, got {text:?}"));
    };

    let name = env_name(name)?;

    if value.contains('\0') {
        return Err(String::from(
            "environment variable value cannot contain NUL",
        ));
    }

    Ok((name, value.to_owned()))
}

fn env_name(name: &str) -> Result<String, String> {
    let mut chars = name.chars();

    let valid = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');

    if !valid {
        return Err(format!(
            "{name:?} is not a valid environment variable name, which has to start with a letter or `_` and only have letters, digits and `_`"
        ));
    }

    if READONLY.contains(&name) {
        return Err(format!(
            "{name} can't be set, since shells such as bash keep it for themselves"
        ));
    }

    Ok(name.to_owned())
}

/// Variables which bash does not let scripts set. Trying to ends them.
const READONLY: &[&str] = &[
    "BASHOPTS",
    "EUID",
    "FUNCNAME",
    "GROUPS",
    "PPID",
    "SHELLOPTS",
    "UID",
];

fn title(text: &str) -> Result<String, &'static str> {
    match text.trim() {
        "" => Err("expected something to call it"),
        text => Ok(text.to_owned()),
    }
}

fn description(text: &str) -> Result<String, &'static str> {
    match text.trim() {
        "" => Err("expected something to describe it as"),
        text => Ok(text.to_owned()),
    }
}

#[derive(Subcommand)]
enum WineCommand {
    /// Install a managed GE-Proton runtime.
    Install {
        #[arg(value_parser = ["proton"])]
        runtime: String,
        /// Release tag to install; defaults to the latest release.
        #[arg(long)]
        version: Option<String>,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Update the managed Proton runtime.
    Update {
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// List every Wine and Proton, with the one that is used marked by a `*`.
    #[command(visible_alias = "list")]
    Ls,
    /// Add a Wine or Proton which is somewhere else than where stuva looks.
    ///
    /// This does not change which one is used. `stuva entry edit --wine` does.
    Add {
        /// The `wine` program of a Wine, or the `proton` script of a Proton.
        path: PathBuf,
        /// What to call it, instead of something made up from the path.
        #[arg(long = "as", value_name = "NAME")]
        name: Option<String>,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Choose what programs for Windows are run with when nothing has been
    /// chosen for them, instead of the first one that is found.
    ///
    /// Everything that is exposed is changed to use it. Leave out the name to
    /// see which one it is.
    Default {
        /// `wine` or `proton` for the first one of those that is found, or the
        /// name or path of one, like with `stuva entry edit --wine`.
        #[arg(value_name = "wine|proton|NAME|PATH", conflicts_with = "reset")]
        name: Option<String>,
        /// Go back to running them with the first one that is found.
        #[arg(long)]
        reset: bool,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Forget about a Wine or Proton that you have added. It is not deleted.
    #[command(visible_alias = "remove")]
    Rm {
        /// What it is called.
        name: String,
        #[command(flatten)]
        dry: DryRunArgs,
    },
}

#[derive(Subcommand)]
enum AssetCommand {
    /// Add an icon that every package can use.
    ///
    /// It is copied, so the file is not needed after that. Use it with `stuva
    /// entry edit --icon <NAME>`. One that is given to that as a file is added as
    /// well, but belongs to the package.
    Add {
        /// A PNG, SVG or .ico file, or a program for Windows. Put `#` and the
        /// number or name of an icon after a program to use another one than its
        /// main icon.
        #[arg(value_name = "PATH[#ICON]")]
        path: PathBuf,
        /// What to call it, instead of the name of the file.
        #[arg(long = "as", value_name = "NAME")]
        name: Option<String>,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Change what an asset is called or what is in it. Everything that uses it
    /// follows along.
    Edit {
        /// Its name, or its URI if there are several by that name.
        asset: String,
        /// What to call it from now on.
        #[arg(long = "as", value_name = "NAME")]
        name: Option<String>,
        /// What to replace it with, like for `stuva asset add`.
        #[arg(long, value_name = "PATH[#ICON]")]
        path: Option<PathBuf>,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Show everything about an asset, and how to change it.
    Info {
        /// Its name, or its URI if there are several by that name.
        asset: String,
    },
    /// List assets with what they are used for.
    #[command(visible_alias = "list")]
    Ls {
        /// Only list those which belong to this package.
        package: Option<String>,
    },
    /// Remove an asset.
    #[command(visible_alias = "remove")]
    Rm {
        /// Its name, or its URI if there are several by that name.
        asset: String,
        /// Remove it even if it is used, which then gets the icon that it would
        /// have without it.
        #[arg(short, long)]
        force: bool,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// What picked a file from a release before.
    #[command(external_subcommand)]
    Other(Vec<String>),
}

#[derive(Subcommand)]
enum RecipeCommand {
    /// List every recipe with what it is for, and what is wrong with those that
    /// can't be used.
    #[command(visible_alias = "list")]
    Ls,
    /// Show what is in a recipe, and whether it is used.
    Show {
        /// The name of the recipe.
        name: String,
    },
    /// Change a recipe in your editor, or add one if there is none by that name.
    ///
    /// The editor is what VISUAL or EDITOR is set to. For a recipe that is built
    /// in only what you change is stored, so that it still gets what is changed
    /// in later versions of stuva. If those can't be combined, the one that is
    /// built in is used until you have edited it again.
    Edit {
        /// The name of the recipe.
        name: String,
        /// Have what is in this file in it, instead of opening an editor.
        #[arg(long, value_name = "PATH")]
        from: Option<PathBuf>,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Remove a recipe of your own, or what you have changed in one that is built
    /// in.
    #[command(visible_alias = "remove")]
    Rm {
        /// The name of the recipe.
        name: String,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Use a recipe again after it has been disabled.
    Enable {
        /// The name of the recipe.
        name: String,
        #[command(flatten)]
        dry: DryRunArgs,
    },
    /// Do not use a recipe, such as one that is built in but causes problems.
    Disable {
        /// The name of the recipe.
        name: String,
        #[command(flatten)]
        dry: DryRunArgs,
    },
}

#[derive(Subcommand)]
enum CacheCommand {
    /// List the archives in the cache.
    #[command(visible_alias = "list")]
    Ls,
    /// Remove all archives from the cache.
    Clear {
        #[command(flatten)]
        dry: DryRunArgs,
    },
}

#[derive(Args)]
struct IdentityArgs {
    /// What to install it as, instead of what is determined from the archive.
    #[arg(long = "as", value_name = "NAME[@VERSION]")]
    name: Option<String>,
    /// Part of the name or a glob pattern (such as `*-zipapp.tar`) of the file
    /// to download from a release. This is remembered for future updates.
    #[arg(long, value_name = "PATTERN")]
    asset: Option<String>,
    /// Interactively pick which asset to download from a release, and confirm a
    /// pattern for future updates.
    #[arg(long, conflicts_with = "asset")]
    pick: bool,
    /// Release tag or glob pattern (such as `cli-v*`) to pick a release from a
    /// repository. This is remembered for future updates.
    #[arg(long, value_name = "PATTERN")]
    release: Option<String>,
    /// Interactively pick which release to install from a repository, and
    /// confirm a tag pattern for future updates.
    #[arg(long, conflicts_with = "release")]
    pick_release: bool,
    /// Include prereleases when picking a release with `--release` or
    /// `--pick-release`.
    #[arg(long)]
    pre: bool,
    /// Install what is for another platform than this one, such as `windows`
    /// or `aarch64-linux`.
    ///
    /// Programs for Windows are run through Wine or Proton. This is remembered
    /// for when the same thing is updated or installed again.
    #[arg(long, value_name = "PLATFORM", value_parser = platform)]
    platform: Option<Platform>,
    #[command(flatten)]
    menu: MenuArgs,
}

fn platform(text: &str) -> Result<Platform, &'static str> {
    identify::parse_platform(text)
        .ok_or("expected an operating system, an architecture or both, like x86_64-windows")
}

impl IdentityArgs {
    fn options(&self, force: bool) -> Result<Options> {
        let (name, version) = match &self.name {
            Some(spec) => {
                let (name, version) = app::parse_spec(spec)?;
                (Some(name), version)
            }
            None => (None, None),
        };

        Ok(Options {
            name,
            version,
            asset: self.asset.clone(),
            pick: self.pick,
            release: self.release.clone(),
            pick_release: self.pick_release,
            prereleases: self.pre,
            platform: self.platform,
            desktop: self.menu.desktop(),
            force,
            ..Options::default()
        })
    }
}

/// Run a command. What it returns is whether everything went well, with
/// anything that did not having been written.
pub async fn run(opts: Opts, system: &System, scope: &Scope) -> Result<bool> {
    let env = &system.env;
    let config = Config::load(&system.fs, &env.config_file()?)?;
    let dirs = Dirs::new(env, &config)?;

    if let Command::SelfUpdate { force } = opts.command {
        let (fs, scope) = (system.fs.clone(), scope.clone());
        run_blocking(move || crate::self_update::run(&fs, &scope, &dirs, force)).await?;
        return Ok(true);
    }

    match &opts.command {
        // Only the database knows where these are.
        Command::Path { uri } if Address::parse(uri).is_some() => {}
        Command::Path { uri } => {
            let mut path = resolve(&dirs, uri)?.into_os_string();
            path.push("\n");
            scope.print(Data::new(path.as_bytes()));
            return Ok(true);
        }
        Command::Paths => {
            let rows = dirs.uris().map(|(uri, path)| {
                let path = match path {
                    Some(path) => path.display().to_string(),
                    None => String::from("could not be determined, is HOME set?"),
                };

                [Cell::from(uri.to_string()), Cell::from(path)]
            });

            print_table(scope, Table::new().column("uri").column("path"), rows);
            return Ok(true);
        }
        _ => {}
    }

    let dry = opts.command.dry_run();
    let telling = Telling {
        quiet: opts.quiet,
        dry_run: dry.is_some(),
    };

    let result = async {
        let app = App::new(config, dirs, ui::out_theme(scope), system, telling, scope).await?;
        let app = Arc::new(app);
        let recommend = opts.command.recommend();
        // It is as large as the largest command, which is too much for the stack.
        let ok = Box::pin(run_command(opts.command, app.clone(), system, scope)).await?;
        Ok(Box::pin(app.settle_capabilities(scope, env, recommend)).await? && ok)
    }
    .await;

    if let Some(text) = dry {
        scope.note(text);
    }

    result
}

async fn run_command(
    command: Command,
    app: Arc<App>,
    system: &System,
    scope: &Scope,
) -> Result<bool> {
    let (fs, env) = (&*system.fs, &system.env);

    match command {
        Command::Install {
            sources,
            identity,
            stow,
            no_stow,
            entries,
            current,
            missing,
            force,
            dry: _,
        } => {
            let nothing = stow && entries.is_empty();

            let options = Options {
                ask: true,
                stow: (stow || no_stow).then_some(stow),
                entries: entries.iter().map(|text| Wanted::parse(text)).collect(),
                current,
                allow_missing: missing.allow_missing,
                ..identity.options(force)?
            };

            if options.name.is_some() && sources.len() > 1 {
                fail!(Message::SingleSource { option: "--as" });
            }

            if !options.entries.is_empty() && sources.len() > 1 {
                fail!(Message::SingleSource { option: "--entry" });
            }

            if (options.pick || options.pick_release) && sources.len() > 1 {
                fail!(Message::SingleSource {
                    option: "--pick and --pick-release"
                });
            }

            let sources = sources
                .into_iter()
                .map(|text| {
                    let source = Source::parse(&text, fs, env)?;
                    Ok((text, source))
                })
                .collect::<Result<Vec<_>>>()?;

            let _lock = app.lock(scope).await?;
            let results = app.install(scope, sources, options).await?;
            let any = results.iter().any(Option::is_some);
            let ok = results.iter().all(Option::is_some);

            if any && !nothing {
                check_path(scope, &app, system);
            }

            Ok(ok)
        }
        Command::Inspect { source, identity } => {
            let options = identity.options(false)?;
            let _lock = app.lock(scope).await?;
            let text = app.inspect(scope, &source, env, &options).await?;
            scope.print(Data::new(text));
            Ok(true)
        }
        Command::Pick {
            target,
            pattern,
            reset,
            dry: _,
        } => {
            if is_source(&target) {
                if reset || pattern.is_some() {
                    fail!(Message::PatternForSource {
                        target,
                        command: "asset"
                    });
                }

                let source = Source::parse(&target, fs, env)?;
                if !matches!(source, Source::Github { .. }) {
                    fail!(Message::ExpectedRepository);
                }

                let options = Options {
                    ask: true,
                    pick: true,
                    bare: true,
                    ..Options::default()
                };

                let _lock = app.lock(scope).await?;
                let results = app.install(scope, vec![(target, source)], options).await?;
                let any = results.iter().any(Option::is_some);
                let ok = results.iter().all(Option::is_some);

                if any {
                    check_path(scope, &app, system);
                }

                return Ok(ok);
            }

            let _lock = app.lock(scope).await?;
            app.set_asset(scope, &target, pattern, reset).await?;
            Ok(true)
        }
        Command::Release {
            target,
            pattern,
            pre,
            reset,
            dry: _,
        } => {
            if is_source(&target) {
                if reset || pattern.is_some() {
                    fail!(Message::PatternForSource {
                        target,
                        command: "release"
                    });
                }

                let source = Source::parse(&target, fs, env)?;
                if !matches!(source, Source::Github { .. }) {
                    fail!(Message::ExpectedRepository);
                }

                let options = Options {
                    ask: true,
                    pick_release: true,
                    prereleases: pre,
                    bare: true,
                    ..Options::default()
                };

                let _lock = app.lock(scope).await?;
                let results = app.install(scope, vec![(target, source)], options).await?;
                let any = results.iter().any(Option::is_some);
                let ok = results.iter().all(Option::is_some);

                if any {
                    check_path(scope, &app, system);
                }

                return Ok(ok);
            }

            let _lock = app.lock(scope).await?;
            app.set_release(scope, &target, pattern, pre, reset).await?;
            Ok(true)
        }
        Command::Classify {
            package,
            path,
            class,
            priority,
            reset,
            force,
            dry: _,
        } => {
            let _lock = app.lock(scope).await?;

            if class.is_none() && !reset {
                let text = app.classes_at(scope, &package, &path).await?;
                scope.print(Data::new(text));
                return Ok(true);
            }

            app.classify(scope, &package, &path, class, priority, force)
                .await?;
            Ok(true)
        }
        Command::Ls => {
            let installs = app.db.installs().await?;

            let rows = installs.iter().map(|i| {
                let source = match &i.repo {
                    Some(repo) => format!("github.com/{repo}"),
                    None => crate::source::describe(&i.url),
                };

                let active = if i.active { "*" } else { "" };
                [active, &i.name, &i.version, &source].map(Cell::from)
            });

            let table = Table::new()
                .column("")
                .column("name")
                .column("version")
                .column("source");
            print_table(scope, table, rows);
            Ok(true)
        }
        Command::Info { packages } => {
            let installs = select(&app, &packages).await?;
            let text = info::describe(&app, scope, env, &installs).await?;
            scope.print(Data::new(text));
            Ok(true)
        }
        Command::Use {
            package,
            missing,
            force,
            dry: _,
        } => {
            let _lock = app.lock(scope).await?;
            app.activate(scope, &package, force, &missing.allow_missing)
                .await?;
            Ok(true)
        }
        Command::Rename {
            package,
            name,
            force,
            dry: _,
        } => {
            let _lock = app.lock(scope).await?;
            app.rename(scope, &package, &name, force).await?;
            Ok(true)
        }
        Command::Entry { command } => match command {
            EntryCommand::Add {
                package,
                path,
                name,
                choices,
                force,
                dry: _,
            } => {
                let _lock = app.lock(scope).await?;
                let (choices, icon) = choices.choices(&app, system, &package, true).await?;

                let options = AddOptions {
                    name,
                    choices,
                    icon,
                    force,
                };

                app.add_entrypoint(scope, env, &package, path.as_deref(), options)
                    .await?;
                check_path(scope, &app, system);
                Ok(true)
            }
            EntryCommand::Edit {
                name,
                new_name,
                path,
                choices,
                no_wine,
                no_prefix,
                unset_env,
                no_env,
                reset,
                force,
                dry: _,
            } => {
                let _lock = app.lock(scope).await?;
                let package = app.entry_package(&name).await?;
                let (choices, icon) = choices.choices(&app, system, &package, false).await?;

                let options = EditOptions {
                    reset,
                    name: new_name,
                    path,
                    choices,
                    no_wine,
                    no_prefix,
                    unset_env,
                    no_env,
                    icon,
                    force,
                };

                if options.is_empty() {
                    fail!(Message::NothingToEdit { name });
                }

                // Several commands do this, which is too much for the stack.
                Box::pin(app.edit_entrypoint(scope, env, &package, &name, options)).await?;
                Ok(true)
            }
            EntryCommand::Info { name } => {
                let text = info::describe_entry(&app, scope, env, &name).await?;
                scope.print(Data::new(text));
                Ok(true)
            }
            EntryCommand::Ls { package } => {
                let listed = app.list_entrypoints(scope, package.as_deref()).await?;
                let any = !listed.is_empty();

                let rows = listed.into_iter().map(|entry| {
                    [
                        Cell::from(entry.name),
                        Cell::from(entry.package),
                        Cell::from(entry.version.unwrap_or_else(|| String::from("-"))),
                        Cell::from(entry.kind.map_or("-", Kind::as_str)),
                        Cell::from(entry.origin.as_str()),
                        Cell::from(entry.path.unwrap_or_else(|| String::from("-"))),
                    ]
                });

                let table = Table::new()
                    .column("name")
                    .column("package")
                    .column("version")
                    .column("kind")
                    .column("origin")
                    .column("path");
                print_table(scope, table, rows);

                if any {
                    hint!(
                        scope,
                        "use `stuva entry info <name>` to see how to change one of them"
                    );
                }

                Ok(true)
            }
            EntryCommand::Rename {
                name,
                new_name,
                force,
                dry: _,
            } => {
                let _lock = app.lock(scope).await?;
                let package = app.entry_package(&name).await?;

                let options = EditOptions {
                    name: Some(new_name),
                    force,
                    ..EditOptions::default()
                };

                // Several commands do this, which is too much for the stack.
                Box::pin(app.edit_entrypoint(scope, env, &package, &name, options)).await?;
                Ok(true)
            }
            EntryCommand::Rm { name, .. } => {
                let _lock = app.lock(scope).await?;
                let package = app.entry_package(&name).await?;
                app.remove_entrypoint(scope, &package, &name).await?;
                Ok(true)
            }
        },
        Command::Files { command } => {
            let (package, mut paths, decision, extra) = match command {
                // Nothing has to be locked while the user is deciding.
                FilesCommand::Edit {
                    package,
                    interactive,
                    extra,
                    ..
                } => {
                    let (name, decided) = if interactive {
                        app.ask_files(scope, &package, extra).await?
                    } else {
                        app.edit_files(scope, env, &package, extra).await?
                    };

                    if decided.is_empty() {
                        return Ok(true);
                    }

                    let _lock = app.lock(scope).await?;
                    app.decide(scope, &name, &decided).await?;
                    return Ok(true);
                }
                FilesCommand::Keep {
                    package,
                    paths,
                    extra,
                    ..
                } => (package, paths, Some(Decision::Keep), extra),
                FilesCommand::Ignore {
                    package,
                    paths,
                    extra,
                    ..
                } => (package, paths, Some(Decision::Ignore), extra),
                FilesCommand::Forget { package, paths, .. } => (package, paths, None, false),
                FilesCommand::Info { package, paths } => {
                    let text = info::files(&app, &package, &paths).await?;
                    scope.print(Data::new(text));
                    return Ok(true);
                }
                FilesCommand::Ls { packages } => {
                    let installs = select(&app, &packages).await?;
                    let differing = app.differing(scope, installs).await?;
                    let any = !differing.is_empty();

                    let rows = differing.into_iter().map(|d| {
                        let decision = d.difference.decision;
                        [
                            Cell::from(d.package),
                            Cell::from(d.version),
                            Cell::from(decision.map_or("undecided", Decision::as_str)),
                            Cell::from(d.difference.change.as_str()),
                            Cell::from(d.difference.path),
                        ]
                    });

                    let table = Table::new()
                        .column("package")
                        .column("version")
                        .column("decision")
                        .column("change")
                        .column("path");
                    print_table(scope, table, rows);

                    if any {
                        hint!(
                            scope,
                            "use `stuva files edit <package>` or `stuva files keep|ignore|forget <package> <path>` to change what is decided"
                        );
                    }

                    return Ok(true);
                }
            };

            if paths.is_empty() && !extra {
                let verb = match decision {
                    Some(Decision::Keep) => "keep",
                    _ => "ignore",
                };

                app.which_files(scope, &package, verb).await?;
            }

            let _lock = app.lock(scope).await?;

            if extra {
                paths.extend(app.extra(scope, &package).await?);
            }

            if paths.is_empty() {
                app.done(
                    scope,
                    format!("There is nothing extra in {package} that is undecided"),
                );
                return Ok(true);
            }

            let decided = paths.into_iter().map(|path| (path, decision));
            app.decide(scope, &package, &decided.collect::<Vec<_>>())
                .await?;
            Ok(true)
        }
        Command::Rm {
            packages, force, ..
        } => {
            let _lock = app.lock(scope).await?;
            let mut installs = select(&app, &packages).await?;
            installs.sort_by(|a, b| a.name.cmp(&b.name));
            let mut results = Vec::new();

            for removed in installs.chunk_by(|a, b| a.name == b.name) {
                results.extend(app.remove(scope, removed, force).await);

                let Some(active) = removed.iter().find(|i| i.active) else {
                    continue;
                };

                let left = app.db.installs_of(&active.name).await?;

                if !left.iter().any(|i| i.active)
                    && let Some(other) = left
                        .iter()
                        .rfind(|i| !removed.iter().any(|other| other.id == i.id))
                {
                    let Install { name, version, .. } = other;
                    app.done(scope, format!("{name} {version} is still installed"));
                    hint!(scope, "use `stuva use {name}@{version}` to run it again");
                }
            }

            Ok(finish(scope, results))
        }
        Command::Prune {
            packages, force, ..
        } => {
            for spec in &packages {
                if let (name, Some(version)) = app::parse_spec(spec)? {
                    fail!(Message::PruneVersion {
                        name: name.to_owned(),
                        version: version.to_owned()
                    });
                }
            }

            let _lock = app.lock(scope).await?;
            let installs = select(&app, &packages).await?;
            let pruned = app.prune(scope, installs, force).await;

            if !pruned.cached.files.is_empty() {
                app.tell_swept(scope, &pruned.cached);
            }

            if pruned.installs > 0 || pruned.cached.size > 0 {
                app.done(scope, pruned.freed());
            } else if pruned.errors.is_empty() {
                app.done(scope, "There is nothing to remove");
            }

            Ok(finish(scope, pruned.errors.into_iter().map(Err).collect()))
        }
        Command::Verify { packages, .. } => {
            let installs = select(&app, &packages).await?;
            let (results, errors) = app.verify(scope, installs).await?;

            let mut ok = true;
            let mut out = String::new();
            let mut changed = BTreeSet::new();

            for result in results {
                let Some(verified) = result else {
                    ok = false;
                    continue;
                };

                let install = &verified.install;
                let clean = verified.changes.is_empty() && verified.links.is_empty();
                let state = if clean { "ok" } else { "changed" };
                out.push_str(&format!("{} {}: {state}\n", install.name, install.version));

                if !verified.changes.is_empty() {
                    changed.insert(install.name.clone());
                }

                for (path, change) in &verified.changes {
                    out.push_str(&format!("  {:<9}{}\n", change.as_str(), sanitize(path)));
                }

                for (what, path) in &verified.links {
                    out.push_str(&format!("  {what:<9}{}\n", sanitize(path)));
                }

                for (what, groups) in [("kept", &verified.kept), ("ignored", &verified.ignored)] {
                    for group in groups {
                        let group = group.describe();
                        out.push_str(&format!("  {what:<9}{}\n", sanitize(&group)));
                    }
                }

                ok &= clean;
            }

            scope.print(Data::new(out));

            let name = match changed.len() {
                0 => None,
                1 => changed.first().map(String::as_str),
                _ => Some("<package>"),
            };

            if let Some(name) = name {
                hint!(
                    scope,
                    "use `stuva files edit {name}` to choose what to keep or ignore out of what has changed"
                );
            }

            Ok(finish(scope, errors.into_iter().map(Err).collect()) && ok)
        }
        Command::Outdated { packages, pre } => {
            let installs = select(&app, &packages).await?;
            let results = app.outdated(scope, installs, pre).await;
            let ok = results.iter().all(Option::is_some);
            let updates = results.into_iter().flatten().collect::<Vec<_>>();

            let rows = updates.iter().map(|update| {
                [
                    &update.install.name,
                    &update.install.version,
                    &update.version,
                ]
                .map(|cell| Cell::from(cell.as_str()))
            });

            let table = Table::new()
                .column("name")
                .column("installed")
                .column("latest");
            print_table(scope, table, rows);
            Ok(ok)
        }
        Command::Update {
            packages,
            pre,
            missing,
            dry: _,
        } => {
            let _lock = app.lock(scope).await?;
            let installs = select(&app, &packages).await?;
            let results = app.outdated(scope, installs, pre).await;
            let ok = results.iter().all(Option::is_some);
            let updates = results.into_iter().flatten().collect::<Vec<_>>();

            if updates.is_empty() && ok {
                app.done(scope, "Everything is up to date");
                return Ok(true);
            }

            let results = app.update(scope, updates, &missing.allow_missing).await;
            Ok(ok && results.iter().all(Option::is_some))
        }
        Command::Origin {
            package,
            source,
            asset,
            ..
        } => {
            let source = Source::parse(&source, &app.fs, env)?;
            let Source::Github {
                repo,
                tag,
                asset: from_url,
            } = source
            else {
                fail!(Message::BadSource {
                    text: String::from("update origins must be GitHub repositories")
                });
            };
            let _lock = app.lock(scope).await?;
            let installs = app.find(&package).await?;
            app.db
                .set_origin(installs, repo, tag, asset.or(from_url))
                .await?;
            app.done(scope, format!("Set update origin for {package}"));
            Ok(true)
        }
        Command::Wine { command } => match command {
            WineCommand::Install { version, .. } => {
                let _lock = app.lock(scope).await?;
                let source = Source::Github {
                    repo: String::from("GloriousEggroll/proton-ge-custom"),
                    tag: version,
                    asset: None,
                };
                let options = Options {
                    name: Some(String::from("stuva-proton")),
                    asset: Some(String::from("*.tar.gz")),
                    stow: Some(true),
                    ..Options::default()
                };
                let results = app
                    .install(scope, vec![(String::from("proton"), source)], options)
                    .await?;
                if results.iter().any(Option::is_none) {
                    return Ok(false);
                }
                app.add_wine(
                    scope,
                    env,
                    &app.dirs.current("stuva-proton").join("proton"),
                    Some(String::from("managed-proton")),
                )
                .await?;
                Ok(true)
            }
            WineCommand::Update { .. } => {
                let _lock = app.lock(scope).await?;
                let installs = app.find("stuva-proton").await?;
                let updates = app.outdated(scope, installs, false).await;
                let ok = updates.iter().all(Option::is_some);
                let updates = updates.into_iter().flatten().collect::<Vec<_>>();

                if updates.is_empty() && ok {
                    app.done(scope, "Everything is up to date");
                    return Ok(true);
                }

                let results = app.update(scope, updates, &[]).await;
                Ok(ok && results.iter().all(Option::is_some))
            }
            WineCommand::Ls => {
                let wines = app.wines(env).await?;

                let rows = wines.list.iter().map(|wine| {
                    let state = match wine.origin {
                        _ if wine.missing => "missing",
                        Origin::Found => "found",
                        Origin::Chosen => "chosen",
                        Origin::Added => "added",
                    };

                    [
                        Cell::from(if wine.default { "*" } else { "" }),
                        Cell::from(wine.name.as_str()),
                        Cell::from(wine.kind.as_str()),
                        Cell::from(state),
                        Cell::from(wine.path.display().to_string()),
                    ]
                });

                let table = Table::new()
                    .column("")
                    .column("name")
                    .column("kind")
                    .column("state")
                    .column("path");
                print_table(scope, table, rows);
                tell_default(scope, &wines);
                Ok(true)
            }
            WineCommand::Add { path, name, .. } => {
                let _lock = app.lock(scope).await?;
                app.add_wine(scope, env, &path, name).await?;
                Ok(true)
            }
            WineCommand::Rm { name, .. } => {
                let _lock = app.lock(scope).await?;
                app.remove_wine(scope, env, &name).await?;
                Ok(true)
            }
            WineCommand::Default {
                name: None,
                reset: false,
                ..
            } => {
                let used = app.used(env, vec![None]).await?;

                match used.first().filter(|used| used.default) {
                    Some(used) => scope.print(Data::new(format!("{}\n", used.describe()))),
                    None => {
                        scope.note(
                            "Nothing has been chosen, so the first one that is found is used",
                        );
                        hint!(scope, "use `stuva wine default {RUNNERS}` to choose one");
                    }
                }

                Ok(true)
            }
            WineCommand::Default { name, .. } => {
                let _lock = app.lock(scope).await?;
                app.set_default_wine(scope, env, name).await?;
                Ok(true)
            }
        },
        Command::Cache { command } => match command {
            CacheCommand::Ls => {
                let archives = app.db.archives().await?;

                let rows = archives.iter().map(|a| {
                    [
                        Cell::bytes(u64::try_from(a.size).unwrap_or_default()),
                        Cell::from(a.name.as_str()),
                        Cell::from(crate::source::describe(&a.url)),
                    ]
                });

                let table = Table::new().number("size").column("name").column("url");
                print_table(scope, table, rows);
                Ok(true)
            }
            CacheCommand::Clear { .. } => {
                let _lock = app.lock(scope).await?;
                let swept = app.clear_cache().await?;
                app.tell_swept(scope, &swept);
                Ok(true)
            }
        },
        Command::Login { with_token, status } => {
            if status {
                let text = app.login_status(scope).await?;
                scope.print(Data::new(text));
            } else {
                app.login(scope, env, with_token).await?;
            }
            Ok(true)
        }
        Command::Logout => {
            app.logout(scope, env).await?;
            Ok(true)
        }
        Command::Asset { command } => Box::pin(run_asset(command, &app, env, scope)).await,
        Command::Recipe { command } => Box::pin(run_recipe(command, &app, env, scope)).await,
        Command::Path { uri } if Address::parse(&uri).is_some() => {
            let asset = app.asset(&uri).await?;
            let mut path = app.dirs.asset(&asset).into_os_string();
            path.push("\n");
            scope.print(Data::new(path.as_bytes()));
            Ok(true)
        }
        Command::Config => {
            list_config(&app, env, scope).await?;
            Ok(true)
        }
        Command::Path { .. } | Command::Paths | Command::SelfUpdate { .. } => Ok(true),
    }
}

/// List every setting of stuva as a whole, and where its value is from.
async fn list_config(app: &App, env: &Env, scope: &Scope) -> Result<()> {
    let mut rows = Vec::new();

    for (key, value) in app.config.settings() {
        let (value, from) = match key.as_str() {
            "bin_dir" => {
                let from = env.base("XDG_BIN_HOME").map(|_| "XDG_BIN_HOME");
                (Json::from(app.dirs.bin.display().to_string()), from)
            }
            _ => (value, None),
        };

        let from = from.unwrap_or(match app.config.written.contains(&key) {
            true => "file",
            false => "default",
        });

        rows.push([key, value.to_string(), from.to_owned()]);
    }

    for (key, chosen) in app.db.config_rows().await? {
        let variable = match key.as_str() {
            "wine" => env.var(VARIABLE),
            _ => None,
        };

        let (value, from) = match (variable, chosen) {
            (Some(value), _) => (Json::from(value.to_string_lossy()).to_string(), VARIABLE),
            (None, Some(value)) => (value, "chosen"),
            (None, None) => (String::from("-"), "default"),
        };

        rows.push([key, value, from.to_owned()]);
    }

    let table = Table::new().column("key").column("value").column("from");
    print_table(
        scope,
        table,
        rows.into_iter().map(|row| row.map(Cell::from)),
    );

    scope.note(format_args!(
        "The configuration file is {}",
        env.config_file()?.display()
    ));
    Ok(())
}

/// Run one of the commands for what the user has added.
async fn run_asset(command: AssetCommand, app: &App, env: &Env, scope: &Scope) -> Result<bool> {
    match command {
        AssetCommand::Add { path, name, .. } => {
            let _lock = app.lock(scope).await?;
            app.add_asset(scope, env, &path, name).await?;
            Ok(true)
        }
        AssetCommand::Edit {
            asset, name, path, ..
        } => {
            let _lock = app.lock(scope).await?;
            app.edit_asset(scope, env, &asset, name, path.as_deref())
                .await?;
            Ok(true)
        }
        AssetCommand::Info { asset } => {
            let text = info::describe_asset(app, &asset).await?;
            scope.print(Data::new(text));
            Ok(true)
        }
        AssetCommand::Ls { package } => {
            let assets = app.assets(package.as_deref()).await?;

            let rows = assets.iter().map(|described| {
                [
                    Cell::from(described.asset.to_string()),
                    Cell::from(info::asset_type(described)),
                    Cell::from(
                        info::asset_users(described).unwrap_or_else(|| String::from("not used")),
                    ),
                ]
            });

            let table = Table::new()
                .column("asset")
                .column("type")
                .column("used by");
            print_table(scope, table, rows);

            if assets.is_empty() {
                app.done(scope, "There are no assets");
                hint!(scope, "use `stuva asset add <path>` to add one");
            }

            Ok(true)
        }
        AssetCommand::Rm { asset, force, .. } => {
            let _lock = app.lock(scope).await?;
            app.remove_asset(scope, &asset, force).await?;
            Ok(true)
        }
        AssetCommand::Other(args) => fail!(Message::NoAssetCommand {
            command: args.first().cloned().unwrap_or_default()
        }),
    }
}

/// Run one of the commands for recipes.
async fn run_recipe(command: RecipeCommand, app: &App, env: &Env, scope: &Scope) -> Result<bool> {
    match command {
        RecipeCommand::Ls => {
            let recipes = app.recipes().await?;

            let rows = recipes.iter().map(|recipe| {
                [
                    Cell::from(recipe.name.as_str()),
                    Cell::from(recipe.summary()),
                    Cell::from(recipe.description.clone().unwrap_or_default()),
                ]
            });

            let table = Table::new()
                .column("name")
                .column("state")
                .column("description");
            print_table(scope, table, rows);
            scope.print(Data::new(info::recipe_problems(&recipes)));
        }
        RecipeCommand::Show { name } => {
            let text = info::describe_recipe(app.recipes().await?.get(&name)?, app.out_theme)?;
            scope.print(Data::new(text));
        }
        // Nothing has to be locked while it is being edited.
        RecipeCommand::Edit { name, from, .. } => {
            app.edit_recipe(scope, env, &name, from.as_deref()).await?;
        }
        RecipeCommand::Rm { name, .. } => {
            let _lock = app.lock(scope).await?;
            app.remove_recipe(scope, &name).await?;
        }
        RecipeCommand::Enable { name, .. } => {
            let _lock = app.lock(scope).await?;
            app.toggle_recipe(scope, &name, true).await?;
        }
        RecipeCommand::Disable { name, .. } => {
            let _lock = app.lock(scope).await?;
            app.toggle_recipe(scope, &name, false).await?;
        }
    }

    Ok(true)
}

/// The path of a URI that the user has given, which is not one already.
fn resolve(dirs: &Dirs, text: &str) -> Result<PathBuf> {
    let uri = Uri::new(text);

    if !uri.is_absolute() {
        return dirs.resolve(&uri);
    }

    let uri = dirs.uri(Path::new(text))?;

    if uri.is_absolute() {
        fail!(Message::PathNotUri {
            text: text.to_owned()
        });
    }

    fail!(Message::PathWithUri {
        text: text.to_owned(),
        uri
    });
}

/// Tell what decides which Wine or Proton is used, and how to use another one.
fn tell_default(scope: &Scope, wines: &Wines) {
    let used = wines.list.iter().find(|wine| wine.default);

    match (&wines.variable, used) {
        (Some(value), None) => drop(scope.warning(format_args!(
            "{VARIABLE} is set to {}, which was not found, so programs for Windows can't be run",
            value.display()
        ))),
        (Some(value), Some(used)) => scope.note(format_args!(
            "{} is used since {VARIABLE} is set to {}",
            used.name,
            value.display()
        )),
        (None, used) => {
            match (&wines.configured, used) {
                (Some(_), Some(used)) if !used.missing => scope.note(format_args!(
                    "{} is used since it is the default",
                    used.name
                )),
                (Some(_), _) => drop(scope.warning(
                    "The default can't be found, so programs for Windows can't be run unless another one is chosen for them",
                )),
                (None, _) => {}
            }

            let other = wines.list.iter().find(|w| !w.default && !w.missing);

            if let Some(other) = other {
                hint!(
                    scope,
                    "use `stuva wine default {}` to run everything that nothing is chosen for with another one",
                    argument(&other.name)
                );
                hint!(
                    scope,
                    "run something with another one by using `stuva entry edit <name> --wine {}`",
                    argument(&other.name)
                );
            } else if used.is_none() {
                scope.note("There is no Wine in your PATH nor any Proton in Steam");
                hint!(
                    scope,
                    "use `stuva wine add` for one which is somewhere else"
                );
            }
        }
    }
}

/// Warn if what is exposed can't be found.
fn check_path(scope: &Scope, app: &App, system: &System) {
    if !app.dirs.bin_in_path(&system.env, &app.fs) {
        scope.warning(format_args!(
            "{} is not in your PATH, so what is installed can't be run by its name",
            app.dirs.bin.display()
        ));
    }
}

/// Find what is installed, which is all of it if there is nothing to look for.
async fn select(app: &App, specs: &[String]) -> Result<Vec<Install>> {
    if specs.is_empty() {
        return app.db.installs().await;
    }

    let mut out = Vec::<Install>::new();

    for spec in specs {
        for install in app.find(spec).await? {
            if !out.iter().any(|other| other.id == install.id) {
                out.push(install);
            }
        }
    }

    Ok(out)
}

/// Show the errors there are, which do not end the run.
fn finish(scope: &Scope, results: Vec<Result<()>>) -> bool {
    let mut ok = true;

    for error in results.into_iter().filter_map(Result::err) {
        tell::error(scope, &error);
        ok = false;
    }

    ok
}

/// Print a table of `rows`, unless there are none.
fn print_table<const N: usize>(
    scope: &Scope,
    mut table: Table,
    rows: impl IntoIterator<Item = [Cell; N]>,
) {
    let mut any = false;

    for row in rows {
        table.row(row);
        any = true;
    }

    if any {
        scope.print(table);
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::Opts;

    #[test]
    fn command_line() {
        let cmd = Opts::command();
        cmd.clone().debug_assert();

        // `ls` and `rm` are the primary names, with `list` and `remove` as aliases.
        for (path, primary, alias) in [
            (&[][..], "ls", "list"),
            (&[], "rm", "remove"),
            (&["files"], "ls", "list"),
            (&["entry"], "ls", "list"),
            (&["entry"], "rm", "remove"),
            (&["wine"], "ls", "list"),
            (&["wine"], "rm", "remove"),
            (&["cache"], "ls", "list"),
        ] {
            let mut sub = &cmd;
            for part in path {
                sub = sub.find_subcommand(part).unwrap();
            }

            let found = sub.find_subcommand(primary).unwrap();
            assert_eq!(found.get_name(), primary);
            assert!(found.get_visible_aliases().any(|a| a == alias));
        }
    }
}
