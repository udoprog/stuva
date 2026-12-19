//! What goes wrong.
//!
//! A [`Message`] says what did, and only that. What can be done about it is up to
//! [`Message::hints`], which is shown separately from it.

use std::error::Error as StdError;
use std::fmt;
use std::io;
use std::iter;
use std::num::TryFromIntError;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::string::FromUtf8Error;

use relative_path::RelativePathBuf;
use reqwest::StatusCode;
use terrarium::{ApplyError, Reason};
use tokio::task::JoinError;

use crate::archive;
use crate::db::{AssetId, InstallId};
use crate::expose::argument;
use crate::platform::Host;
use crate::uri::Uri;

/// What most things return.
pub(crate) type Result<T, E = Error> = core::result::Result<T, E>;

/// Something that went wrong, and what it was caused by.
#[derive(because::Error)]
pub struct Error {
    message: Message,
    source: Option<Box<Source>>,
}

impl Error {
    /// What can be done about it.
    pub(crate) fn hints(&self) -> Vec<String> {
        self.message.hints()
    }
}

impl From<JoinError> for Error {
    fn from(error: JoinError) -> Self {
        Self {
            message: Message::Blocking,
            source: Some(Box::new(Source::from(error))),
        }
    }
}

impl From<archive::Error> for Error {
    fn from(error: archive::Error) -> Self {
        Self {
            message: Message::ReadingArchive,
            source: Some(Box::new(Source::from(error))),
        }
    }
}

impl From<fmt::Error> for Error {
    fn from(error: fmt::Error) -> Self {
        Self {
            message: Message::Formatting,
            source: Some(Box::new(Source::from(error))),
        }
    }
}

/// What can be done about an error, and everything that led to it.
pub(crate) fn hints(error: &Error) -> Vec<String> {
    let error: &(dyn StdError + 'static) = error;

    iter::successors(Some(error), |&error| error.source())
        .filter_map(|cause| cause.downcast_ref::<Error>())
        .flat_map(Error::hints)
        .collect()
}

/// What fanfare is told about stuva's errors, which is where their hints come
/// from.
pub fn errors() -> fanfare::Errors {
    fanfare::Errors::new().on(|error: &Error, report| {
        for hint in error.hints() {
            report.hint(hint);
        }
    })
}

/// What takes the options that a hint tells to use.
#[derive(Debug, Clone)]
pub(crate) enum Command {
    /// The one that was run.
    This,
    /// Another one, since the one that was run does not have them.
    Other(Box<str>),
}

impl Command {
    fn with(&self, options: &str) -> String {
        match self {
            Self::This => options.to_owned(),
            Self::Other(command) => format!("`{command} {options}`"),
        }
    }
}

/// Fail with a [`Message`].
macro_rules! fail {
    ($message:expr $(,)?) => {
        return Err($crate::error::Error::from($message))
    };
}

pub(crate) use fail;

#[derive(Debug, because::Source)]
enum Source {
    Error(Error),
    Io(io::Error),
    Join(JoinError),
    Archive(archive::Error),
    Url(url::ParseError),
    Http(reqwest::Error),
    Toml(toml::de::Error),
    Png(png::DecodingError),
    Xml(roxmltree::Error),
    Json(serde_json::Error),
    Utf8(FromUtf8Error),
    Int(TryFromIntError),
    Pattern(glob::PatternError),
    Database(sqll::Error),
    Pool(sqll::PoolError),
    Apply(ApplyError),
    Reason(Reason),
    Random(getrandom::Error),
    Format(fmt::Error),
    Update(reinstallme::reinstall::Error),
    Fanfare(fanfare::Error),
}

/// Everything an [`Error`] can say.
///
/// This decides how large every [`Result`] is, so what has many fields keeps
/// some of them in a box.
#[derive(because::Message)]
pub(crate) enum Message {
    #[message("installing a directory requires --as NAME@VERSION")]
    DirectoryVersion,
    #[message("reading {path}")]
    Reading { path: PathBuf },
    #[message("creating {path}")]
    Creating { path: PathBuf },
    #[message("writing {path}")]
    Writing { path: PathBuf },
    #[message("saving {path}")]
    Saving { path: PathBuf },
    #[message("removing {path}")]
    Removing { path: PathBuf },
    #[message("replacing {path}")]
    Replacing { path: PathBuf },
    #[message("moving {from} to {to}")]
    Moving { from: PathBuf, to: PathBuf },
    #[message("moving {path} aside")]
    MovingAside { path: PathBuf },
    #[message("moving {path} back")]
    MovingBack { path: PathBuf },
    #[message("copying {from} to {to}")]
    Copying { from: PathBuf, to: PathBuf },
    #[message("comparing {path} to {other}")]
    Comparing { path: PathBuf, other: PathBuf },
    #[message("looking for {path}")]
    LookingFor { path: PathBuf },
    #[message("reading the archive")]
    ReadingArchive,
    #[message("{name} can't be unpacked, {reason}")]
    CantUnpack { name: String, reason: &'static str },
    #[message("unpacking {path}")]
    Unpacking { path: RelativePathBuf },
    #[message("{path} is too large")]
    TooLarge { path: RelativePathBuf },
    #[message("{path} links to {target}, which is not there")]
    LinksToNothing {
        path: RelativePathBuf,
        target: RelativePathBuf,
    },
    #[message("{path} links to something outside of the archive")]
    LinksOutside { path: RelativePathBuf },
    #[message("the archive changed while it was being unpacked")]
    ArchiveChanged,
    #[message("{path} leads to something outside of the install")]
    OutsideInstall { path: RelativePathBuf },
    #[message("an install has a name")]
    NamelessInstall,
    #[message("putting back what was changed in {current} in {install}")]
    PuttingBack { current: PathBuf, install: PathBuf },
    #[message("saving {path} in {dir}")]
    SavingIn { path: PathBuf, dir: PathBuf },
    #[message("there are too many files like {name}")]
    TooManyLike { name: String },
    #[message("keeping {path}")]
    Keeping { path: String },
    #[message("there is a directory at {path}")]
    DirectoryAt { path: PathBuf },
    #[message("{from} has changed since it was moved to {to}, so both are still there")]
    ChangedSinceMoved { from: PathBuf, to: PathBuf },
    #[message("{path} has changed since it was carried over from {from}, so both are still there")]
    ChangedSinceCarried { path: PathBuf, from: PathBuf },
    #[message("{path} is still there, since there is something else at {other}")]
    StillThere { path: PathBuf, other: PathBuf },
    #[message("line {n}: {line}")]
    Line { n: usize, line: String },
    #[message("line {n}: {line}: {path} already is {decision} on another line")]
    DecidedTwice {
        n: usize,
        line: String,
        path: String,
        decision: &'static str,
    },
    #[message("expected keep, ignore or undecided, but got {text}")]
    NotDecision { text: String },
    #[message("there is something wrong with the quotes around the path")]
    BadQuotes,
    #[message("there is something after the path")]
    AfterPath,
    #[message("there is something after {word}")]
    AfterDecision { word: String },
    #[message("there has to be keep, ignore or undecided after {path}")]
    NoDecisionAfter { path: String },
    #[message("{path} has to be a path inside of {name}, relative to it")]
    NotInside { path: String, name: String },
    #[message("working in the background")]
    Blocking,
    #[message("setting up the HTTP client")]
    HttpClient,
    #[message("downloading {url}")]
    Downloading { url: String },
    #[message("downloading {url}: {status}")]
    DownloadStatus { url: String, status: StatusCode },
    #[message("downloading {url}: the connection was closed before everything arrived")]
    DownloadCutOff { url: String },
    #[message("downloading {url}: it is larger than {max}")]
    DownloadTooLarge { url: String, max: String },
    #[message("{url} is not what {by} says it should be, its checksum differs")]
    ChecksumDiffers { url: String, by: String },
    #[message("{name} is too large for the cache")]
    TooLargeForCache { name: String },
    #[message("removing files from the cache")]
    CleaningCache,
    #[message("there is no schema")]
    NoSchema,
    #[message("reading the migration {name}")]
    ReadingMigration { name: String },
    #[message("opening the database {path}")]
    OpeningDatabase { path: PathBuf },
    #[message("copying the database")]
    CopyingDatabase,
    #[message("reading from the database")]
    ReadingDatabase,
    #[message("writing to the database")]
    WritingDatabase,
    #[message("reading what the database has about {owner}")]
    ReadingConfig { owner: String },
    #[message(
        "the database has {owner} with an unknown {key} ({json}), was it written by a newer version of stuva?"
    )]
    UnknownConfig {
        owner: String,
        key: &'static str,
        json: String,
    },
    #[message("reading what is known about the install {id}")]
    ReadingInstall { id: InstallId },
    #[message("reading what has been decided about {name}")]
    ReadingPackage { name: String },
    #[message("reading what was chosen for {owner}")]
    ReadingChoices { owner: String },
    #[message("the database has no path for {owner}")]
    NoEntrypointPath { owner: String },
    #[message("{owner} has an icon which is not an asset ({id})")]
    IconNotAsset { owner: String, id: AssetId },
    #[message("looking for {name}, which has been added")]
    LookingForWine { name: String },
    #[message(
        "the database has the asset {name} of an unknown type ({kind}, {file}), was it written by a newer version of stuva?"
    )]
    UnknownAsset {
        name: String,
        kind: String,
        file: String,
    },
    #[message(
        "the database has a link of an unknown type ({area}, {kind}), was it written by a newer version of stuva?"
    )]
    UnknownLink { area: String, kind: String },
    #[message("adding an asset")]
    AddingAsset,
    #[message("{path} has no parent")]
    NoParent { path: PathBuf },
    #[message("{path} is not valid unicode")]
    NotUnicode { path: PathBuf },
    #[message("{path} is not valid UTF-8")]
    NotUtf8 { path: PathBuf },
    #[message("there is nothing at {path}")]
    NothingThere { path: PathBuf },
    #[message("{path} is not an absolute path")]
    NotAbsolute { path: PathBuf },
    #[message("expected an absolute path, but got {path}")]
    ExpectedAbsolute { path: PathBuf },
    #[message("{path} is not a directory")]
    NotDirectory { path: PathBuf },
    #[message("{path} can't be a directory")]
    BadDirectory { path: PathBuf },
    #[message("{path} is not something that can be run")]
    NotExecutable { path: PathBuf },
    #[message("could not determine your home directory, is HOME set?")]
    NoHome,
    #[message("could not determine your home directory for {uri}, is HOME set?")]
    NoHomeFor { uri: Uri },
    #[message("bin_dir has to be an absolute path or start with ~/, but is {dir}")]
    RelativeBinDir { dir: PathBuf },
    #[message("expected stuva://<what>/<path> where <what> is one of {supported}, but got {uri}")]
    NotUri { uri: Uri, supported: String },
    #[message("there is no `{what}` for {uri} to be in, what is supported is {supported}")]
    UnknownInUri {
        what: String,
        uri: Uri,
        supported: String,
    },
    #[message(
        "{uri} has a component that is empty, `.` or `..`, what is supported is {supported}/<path> with none of those"
    )]
    BadComponentInUri { uri: Uri, supported: Uri },
    #[message("{uri} is incomplete, what is supported is {supported}/<path>")]
    IncompleteUri { uri: Uri, supported: Uri },
    #[message("there are no directories for {uri} to be in")]
    NoDirectories { uri: Uri },
    #[message("{text} is not a valid URL")]
    BadUrl { text: String },
    #[message("{text} is not the path of a file")]
    NotFileUrl { text: String },
    #[message("there is no archive at {text}")]
    NoArchive { text: String },
    #[message(
        "expected a URL, the path of an archive or a GitHub repository like owner/repo, but got {text}"
    )]
    BadSource { text: String },
    #[message("{url} is not the URL of a repository")]
    NotRepository { url: String },
    #[message("reading the icon {path}")]
    ReadingIcon { path: PathBuf },
    #[message("{path} can't be used as an icon")]
    BadIcon { path: PathBuf },
    #[message("there is nowhere to look")]
    NowhereToLook,
    #[message("it is not a program for Windows, so there is no icon {name} in it")]
    IconOfOther { name: String },
    #[message("there are no icons in it")]
    NoIcons,
    #[message("{what}, the ones that it has are {names}")]
    NoSuchIcon { what: String, names: String },
    #[message("it can't be resized")]
    NotResized,
    #[message("it is larger than {max}")]
    LargerThan { max: String },
    #[message("it is {width}x{height}, and the largest that works is {max}x{max}")]
    WiderThan { width: u32, height: u32, max: u32 },
    #[message("there is no image in it which can be used")]
    NoImage,
    #[message("it is not a PNG, SVG or .ico file")]
    NotImage,
    #[message("it is a PNG which is damaged")]
    DamagedPng,
    #[message("it is not a valid SVG")]
    InvalidSvg,
    #[message("it is XML, but not an SVG")]
    NotSvg,
    #[message("{name} can't be used")]
    UnusableWine { name: String },
    #[message(
        "{text} can't be used as a name, which is made up of letters, digits and any of .-_+"
    )]
    BadWineName { text: String },
    #[message("there already is a {name} from {other}, but this one is from {this}")]
    OtherSource {
        name: String,
        other: String,
        this: String,
        command: Command,
    },
    #[message("{name} {version} is already installed from a different archive")]
    OtherArchive {
        name: String,
        version: String,
        command: Command,
    },
    #[message("{name} {version} is already installed from another package in the same bundle")]
    OtherInBundle {
        name: String,
        version: String,
        command: Command,
    },
    #[message("both {a} and {b} would be run by {name}")]
    SameName {
        a: RelativePathBuf,
        b: RelativePathBuf,
        name: String,
    },
    #[message("{repo} has no release marked as latest, but there are:{tags}")]
    NoLatest {
        repo: String,
        tags: String,
        command: Command,
    },
    #[message("{name} has several versions: {versions}")]
    SeveralVersions { name: String, versions: String },
    #[message("these entrypoints would disappear with {name} {version}:{list}")]
    WouldDisappear {
        name: String,
        version: String,
        list: Box<str>,
        options: String,
        command: Command,
    },
    #[message("could not read token interactively")]
    NoToken,
    #[message("picking an asset interactively requires a terminal")]
    PickingAsset { package: String },
    #[message("picking a release interactively requires a terminal")]
    PickingRelease { package: String },
    #[message("{path} is neither kept nor ignored in {name}")]
    NotDecided { path: String, name: String },
    #[message("{name} is in conflict with:\n  {conflicts}", conflicts = .conflicts.join("\n  "))]
    InConflict {
        name: String,
        conflicts: Vec<String>,
        /// What takes `--force`, if that would help.
        replaceable: Option<Command>,
    },
    #[message("no version of {name} is in use, only installed: {versions}")]
    NotInUse { name: String, versions: String },
    #[message("{path} has no name to go by")]
    NoNameToRun {
        path: RelativePathBuf,
        installing: bool,
    },
    #[message("{name} already is an entrypoint of {package}{runs}")]
    AlreadyEntrypoint {
        name: String,
        package: String,
        runs: String,
    },
    #[message("{path} {reason}{programs}")]
    NotRunnable {
        path: RelativePathBuf,
        reason: String,
        programs: String,
        installing: bool,
    },
    #[message("{target} already is an entrypoint of {package}")]
    EntrypointTaken { target: String, package: String },
    #[message("{name} already is an entrypoint of {package}")]
    EntrypointElsewhere {
        name: String,
        package: String,
        option: &'static str,
    },
    #[message("{target} can't be run, since {reason}")]
    NothingToRun {
        target: String,
        reason: String,
        has_kind: bool,
    },
    #[message("{name} {version} has changed since it was installed:{changes}")]
    HasChanged {
        name: String,
        version: Box<str>,
        changes: Box<str>,
        undecided: Option<Box<str>>,
        other: Option<Box<str>>,
        command: Command,
    },
    #[message("{name} can't be the name of a program")]
    BadProgramName { name: String, option: &'static str },
    #[message("{repo} is the repository of several packages: {names}")]
    SeveralPackages { repo: String, names: String },
    #[message("stuva does not know how to install this archive\n\n{description}")]
    UnknownArchive {
        description: String,
        hints: Vec<String>,
        command: Command,
    },
    #[message("{text} can't be the name of an asset")]
    BadAssetName { text: String },
    #[message("there is no asset {text}")]
    NoAsset { text: String },
    #[message("the file has no name to go by")]
    NamelessAsset,
    #[message("{asset} already is something else")]
    OtherAsset { asset: String },
    #[message("{other} already is there")]
    AssetNameTaken { other: String },
    #[message("{asset} is the icon of {names}")]
    AssetInUse { asset: String, names: String },
    #[message("{path} has not been classified in {name}")]
    NotClassified { path: String, name: String },
    #[message("{entry} would be lost with that, since {reason}")]
    WouldLose {
        entry: String,
        reason: String,
        package: String,
    },
    #[message("name what to {verb} in {name}{undecided}")]
    WhichFiles {
        verb: String,
        name: String,
        undecided: String,
    },
    #[message("there is no terminal to ask about {name} in")]
    NoOneToAsk { name: String },
    #[message("there is no terminal to edit {name} in")]
    NoOneToEdit { name: String },
    #[message("{address} belongs to {other}, so {package} can't use it")]
    AssetOfOther {
        address: String,
        other: String,
        package: String,
    },
    #[message("there is nothing at {path} in {name} {version}")]
    NothingAt {
        path: String,
        name: String,
        version: String,
    },
    #[message("there is no terminal to edit {name} in")]
    NoOneToEditRecipe { name: String },
    #[message("{name} is built in and has not been changed")]
    RecipeNotChanged { name: String },
    #[message("{option} for what is run through Wine, while {name} {how} {path}")]
    MaybeWineScript {
        option: &'static str,
        name: String,
        how: String,
        path: RelativePathBuf,
    },
    #[message("--reset and a direct pattern only apply to an installed package")]
    PatternForSource {
        target: String,
        command: &'static str,
    },
    #[message("tell what to change about {name}")]
    NothingToEdit { name: String },
    #[message("prune only takes names")]
    PruneVersion { name: String, version: String },
    #[message("there is no `stuva asset {command}`")]
    NoAssetCommand { command: String },
    #[message("{text} is a path and not a URI")]
    PathNotUri { text: String },
    #[message("GitHub does not allow any more requests for now")]
    RateLimited { signed_in: bool },
    #[message("GitHub rejected the saved token")]
    TokenRejected,
    #[message("GitHub rejected the token in {name}")]
    EnvTokenRejected { name: &'static str },
    #[message("GitHub rejected the token (401 Unauthorized)")]
    NewTokenRejected,
    #[message("GitHub did not return rate limit information")]
    NoRateLimit,
    #[message("requesting {url}")]
    Requesting { url: String },
    #[message("requesting {url}: {status}")]
    RequestStatus { url: String, status: StatusCode },
    #[message("reading the response from {url}")]
    ReadingResponse { url: String },
    #[message("{repo} does not exist")]
    NoRepository { repo: String },
    #[message("{repo} does not exist or has no releases")]
    NoReleases { repo: String },
    #[message("{repo} has no release tagged {tag}")]
    NoTag { repo: String, tag: String },
    #[message("none of the releases in {repo} match {filter:?}{tags}{note}", note = if *.only_prereleases { "\nonly prereleases match" } else { "" })]
    NoReleaseMatches {
        repo: String,
        filter: String,
        tags: String,
        only_prereleases: bool,
    },
    #[message("{text:?} is not a valid asset pattern")]
    BadAssetPattern { text: String },
    #[message("none of the files in {tag} match {filter:?}{files}")]
    NoFileMatches {
        tag: String,
        filter: String,
        files: String,
    },
    #[message("several files in {tag} match {filter:?}{files}")]
    SeveralMatch {
        tag: String,
        filter: String,
        files: String,
        command: Command,
    },
    #[message("several files in {tag} have {filter:?} in their name{files}")]
    SeveralNamed {
        tag: String,
        filter: String,
        files: String,
        command: Command,
    },
    #[message("none of the files in {tag} are a .tar, .tar.gz, .zip, .tar.xz, .tar.zst, .deb, .rpm, .msi, .msix or .msixbundle for {host}{filter}{files}{note}", note = .left_out.as_ref().map_or("", |_| "\nan archive is not updated to a package"))]
    NoFile {
        tag: String,
        host: Box<Host>,
        filter: Box<str>,
        files: Box<str>,
        left_out: Option<Box<str>>,
        for_windows: bool,
        command: Command,
    },
    #[message("several files in {tag} could be the one for {host}{files}")]
    SeveralFiles {
        tag: String,
        host: Box<Host>,
        files: String,
        command: Command,
    },
    #[message("there is no entrypoint called {name}")]
    NoEntrypoint { name: String, of: Option<String> },
    #[message("{name} has been removed from {package}")]
    EntrypointRemoved { name: String, package: String },
    #[message("{name} is not an entrypoint of {package}")]
    NotAnEntrypoint { name: String, package: String },
    #[message("nothing is stored about {paths} in {name} {version}")]
    NothingStored {
        paths: String,
        name: String,
        version: String,
    },
    #[message("there is no recipe called {name}")]
    NoRecipe { name: String },
    #[message("the name of a recipe can only have letters, digits, `-`, `_`, `.` and `+`")]
    BadRecipeName,
    #[message("reading the recipe")]
    ReadingRecipe,
    #[message("`description` has to be a line which tells what the recipe is for")]
    BadRecipeDescription,
    #[message("there has to be a [[files]] which tells what something is")]
    NoRecipeFiles,
    #[message("there is nothing in one of the `match`")]
    EmptyMatch,
    #[message("`shell` and `inside` are only for what is \"completions\"")]
    OnlyForCompletions,
    #[message("`{key}` is only for what is {is:?}")]
    KeyOnlyFor { key: &'static str, is: &'static str },
    #[message("`{key}` is missing for what is {is:?}")]
    KeyMissing { key: &'static str, is: &'static str },
    #[message("{reason}")]
    BadCapabilities { reason: String },
    #[message("{to} is not a directory that others can be shared in")]
    NotShareable { to: RelativePathBuf },
    #[message("there is no pattern")]
    NoPattern,
    #[message("{text:?} is not a pattern")]
    BadPattern { text: String },
    #[message("{text:?} never matches, since it is compared with a name and not a path")]
    PathForName { text: String },
    #[message(
        "{text:?} has to have something other than one {placeholder} in it, which can't be a pattern"
    )]
    BadAssetPlaceholder {
        text: String,
        placeholder: &'static str,
    },
    #[message(
        "{text:?} has to be named after one {placeholder}, with nothing else in it that differs"
    )]
    BadCommandPlaceholder {
        text: String,
        placeholder: &'static str,
    },
    #[message("{text:?} is not how the path of something in an archive is written")]
    NotArchivePath { text: String },
    #[message("there is nothing in the patch")]
    EmptyPatch,
    #[message("expected all lines from the first one, but got {header:?}")]
    PartialPatch { header: String },
    #[message("{line:?} does not belong in the patch")]
    NotInPatch { line: String },
    #[message("there are lines missing from the patch, or too many of them")]
    PatchLines,
    #[message("this stuva was installed by stuva")]
    InstalledByItself,
    #[message("{text} has an unsupported scheme")]
    BadScheme { text: String },
    #[message("there is no Wine or Proton called {name}")]
    NoWine { name: String },
    #[message("{name} does not tell which one it is: {names}")]
    SeveralWines { name: String, names: String },
    #[message("{path} has already been added as {old}")]
    WineAdded { path: PathBuf, old: String },
    #[message("{name} is what {path} is called")]
    WineNameTaken { name: String, path: PathBuf },
    #[message("{name} means whichever is found")]
    ReservedWineName { name: String },
    #[message("{path} is a directory")]
    WineDirectory { path: PathBuf },
    #[message("{path} is in the directory of stuva, where things are removed along with packages")]
    PrefixInside { path: PathBuf, is_new: bool },
    #[message("asking in the terminal")]
    Asking,
    #[message("reading the token")]
    ReadingToken,
    #[message("writing down what to show")]
    Formatting,
    #[message("stopped by Ctrl-C")]
    Interrupted,
    #[message("making the changes")]
    Applying,
    #[message("determining where stuva is")]
    FindingItself,
    #[message("looking for a newer stuva")]
    CheckingItself,
    #[message("updating stuva")]
    UpdatingItself,
    #[message("locking {path}")]
    Locking { path: PathBuf },
    #[message("moving {path}")]
    MovingOne { path: PathBuf },
    #[message("putting back {path}")]
    PuttingBackAt { path: PathBuf },
    #[message("{path} is not in {dir}")]
    NotIn { path: PathBuf, dir: PathBuf },
    #[message("picking the name of a temporary directory")]
    NamingTemporary,
    #[message("running {program}")]
    Running { program: PathBuf },
    #[message("{editor} did not succeed ({status}), so nothing was changed")]
    EditorFailed { editor: PathBuf, status: ExitStatus },
    #[message("nothing was changed, and what you wrote is still in {dir}")]
    StillIn { dir: PathBuf },
    #[message("--priority makes no difference to what is not used as anything")]
    PriorityOfNone,
    #[message("{reason}")]
    NotUsed { reason: String },
    #[message("there only are capabilities on Linux, so {name} can't have any")]
    OnlyOnLinux { name: String },
    #[message("{name} is not a native program, so it can't have any capabilities")]
    NotNative { name: String },
    #[message("expected {expected}, but got {text}")]
    NotAddress {
        expected: &'static str,
        text: String,
    },
    #[message("{text} could be any of {all}")]
    SeveralAssets { text: String, all: String },
    #[message("tell what to change about {text}")]
    NothingToEditAsset { text: String },
    #[message(
        "{name} can't be the name of an asset, which has letters, digits and any of `._+-` in it"
    )]
    BadNewAssetName { name: String },
    #[message("{package} could not be changed along with {asset}")]
    AlongWith { package: String, asset: String },
    #[message("{package} still runs what it did before, since it could not be changed")]
    NotDefaultWine { package: String },
    #[message("could not read what is chosen for stuva")]
    ReadingStuvaConfig,
    #[message("there is no asset or file called {name}")]
    NoAssetOrFile { name: String },
    #[message("{path} is not from stuva, but that is where the version of {name} in use has to be")]
    NotOurs { path: PathBuf, name: String },
    #[message("recovering from switching versions of {name}")]
    Recovering { name: String },
    #[message("correcting what {name} {version} exposes")]
    Correcting { name: String, version: String },
    #[message("{spec} is not installed")]
    NotInstalled { spec: String },
    #[message("{name} {version} is not installed, but {available} is")]
    OtherInstalled {
        name: String,
        version: String,
        available: String,
    },
    #[message("expected <name> or <name>@<version>, but got {spec}")]
    BadSpec { spec: String },
    #[message("this is about every version of {name}")]
    EveryVersion { name: String },
    #[message("no version of {name} is in use, but there are: {versions}")]
    NoneInUse { name: String, versions: String },
    #[message("{text} is already installed, so there is nothing to decide about how to install it")]
    NothingToDecide { text: String },
    #[message(
        "{name} is a script which chooses what to run with on its own, so --wine makes no difference to it while --prefix does"
    )]
    OnlyPrefix { name: String },
    #[message("{option} for what is run through Wine, while {name} {how} {path}")]
    NotThroughWine {
        option: &'static str,
        name: String,
        how: String,
        path: RelativePathBuf,
    },
    #[message("{name} is not something that you have added, but what is at {path}")]
    WineNotAdded { name: String, path: PathBuf },
    #[message("several packages have {name}")]
    SeveralEntrypoints { name: String, packages: Vec<String> },
    #[message("{option} can only be used with a single source")]
    SingleSource { option: &'static str },
    #[message("{option} requires an interactive terminal")]
    NotInteractive { option: &'static str },
    #[message("{what} selection cancelled")]
    Cancelled { what: &'static str },
    #[message("{what} pattern cannot be empty")]
    EmptyPattern { what: &'static str },
    #[message("expected an installed package or a GitHub repository like owner/repo")]
    ExpectedRepository,
    #[message("{text} is a path and not a URI, which would be {uri}")]
    PathWithUri { text: String, uri: Uri },
    #[message("stuva does not know how to install this archive")]
    NotInstallable,
    #[message("{path} is missing from {name} {version}")]
    MissingFile {
        path: RelativePathBuf,
        name: String,
        version: String,
    },
    #[message("{name} {version} is missing from {dir}")]
    MissingInstall {
        name: String,
        version: String,
        dir: PathBuf,
    },
    #[message("{what} is only for Windows, which was declined")]
    WindowsDeclined { what: String },
    #[message("{tag} of {repo} has no {name}")]
    NotInRelease {
        tag: String,
        repo: String,
        name: String,
    },
    #[message("{tag} of {repo} has no assets to pick from")]
    NoAssetsToPick { tag: String, repo: String },
    #[message("{repo} has no releases to pick from")]
    NoReleasesToPick { repo: String },
    #[message("{package} was not installed from GitHub")]
    NotFromGithub { package: String },
    #[message("GitHub has an invalid URL for {name}")]
    BadAssetUrl { name: String },
    #[message("{name} is not what {by} says it should be, GitHub has another checksum of it")]
    GithubDiffers { name: String, by: String },
    #[message("no token was provided")]
    EmptyToken,
    #[message("looking for changes to {name} {version}")]
    LookingForChanges { name: String, version: String },
    #[message("bringing along what is kept from {name} {version}")]
    BringingAlong { name: String, version: String },
    #[message("{text} has to be the path of a file inside of {what}, relative to it")]
    NotFileIn { text: String, what: String },
    #[message("there is no file at {path} in {what}{programs}")]
    NoFileAt {
        path: RelativePathBuf,
        what: String,
        programs: String,
    },
    #[message("tell which file in {what} to run{programs}")]
    WhichFile { what: String, programs: String },
    #[message("{name} is not an entrypoint of {package}, which {available}")]
    OnlyHas {
        name: String,
        package: String,
        available: String,
    },
    #[message("{name} {version} was removed, but not its Wine prefix")]
    PrefixLeft { name: String, version: String },
    #[message(
        "{name} can't be the name of a package, which has letters, digits and any of `._+-` in it"
    )]
    BadPackageName { name: String },
    #[message("{name} already is installed")]
    PackageTaken { name: String },
    #[message("{path} already exists")]
    RenameExists { path: PathBuf },
    #[message(
        "{name} is linked to directly because of --kind link, so it can't set environment variables"
    )]
    EnvOnLink { name: String },
}

impl Message {
    /// What can be done about it, as whole sentences without a full stop. These
    /// are shown as hints, so they do not say that they are.
    fn hints(&self) -> Vec<String> {
        let hint = |text: &str| vec![text.to_owned()];

        match self {
            Self::OtherSource { command, .. } => vec![format!(
                "use {} to install it under another name, or {} if they are the same",
                match command {
                    Command::This => String::from("--as"),
                    Command::Other(..) => command.with("--as <NAME>"),
                },
                command.with("--force")
            )],
            Self::OtherArchive { command, .. } | Self::OtherInBundle { command, .. } => {
                vec![format!("use {} to replace it", command.with("--force"))]
            }
            Self::SameName { .. } => hint("use --entry <name>=<path> to tell them apart"),
            Self::NoLatest { repo, command, .. } => vec![format!(
                "use {} or `stuva release {repo}` to pick one",
                command.with("--release <pattern>")
            )],
            Self::SeveralVersions { name, .. } => {
                vec![format!(
                    "use {}@<version> to tell which one",
                    argument(name)
                )]
            }
            Self::WouldDisappear {
                options, command, ..
            } => vec![format!(
                "use {} to go on without them, and add them again if they are somewhere else",
                command.with(options)
            )],
            Self::NoToken => hint("use `stuva login --with-token` to pipe one"),
            Self::PickingAsset { package } => vec![format!(
                "use `stuva pick {} <pattern>` to give a pattern directly",
                argument(package)
            )],
            Self::PickingRelease { package } => vec![format!(
                "use `stuva release {} <pattern>` to give a pattern directly",
                argument(package)
            )],
            Self::NotDecided { name, .. } => {
                vec![format!("see `stuva info {}` for what is", argument(name))]
            }
            Self::InConflict { replaceable, .. } => {
                let command = replaceable.iter();
                let hints = command.map(|command| {
                    format!("use {} to replace what exists", command.with("--force"))
                });
                hints.collect()
            }
            Self::NotInUse { name, .. } => vec![format!(
                "use one of them first with `stuva use {}@<version>`",
                argument(name)
            )],
            Self::NoNameToRun { path, installing } => vec![match installing {
                true => format!("use --entry <name>={path} to tell what to run it by"),
                false => String::from("use --as to tell what to run it by"),
            }],
            Self::AlreadyEntrypoint { name, .. } => vec![format!(
                "use `stuva entry edit {}` to change it",
                argument(name)
            )],
            Self::NotRunnable { installing, .. } => hint(match installing {
                true => "use `stuva entry add --kind` once it is installed to run it anyway",
                false => "use --kind to tell how to run it anyway",
            }),
            Self::EntrypointTaken { .. } => {
                hint("use --as with another name or change that one first")
            }
            Self::EntrypointElsewhere { option, .. } => vec![match *option {
                "--entry" => String::from("use --entry <name>=<path> to run it by another name"),
                option => format!("use {option} to run it by another name"),
            }],
            Self::NothingToRun { has_kind, .. } => hint(match has_kind {
                true => "use --path to tell what to run instead",
                false => "use --path to tell what to run instead, or --kind how to run it anyway",
            }),
            Self::HasChanged {
                name,
                undecided,
                other,
                command,
                ..
            } => {
                let name = argument(name);
                let mut out = Vec::new();

                if let Some(paths) = undecided {
                    out.push(format!("use `stuva files keep {name}{paths}` to keep what was added or changed in the version that is in use, or `stuva files ignore {name}{paths}` if it does not matter"));
                    out.push(format!(
                        "use `stuva files edit {name}` to choose for each of them"
                    ));
                }

                if let Some(other) = other {
                    out.push(format!(
                        "use `stuva use {name}@{other}` first to move what is kept there"
                    ));
                }

                out.push(format!(
                    "use {} to remove it anyway",
                    command.with("--force")
                ));
                out
            }
            Self::BadProgramName { option, .. } => vec![format!("use {option} with another one")],
            Self::SeveralPackages { .. } => hint("use the name of one of them instead"),
            Self::UnknownArchive { hints, command, .. } => {
                let options = match command {
                    Command::Other(command) if !hints.is_empty() => {
                        Some(format!("these are options of `{command}`"))
                    }
                    _ => None,
                };

                hints.iter().cloned().chain(options).collect()
            }
            Self::BadAssetName { .. } => hint("use that or its URI"),
            Self::NoAsset { .. } => hint("see `stuva asset list` for what there is"),
            Self::NamelessAsset => hint("use --as to tell what to call it"),
            Self::OtherAsset { asset } => vec![format!(
                "use --as with another name or replace it with `stuva asset edit {asset} --path <PATH>`"
            )],
            Self::AssetNameTaken { .. } => hint("use --as with another name"),
            Self::AssetInUse { .. } => hint("use --force to remove it anyway"),
            Self::NotClassified { name, .. } => {
                vec![format!("see `stuva info {}` for what has", argument(name))]
            }
            Self::WouldLose { entry, .. } => vec![format!(
                "remove it first with `stuva entry remove {}`",
                argument(entry)
            )],
            Self::WhichFiles { name, .. } => vec![format!(
                "use --extra for everything that is extra, or `stuva files edit {}` to choose in an editor",
                argument(name)
            )],
            Self::NoOneToAsk { name } => vec![format!(
                "use `stuva files keep|ignore {} <path>` instead",
                argument(name)
            )],
            Self::NoOneToEdit { name } => vec![format!(
                "use `stuva files keep|ignore|forget {} <path>` instead",
                argument(name)
            )],
            Self::AssetOfOther { .. } => {
                hint("add it with `stuva asset add` for every package to be able to")
            }
            Self::NothingAt { name, .. } => vec![format!(
                "see `stuva inspect {}` for what there is",
                argument(name)
            )],
            Self::NoOneToEditRecipe { .. } => hint("use --from with a file instead"),
            Self::RecipeNotChanged { name } => vec![format!(
                "use `stuva recipe disable {}` to not use it",
                argument(name)
            )],
            Self::MaybeWineScript { .. } => {
                hint("use --kind wine-script as well if it runs something through Wine")
            }
            Self::PatternForSource { target, command } => vec![format!(
                "use `stuva install {} --{command} <pattern>` instead",
                argument(target)
            )],
            Self::NothingToEdit { .. } => hint("see `stuva entry edit --help` for what there is"),
            Self::PruneVersion { name, version } => vec![format!(
                "use `stuva remove {}` to remove a specific version",
                argument(&format!("{name}@{version}"))
            )],
            Self::NoAssetCommand { .. } => vec![
                String::from("see `stuva asset --help` for what there is"),
                String::from("use `stuva pick` to pick a file from a release"),
            ],
            Self::PathNotUri { .. } => hint("use `stuva paths` to see what there is"),
            Self::RateLimited { signed_in } => hint(match signed_in {
                true => "try again later",
                false => "try again later, run `stuva login`, or set GITHUB_TOKEN",
            }),
            Self::TokenRejected => {
                hint("run `stuva login` to replace it or `stuva logout` to remove it")
            }
            Self::NoReleaseMatches {
                only_prereleases: true,
                ..
            } => hint("pass --pre or use an exact tag"),
            Self::SeveralMatch { command, .. } | Self::SeveralNamed { command, .. } => {
                let asset = match command {
                    Command::This => String::from("--asset"),
                    Command::Other(..) => command.with("--asset <PATTERN>"),
                };
                vec![format!(
                    "use {asset} or {} to tell which one",
                    command.with("--pick")
                )]
            }
            Self::NoFile {
                left_out,
                for_windows,
                command,
                ..
            } => {
                let package = left_out.as_ref();
                let package = package.map(|name| {
                    let option = format!("--asset {}", argument(name));
                    format!(
                        "use {} to install the package instead",
                        command.with(&option)
                    )
                });

                let windows = for_windows.then(|| {
                    format!(
                        "use {} to install what is for Windows, and run it through Wine",
                        command.with("--platform windows")
                    )
                });

                package.into_iter().chain(windows).collect()
            }
            Self::SeveralFiles { command, .. } => {
                let asset = match command {
                    Command::This => String::from("--asset"),
                    Command::Other(..) => command.with("--asset <PATTERN>"),
                };
                vec![format!("use {asset} to tell which one")]
            }
            Self::NoEntrypoint { of, .. } => vec![match of {
                Some(package) => format!(
                    "see `stuva entry list {}` for what there is",
                    argument(package)
                ),
                None => String::from("see `stuva entry list` for what there is"),
            }],
            Self::EntrypointRemoved { name, .. } => vec![format!(
                "use `stuva entry edit {} --reset` to get it back",
                argument(name)
            )],
            Self::NotAnEntrypoint { package, .. } => vec![format!(
                "see `stuva entry list {}` for what there is",
                argument(package)
            )],
            Self::NothingStored { name, .. } => vec![format!(
                "see `stuva files list {}` for what was added later",
                argument(name)
            )],
            Self::NoRecipe { .. } => hint("see `stuva recipe ls` for what there is"),
            Self::InstalledByItself => hint("use `stuva update stuva` instead"),
            Self::BadScheme { .. } => hint("use https:// instead"),
            Self::NoWine { .. } => hint("see `stuva wine list` for those there are"),
            Self::SeveralWines { .. } => hint("use one of these names instead"),
            Self::WineAdded { old, .. } => vec![format!(
                "use `stuva wine remove {}` first to call it something else",
                argument(old)
            )],
            Self::WineNameTaken { .. } => hint("use --as with another name"),
            Self::ReservedWineName { .. } => hint("use --as with another name"),
            Self::WineDirectory { .. } => hint("use the `wine` or `proton` in it instead"),
            Self::PrefixInside { is_new, .. } => hint(match is_new {
                true => {
                    "use one that is somewhere else, or leave out --prefix for the one that belongs to the package"
                }
                false => {
                    "use one that is somewhere else, or --no-prefix for the one that belongs to the package"
                }
            }),
            Self::NothingToEditAsset { .. } => hint("use --as or --path"),
            Self::NotOurs { .. } | Self::RenameExists { .. } => {
                hint("move it somewhere else first")
            }
            Self::EnvOnLink { .. } => hint("use --kind script, or --reset to let stuva choose"),
            Self::EveryVersion { .. } => hint("leave out which one it is"),
            Self::NoneInUse { name, .. } => vec![format!(
                "use {}@<version> to tell which one to look at",
                argument(name)
            )],
            Self::NothingToDecide { .. } => hint("leave out the options to look at it"),
            Self::SeveralEntrypoints { packages, .. } => {
                let packages = packages.iter().map(|package| {
                    format!(
                        "use --package {} for the one in {package}",
                        argument(package)
                    )
                });
                packages.collect()
            }
            Self::MissingFile { .. } | Self::MissingInstall { .. } => {
                hint("install it again with --force")
            }
            // Most only tell what is wrong.
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use because::Context as _;

    use super::{Error, Message, hints};

    #[test]
    fn hints_of_causes() {
        let inner = || Error::from(Message::NoToken);
        let expected = inner().hints();
        assert_eq!(expected.len(), 1);

        let unusable = || Message::UnusableWine {
            name: String::from("a"),
        };

        let outer = Err::<(), _>(inner()).context(unusable()).unwrap_err();
        assert!(outer.hints().is_empty());
        assert_eq!(hints(&outer), expected);
        assert_eq!(
            format!("{outer:#}"),
            format!("a can't be used: {}", inner())
        );

        let outer = Err::<(), _>(outer).context(Message::Asking).unwrap_err();
        assert_eq!(
            format!("{outer:#}"),
            format!("{}: a can't be used: {}", Message::Asking, inner())
        );
        assert_eq!(hints(&outer), expected);
    }

    #[test]
    fn shows_every_cause() {
        let outer = Err::<(), _>(io::Error::other("c"))
            .context(Message::ReadingToken)
            .context(Message::Asking)
            .unwrap_err();

        assert_eq!(outer.to_string(), Message::Asking.to_string());
        assert_eq!(
            format!("{outer:#}"),
            format!("{}: {}: c", Message::Asking, Message::ReadingToken)
        );
    }
}
