//! Working out which project, version and platform an archive is for.

use std::ops::Range;

use crate::archive::{Archive, Metadata};
use crate::platform::{Arch, Platform, Word};
use crate::version::{is_numbered_prerelease, is_prerelease_word};

/// Words which describe the packaging rather than the project.
const NOISE: &[&str] = &[
    "bin", "binary", "dist", "portable", "prebuilt", "release", "static", "stable",
];

/// Words for which build of the project it is, rather than which project.
const CHANNELS: &[&str] = &["canary", "daily", "git", "latest", "nightly", "snapshot"];

/// What could be read out of the name of an archive or a directory.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Parsed {
    pub name: Option<String>,
    pub version: Option<String>,
    pub platform: Platform,
    /// Words which are neither, such as `baseline` or `debug`. They tell
    /// variants of the same release apart.
    pub extra: Vec<String>,
}

impl Parsed {
    /// Leave only what the project is called in the name, without a version
    /// that comes first or which build it is, like in `1.2-tool` and
    /// `tool-nightly`.
    ///
    /// Those tell assets of a release apart, so it is not done for them.
    fn without_channel(mut self) -> Self {
        let Some(name) = self.name.take() else {
            return self;
        };

        let tokens = tokenize(&name);
        let mut start = 0;

        if let Some(version) = version_at(&tokens, 0, false)
            && version.variant.is_none()
            && let Some(next) = tokens.get(version.tokens)
        {
            start = next.start;
            self.version.get_or_insert(version.text);
        }

        // What it is called comes before that.
        let end = tokens
            .iter()
            .filter(|token| token.start > start)
            .find(|token| is_channel(token.text))
            .map_or(name.len(), |token| token.start);

        self.name = name.get(start..end).map(str::to_owned);
        self
    }
}

/// Words for a later release of the same version, if they are numbered.
const REVISIONS: &[&str] = &[
    "b", "build", "fix", "hotfix", "p", "patch", "post", "r", "rev", "revision", "sp", "update",
];

/// Test if a word is that of a channel, which can have more after a dot like
/// `git.20261201`.
fn is_channel(word: &str) -> bool {
    let word = word.split_once('.').map_or(word, |(first, _)| first);
    CHANNELS.iter().any(|c| word.eq_ignore_ascii_case(c))
}

/// Parse the name of a file, or `None` if it is not one that can be installed.
pub fn parse_file(name: &str) -> Option<(Parsed, Archive)> {
    let (stem, archive) = Archive::split_name(name)?;
    let mut parsed = parse(stem);

    if let Some(os) = archive.package_os() {
        parsed.platform.os = parsed.platform.os.or(Some(os));
        parsed.extra.pop_if(|word| is_any_arch(word));
    }

    // The release of the package, with the distribution after it: `1.fc43`.
    if archive == Archive::Rpm
        && let Some(first) = parsed.extra.first_mut()
    {
        *first = first
            .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.')
            .to_owned();

        parsed.extra.retain(|word| !word.is_empty());
    }

    // Those for several architectures can have all of them in their name.
    if archive == Archive::MsixBundle && has_several_arches(stem) {
        parsed.platform.arch = None;
    }

    Some((parsed, archive))
}

fn has_several_arches(stem: &str) -> bool {
    let mut arches =
        tokenize(stem)
            .into_iter()
            .filter_map(|token| match platform_word(token.text)? {
                Word::Arch(arch) | Word::Both(_, arch) => Some(arch),
                _ => None,
            });

    arches
        .next()
        .is_some_and(|first| arches.any(|arch| arch != first))
}

/// Test if a word is what packages for any architecture have in place of one.
pub(crate) fn is_any_arch(word: &str) -> bool {
    ["all", "noarch", "neutral"]
        .iter()
        .any(|any| word.eq_ignore_ascii_case(any))
}

/// The tag of a release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag<'a> {
    /// What comes before the version, such as `jq-` or `v`.
    pub prefix: &'a str,
    /// The version, or the whole tag if there is none in it.
    pub version: String,
    /// Whether there is a version in the tag.
    pub versioned: bool,
}

impl<'a> Tag<'a> {
    /// Parse a tag, like `v1.2.3`, `jq-1.7.1`, `2026-05-04` or `nightly`.
    pub fn parse(tag: &'a str) -> Self {
        // What comes last is the version if there are several, like the name of
        // a project in `v8/v1.2.3`.
        let ends = tag
            .rmatch_indices(['/', '@'])
            .map(|(at, _)| at + 1)
            .chain([0]);

        let mut end = tag.len();

        for start in ends {
            let found = tag
                .get(start..end)
                .and_then(|part| Self::parse_part(tag, start, part));

            if let Some(found) = found {
                return found;
            }

            end = start.saturating_sub(1);
        }

        Self {
            prefix: tag,
            version: tag.to_owned(),
            versioned: false,
        }
    }

    /// Parse the `part` of a tag which starts at `offset` in it.
    fn parse_part(tag: &'a str, offset: usize, part: &str) -> Option<Self> {
        let tokens = tokenize(part);

        for (i, token) in tokens.iter().enumerate() {
            let Some(mut version) = version_at(&tokens, i, true) else {
                continue;
            };

            extend_tag(&mut version, &tokens, i);

            // The first number can be stuck to the name, like in `GE-Proton9-20`.
            let glued = i
                .checked_sub(1)
                .filter(|_| token.text.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|before| tokens.get(before))
                .filter(|before| platform_word(before.text).is_none())
                .and_then(|before| {
                    let name = before.text.trim_end_matches(|c: char| c.is_ascii_digit());
                    let number = before.text.get(name.len()..)?;
                    let is_glued =
                        !number.is_empty() && name.bytes().all(|b| b.is_ascii_alphabetic());
                    is_glued.then_some((before.start + name.len(), number))
                });

            if let Some((start, number)) = glued {
                return Some(Self {
                    prefix: tag.get(..offset + start).unwrap_or_default(),
                    version: format!("{number}-{}", version.text),
                    versioned: true,
                });
            }

            // `v` is a part of the prefix, so that `foo-v1` and `foo-1` are
            // told apart from `foov1`, but not from each other.
            let prefix = tag.get(..offset + token.start).unwrap_or_default();

            return Some(Self {
                prefix,
                version: version.text,
                versioned: true,
            });
        }

        None
    }
}

/// Parse the stem of a file name, which is the name without the extension of
/// the archive.
pub fn parse(stem: &str) -> Parsed {
    let tokens = match split_arch(stem) {
        Some((rest, arch)) => {
            let mut tokens = tokenize(rest);
            tokens.push(arch);
            tokens
        }
        None => tokenize(stem),
    };

    let target = target(&tokens);

    let platform_at = |i: usize| {
        let token = tokens.get(i).filter(|_| !target.contains(&i))?;
        platform_word(token.text)
    };

    // Such as archives of source code, which might only be named after a tag.
    if let Some(version) = parse_version_only(stem) {
        return Parsed {
            version: Some(version),
            platform: Platform::from_words((0..tokens.len()).filter_map(platform_at)),
            ..Parsed::default()
        };
    }

    let mut parsed = Parsed::default();

    let version = (1..tokens.len())
        .filter(|&i| !is_level(&tokens, i))
        .find_map(|i| Some((i, version_at(&tokens, i, false)?)))
        // Plain numbers are weaker, since they might just as well be a part of
        // the name or the version of the operating system.
        .or_else(|| {
            (1..tokens.len())
                .rev()
                .filter(|&i| platform_at(i).is_none() && platform_at(i - 1).is_none_or(is_arch))
                .filter(|&i| !is_level(&tokens, i))
                .find_map(|i| Some((i, version_at(&tokens, i, true)?)))
        });

    let mut consumed = 0..0;
    let mut variant = None;
    let mut glued = None;
    let mut words = Vec::new();

    if let Some((at, version)) = version {
        parsed.version = Some(version.text);
        consumed = at..at + version.tokens;
        variant = version.variant.map(|n| at + n);
    } else if let Some((name, version, platform)) = tokens.first().and_then(|t| split_glued(t.text))
    {
        // A name directly followed by its version, like `go1.23.4`.
        parsed.version = Some(version.to_owned());

        words.extend(platform);
        glued = Some(name);
    }

    let mut name_end = None;
    let mut name_over = glued.is_some();

    for (i, token) in tokens.iter().enumerate() {
        if consumed.contains(&i) && variant != Some(i) {
            name_over = true;
            continue;
        }

        if i == 0
            && let Some(name) = glued
        {
            parsed.name = Some(name.to_owned());
            continue;
        }

        if let Some(word) = platform_at(i) {
            words.push(word);
            name_over = true;
            continue;
        }

        if !name_over {
            name_end = Some(token.start + token.text.len());
        } else if !NOISE.contains(&token.text.to_ascii_lowercase().as_str())
            // The first level is what every processor has.
            && !(token.text == "v1" && is_level(&tokens, i))
        {
            parsed.extra.push(token.text.to_owned());
        }
    }

    if let Some(end) = name_end {
        parsed.name = stem.get(..end).map(str::to_owned);
    }

    parsed.platform = Platform::from_words(words);
    parsed
}

/// Find what a compiler makes programs for, like `arm-none-eabi`, if there is
/// something else which tells what it runs on. Nothing that stuva installs runs
/// without an operating system, but on its own it still tells what it is for.
fn target(tokens: &[Token<'_>]) -> Range<usize> {
    let is = |i: usize, words: &[&str]| {
        tokens
            .get(i)
            .is_some_and(|token| words.iter().any(|w| token.text.eq_ignore_ascii_case(w)))
    };

    let word = |i: usize| tokens.get(i).and_then(|token| platform_word(token.text));

    let found = (0..tokens.len()).find_map(|start| {
        word(start).filter(|word| matches!(word, Word::Arch(..)))?;
        let vendor = usize::from(is(start + 1, &["none", "unknown"]));
        let end = start + 1 + vendor;
        is(end, &["elf", "eabi", "eabihf"]).then_some(start..end + 1)
    });

    let runs_on = |i: usize| {
        matches!(
            word(i),
            Some(Word::Os(..) | Word::Arch(..) | Word::Both(..))
        )
    };

    found
        .filter(|target| (0..tokens.len()).any(|i| !target.contains(&i) && runs_on(i)))
        .unwrap_or_default()
}

/// Parse a platform, like `windows` or `x86_64-linux-musl`. `None` if there is
/// anything else in it.
pub fn parse_platform(text: &str) -> Option<Platform> {
    let words = tokenize(text)
        .into_iter()
        .map(|token| Word::parse(token.text))
        .collect::<Option<Vec<_>>>()?;

    let platform = Platform::from_words(words);
    (!platform.is_empty()).then_some(platform)
}

/// Parse a segment of a URL which is nothing but a version, like the one in
/// `https://example.com/v1.2.3/tool.tar.gz`.
pub fn parse_version_only(segment: &str) -> Option<String> {
    let tokens = tokenize(segment);
    let version = version_at(&tokens, 0, false)?;
    (version.tokens == tokens.len()).then_some(version.text)
}

const METADATA: &str = "the metadata of the package";

/// Names which are used for lack of a better one.
const GENERIC: &[&str] = &[
    "app", "archive", "artifact", "bin", "binaries", "binary", "build", "bundle", "dist",
    "download", "latest", "nightly", "out", "output", "package", "release", "releases", "stable",
];

/// What installers are called when their name does not say what they install.
const INSTALLERS: &[&str] = &["install", "installer", "setup"];

/// Something that was found out, and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub value: String,
    pub from: &'static str,
}

/// What an archive has to be identified by.
#[derive(Debug, Default, Clone)]
pub struct Evidence<'a> {
    /// The name and version given by the user.
    pub given: (Option<&'a str>, Option<&'a str>),
    /// What the archive is called.
    pub file: &'a str,
    /// The directory which everything in the archive is in.
    pub root: Option<&'a str>,
    /// The repository that it is from.
    pub repo: Option<&'a str>,
    /// The tag of the release that it is a part of.
    pub tag: Option<&'a str>,
    /// Segments of the URLs it was downloaded from, other than its name.
    pub segments: &'a [String],
    /// What it says about itself, if it is a package.
    pub package: Option<&'a Metadata>,
}

/// Which project an archive is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub name: Option<Found>,
    pub version: Option<Found>,
    pub platform: Platform,
    /// Whether this is a package, in which case it is certain which platform it
    /// is for.
    pub is_package: bool,
}

impl Identity {
    /// The platform that a package is for.
    pub fn package(&self) -> Option<Platform> {
        self.is_package.then_some(self.platform)
    }

    pub fn determine(e: &Evidence<'_>) -> Self {
        let stem = Archive::split_name(e.file).map_or(e.file, |(stem, _)| stem);
        let file = parse(stem).without_channel();
        let root = e.root.map(parse).unwrap_or_default().without_channel();
        let tag = e.tag.map(Tag::parse);

        let found = |value: Option<String>, from| {
            Some(Found {
                value: value?,
                from,
            })
        };

        let name =
            |name: Option<&str>| clean_name(name?).filter(|name| !GENERIC.contains(&name.as_str()));

        let repo = e.repo.and_then(|repo| repo.rsplit('/').next());

        // What is for Windows tends to have a title or the name of the
        // publisher in it, rather than what it is usually called.
        let (proper, title) = match e.package {
            Some(package) if package.format.is_rooted() => (clean_name(&package.name), None),
            Some(package) => (None, title_name(&package.name)),
            None => (None, None),
        };

        let file_name = name(file.name.as_deref())
            .filter(|name| e.package.is_none() || !INSTALLERS.contains(&name.as_str()));

        let name = found(e.given.0.and_then(clean_name), "as given")
            .or_else(|| found(proper, METADATA))
            .or_else(|| found(file_name, "the name of the archive"))
            .or_else(|| found(title, METADATA))
            .or_else(|| found(name(root.name.as_deref()), "the directory in the archive"))
            .or_else(|| found(repo.and_then(clean_name), "the name of the repository"));

        let version = |version: Option<&str>| clean(version?);

        let segment = || {
            e.segments
                .iter()
                .rev()
                .find_map(|segment| parse_version_only(segment))
        };

        let tagged = |versioned: bool| {
            tag.as_ref()
                .filter(|tag| tag.versioned == versioned)
                .map(|tag| tag.version.as_str())
        };

        let version = found(version(e.given.1), "as given")
            .or_else(|| found(version(tagged(true)), "the tag of the release"))
            .or_else(|| {
                let package = e.package.and_then(|package| package.version.as_deref());
                found(version(package), METADATA)
            })
            .or_else(|| found(version(file.version.as_deref()), "the name of the archive"))
            .or_else(|| {
                found(
                    version(root.version.as_deref()),
                    "the directory in the archive",
                )
            })
            .or_else(|| found(version(segment().as_deref()), "the URL"))
            .or_else(|| found(version(tagged(false)), "the tag of the release"));

        let platform = match e.package {
            Some(package) => Platform {
                os: package.format.package_os(),
                arch: package_arch(&package.architecture),
                libc: None,
            },
            None if file.platform.is_empty() => root.platform,
            None => file.platform,
        };

        Self {
            name,
            version,
            platform,
            is_package: e.package.is_some(),
        }
    }
}

/// The name in something like `Tool 1.2 (x64)`.
fn title_name(title: &str) -> Option<String> {
    parse(title)
        .name
        .and_then(|name| clean_name(&name))
        .or_else(|| clean_name(title))
}

/// The architecture that a package is for, or `None` if that is any or one that
/// is not known.
pub(crate) fn package_arch(text: &str) -> Option<Arch> {
    let text = text.to_ascii_lowercase();

    match Word::parse(&text) {
        Some(Word::Arch(arch)) => return Some(arch),
        Some(..) => return None,
        None => {}
    }

    match text.as_str() {
        "intel" => Some(Arch::X86),
        _ if text.starts_with("x86_64_v") => Some(Arch::X86_64),
        // Such as `armel` and `armv7hl`.
        _ if text.starts_with("arm") => Some(Arch::Other("arm")),
        _ => None,
    }
}

/// Turn something into a name which can be used as a directory, or `None` if
/// there is nothing left of it.
pub fn clean(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());

    for c in text.chars() {
        match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '_' | '+' | '-' => out.push(c),
            _ if out.ends_with('-') => {}
            _ => out.push('-'),
        }
    }

    let out = out.trim_matches(['-', '.']);
    (!out.is_empty() && out.len() <= 128).then(|| out.to_owned())
}

/// Names of projects are not told apart by case, nor are they on all file
/// systems.
pub fn clean_name(text: &str) -> Option<String> {
    Some(clean(text)?.to_ascii_lowercase())
}

#[derive(Debug, Clone, Copy)]
struct Token<'a> {
    start: usize,
    text: &'a str,
}

struct Version {
    text: String,
    tokens: usize,
    /// Which of the tokens is a variant rather than a part of the version, like
    /// the `linux` in `1.0-linux-rc.1`.
    variant: Option<usize>,
}

/// Split on separators, while keeping `x86_64` and `x86-64` in one piece.
fn tokenize(s: &str) -> Vec<Token<'_>> {
    let mut out = Vec::<Token<'_>>::new();
    let mut start = 0;

    for text in s.split(['-', '_', ' ']) {
        let token = Token { start, text };
        start += text.len() + 1;

        if text.is_empty() {
            continue;
        }

        if let Some(last) = out.last_mut()
            && last.text.eq_ignore_ascii_case("x86")
            && (text == "64" || text.starts_with("64."))
            && let Some(joined) = s.get(last.start..token.start + text.len())
        {
            last.text = joined;
            continue;
        }

        out.push(token);
    }

    out
}

/// Split off the architecture which comes after the version and a dot in the
/// name of an rpm, like `tool-1.0-1.x86_64`.
fn split_arch(stem: &str) -> Option<(&str, Token<'_>)> {
    let (rest, text) = stem.rsplit_once('.')?;
    let (_, version) = rest.rsplit_once(['-', '_'])?;

    if !version.starts_with(|c: char| c.is_ascii_digit())
        || !(is_any_arch(text) || matches!(Word::parse(text), Some(Word::Arch(..))))
    {
        return None;
    }

    let start = rest.len() + 1;
    Some((rest, Token { start, text }))
}

fn is_arch(word: Word) -> bool {
    matches!(
        word,
        Word::Arch(..) | Word::Both(..) | Word::Libc(..) | Word::Filler
    )
}

/// Parse a word naming a platform, including those with something after a dot
/// such as the version of glibc in `gnu.2.17`.
fn platform_word(text: &str) -> Option<Word> {
    if let Some(word) = Word::parse(text) {
        return Some(word);
    }

    let (first, _) = text.split_once('.')?;
    Word::parse(first)
}

/// Parse the version starting at the given token. Unless `plain` is set it has
/// to look the part, by containing dots, being prefixed with a `v` or being a
/// date.
fn version_at(tokens: &[Token<'_>], at: usize, plain: bool) -> Option<Version> {
    let token = tokens.get(at)?;

    if let Some(date) = date_at(tokens, at) {
        return Some(date);
    }

    if platform_word(token.text).is_some() {
        return None;
    }

    let (number, prefixed) = match token.text.strip_prefix(['v', 'V']) {
        Some(rest) => (rest, true),
        None => (token.text, false),
    };

    let number = number_prefix(number)?;

    if !plain && !prefixed && !number.contains('.') {
        return None;
    }

    let mut version = Version {
        text: number.to_owned(),
        tokens: 1,
        variant: None,
    };

    extend(&mut version, tokens, at);
    Some(version)
}

/// Include pre-releases and revisions which come after a version.
fn extend(version: &mut Version, tokens: &[Token<'_>], at: usize) {
    let word = |i: usize| tokens.get(at + version.tokens + i).map(|token| token.text);

    // Pre-releases of a variant, like `1.0-linux-rc.1`. The variant is kept,
    // since that is how the project writes its version.
    if let (Some(variant), Some(pre)) = (word(0), word(1))
        && variant.starts_with(|c: char| c.is_ascii_alphabetic())
        && !is_prerelease_word(variant)
        && !platform_word(variant).is_some_and(is_arch)
        && is_numbered_prerelease(pre, word(2))
    {
        version.text.push_str(&format!("-{variant}-{pre}"));
        version.variant = Some(version.tokens);
        version.tokens += 2;
    }

    while let Some(token) = tokens.get(at + version.tokens) {
        let revision = token.text.len() <= 3 && token.text.bytes().all(|b| b.is_ascii_digit());

        if !revision && !is_prerelease_word(token.text) {
            break;
        }

        version.text.push('-');
        version.text.push_str(token.text);
        version.tokens += 1;
    }
}

/// Include what tells releases of the same version apart, like `hotfix.1`,
/// `build-5`, `20240102` or the `1.2` in `14.2.1-1.2`. Other words might just as well be variants, or
/// something else which is released along with it.
fn extend_tag(version: &mut Version, tokens: &[Token<'_>], at: usize) {
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());

    while let Some(token) = tokens.get(at + version.tokens) {
        let word = token
            .text
            .trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');

        let next = tokens.get(at + version.tokens + 1);
        let is_numbered = word.len() < token.text.len() || next.is_some_and(|n| is_number(n.text));

        let is_revision = is_numbered
            && platform_word(token.text).is_none()
            && REVISIONS.iter().any(|r| r.eq_ignore_ascii_case(word));

        let is_numbers = token.text.split('.').all(is_number);

        if !is_revision && !is_numbers && !is_prerelease_word(token.text) {
            break;
        }

        version.text.push('-');
        version.text.push_str(token.text);
        version.tokens += 1;
    }
}

/// Test if a token is the level of an architecture, like in `x86_64-v3`.
fn is_level(tokens: &[Token<'_>], at: usize) -> bool {
    let is_x86_64 = |token: &Token<'_>| {
        matches!(
            platform_word(token.text),
            Some(Word::Arch(Arch::X86_64) | Word::Both(_, Arch::X86_64))
        )
    };

    tokens
        .get(at)
        .is_some_and(|token| matches!(token.text, "v1" | "v2" | "v3" | "v4"))
        && at
            .checked_sub(1)
            .and_then(|at| tokens.get(at))
            .is_some_and(is_x86_64)
}

/// Parse a date, like `2026-05-04`.
fn date_at(tokens: &[Token<'_>], at: usize) -> Option<Version> {
    let number = |i: usize, len: usize| {
        let text = tokens.get(at + i)?.text;
        let text = if i == 0 {
            text.strip_prefix('v').unwrap_or(text)
        } else {
            text
        };
        (text.len() == len)
            .then(|| text.parse::<u32>().ok())
            .flatten()
    };

    let (year, month, day) = (number(0, 4)?, number(1, 2)?, number(2, 2)?);

    if !(1970..=2999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    let mut version = Version {
        text: format!("{year:04}-{month:02}-{day:02}"),
        tokens: 3,
        variant: None,
    };

    extend(&mut version, tokens, at);
    Some(version)
}

/// The part of a token which is a version, with a platform stuck to its end
/// removed. `None` if it is not a version.
fn number_prefix(text: &str) -> Option<&str> {
    if !text.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }

    let mut end = text.len();

    for (at, _) in text.match_indices('.') {
        if let Some((_, rest)) = text.split_at_checked(at + 1)
            && platform_word(rest).is_some()
        {
            end = at;
            break;
        }
    }

    let version = text.get(..end)?;

    let digits = version
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(version.len());

    let suffix = version.get(digits..)?;

    // `7zip` and `3proxy` are names, while `1.1.1w` and `1.0rc1` are versions.
    let valid = suffix.is_empty()
        || suffix.starts_with(['+', '~'])
        || is_prerelease_word(suffix)
        || (version.get(..digits)?.contains('.')
            && suffix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.'));

    valid.then_some(version)
}

/// Split a name and the version it runs into, like `go1.23.4.linux`.
fn split_glued(text: &str) -> Option<(&str, &str, Option<Word>)> {
    let at = text.find(|c: char| c.is_ascii_digit())?;
    let (name, rest) = text.split_at_checked(at)?;
    let version = number_prefix(rest)?;

    if name.is_empty() || !version.contains('.') {
        return None;
    }

    let platform = rest
        .get(version.len()..)
        .and_then(|rest| rest.strip_prefix('.'))
        .and_then(platform_word);

    Some((name, version, platform))
}

#[cfg(test)]
mod tests {
    use super::{Evidence, Identity, Tag, clean, parse, parse_file, parse_version_only};
    use crate::archive::{Archive, Metadata};

    #[test]
    fn identities() {
        let segments = ["download", "0.13.0"].map(String::from);

        for (evidence, name, version) in [
            (
                Evidence {
                    file: "nvim-linux-x86_64.tar.gz",
                    root: Some("nvim-linux-x86_64"),
                    repo: Some("neovim/neovim"),
                    tag: Some("v0.11.0"),
                    ..Evidence::default()
                },
                Some(("nvim", "the name of the archive")),
                Some(("0.11.0", "the tag of the release")),
            ),
            (
                Evidence {
                    file: "linux-amd64.tar.gz",
                    repo: Some("a/Tool"),
                    tag: Some("nightly"),
                    ..Evidence::default()
                },
                Some(("tool", "the name of the repository")),
                Some(("nightly", "the tag of the release")),
            ),
            (
                Evidence {
                    file: "tool.zip",
                    segments: &segments,
                    ..Evidence::default()
                },
                Some(("tool", "the name of the archive")),
                Some(("0.13.0", "the URL")),
            ),
            (
                Evidence {
                    file: "latest",
                    root: Some("tool-1.2"),
                    ..Evidence::default()
                },
                Some(("tool", "the directory in the archive")),
                Some(("1.2", "the directory in the archive")),
            ),
            (
                Evidence {
                    file: "blender-git.20261201.abcdef-linux.x86_64-release.tar.gz",
                    root: Some("blender-5.2.1-linux-x64"),
                    ..Evidence::default()
                },
                Some(("blender", "the name of the archive")),
                Some(("5.2.1", "the directory in the archive")),
            ),
            (
                Evidence {
                    file: "5.2.1-blender-nightly.tar.gz",
                    ..Evidence::default()
                },
                Some(("blender", "the name of the archive")),
                Some(("5.2.1", "the name of the archive")),
            ),
            (
                Evidence {
                    file: "git-lfs-3.6.0.tar.gz",
                    ..Evidence::default()
                },
                Some(("git-lfs", "the name of the archive")),
                Some(("3.6.0", "the name of the archive")),
            ),
            (
                Evidence {
                    file: "v1.2.3.tar.gz",
                    given: (None, Some("2.0")),
                    ..Evidence::default()
                },
                None,
                Some(("2.0", "as given")),
            ),
            (
                Evidence {
                    file: "package.tgz",
                    root: Some("package"),
                    ..Evidence::default()
                },
                None,
                None,
            ),
        ] {
            let found = Identity::determine(&evidence);
            let pair = |f: &Option<super::Found>| f.clone().map(|f| (f.value, f.from));
            let own = |p: Option<(&str, &'static str)>| p.map(|(v, f)| (v.to_owned(), f));
            assert_eq!(pair(&found.name), own(name), "{evidence:?}");
            assert_eq!(pair(&found.version), own(version), "{evidence:?}");
        }
    }

    #[test]
    fn packages() {
        const METADATA: &str = "the metadata of the package";
        const FILE: &str = "the name of the archive";
        const TAG: &str = "the tag of the release";

        for (format, about, file, tag, name, version, platform) in [
            (
                Archive::Deb,
                ("ripgrep", "14.1.0", "amd64"),
                "rg_9_arm64.deb",
                None,
                ("ripgrep", METADATA),
                ("14.1.0", METADATA),
                "x86_64-linux",
            ),
            (
                Archive::Deb,
                ("python3.12", "3.12.1~rc1", "all"),
                "a.deb",
                Some("v3.12.1-rc1"),
                ("python3.12", METADATA),
                ("3.12.1-rc1", TAG),
                "linux",
            ),
            (
                Archive::Rpm,
                ("Tool", "1.0", "noarch"),
                "a.rpm",
                Some("nightly"),
                ("tool", METADATA),
                ("1.0", METADATA),
                "linux",
            ),
            (
                Archive::Rpm,
                ("tool", "1.0", "armv7hl"),
                "a.rpm",
                None,
                ("tool", METADATA),
                ("1.0", METADATA),
                "arm-linux",
            ),
            (
                Archive::Msi,
                ("Hello Tool 1.0 (x64)", "1.0.0", "x64"),
                "hello-1.0-x64.msi",
                None,
                ("hello", FILE),
                ("1.0.0", METADATA),
                "x86_64-windows",
            ),
            (
                Archive::Msi,
                ("Hello Tool 1.0 (x64)", "1.0.0", "Intel"),
                "Setup-1.0.msi",
                None,
                ("hello-tool", METADATA),
                ("1.0.0", METADATA),
                "x86-windows",
            ),
            (
                Archive::Msix,
                ("Publisher.Product", "1.2.3.0", "neutral"),
                "download",
                None,
                ("publisher.product", METADATA),
                ("1.2.3.0", METADATA),
                "windows",
            ),
        ] {
            let package = Metadata {
                format,
                name: about.0.to_owned(),
                version: Some(about.1.to_owned()),
                architecture: about.2.to_owned(),
            };

            let found = Identity::determine(&Evidence {
                file,
                tag,
                package: Some(&package),
                ..Evidence::default()
            });

            let pair = |f: &Option<super::Found>| f.clone().map(|f| (f.value, f.from));
            let own = |(value, from): (&str, &'static str)| Some((value.to_owned(), from));
            assert_eq!(pair(&found.name), own(name), "{package:?}");
            assert_eq!(pair(&found.version), own(version), "{package:?}");
            assert_eq!(found.platform.to_string(), platform, "{package:?}");
            assert_eq!(found.package(), Some(found.platform));
        }
    }

    #[test]
    fn stems() {
        for (stem, name, version, platform, extra) in [
            (
                "ripgrep-14.1.0-x86_64-unknown-linux-musl",
                Some("ripgrep"),
                Some("14.1.0"),
                "x86_64-linux-musl",
                "",
            ),
            (
                "fd-v10.2.0-aarch64-apple-darwin",
                Some("fd"),
                Some("10.2.0"),
                "aarch64-macos",
                "",
            ),
            (
                "node-v22.1.0-linux-x64",
                Some("node"),
                Some("22.1.0"),
                "x86_64-linux",
                "",
            ),
            ("nvim-linux-x86_64", Some("nvim"), None, "x86_64-linux", ""),
            // What a compiler makes programs for is not what it runs on.
            (
                "xpack-arm-none-eabi-gcc-14.2.1-1.1-linux-x64",
                Some("xpack-arm-none-eabi-gcc"),
                Some("14.2.1"),
                "x86_64-linux",
                "1.1",
            ),
            (
                "riscv64-unknown-elf-gcc-13.2.0-aarch64-apple-darwin",
                Some("riscv64-unknown-elf-gcc"),
                Some("13.2.0"),
                "aarch64-macos",
                "",
            ),
            (
                "gcc-13.2.0-x86_64-linux-aarch64-none-elf",
                Some("gcc"),
                Some("13.2.0"),
                "x86_64-linux",
                "aarch64 none elf",
            ),
            // These are for nothing else.
            (
                "tool-1.0-arm-unknown-linux-gnueabihf",
                Some("tool"),
                Some("1.0"),
                "arm-linux",
                "",
            ),
            (
                "tool-1.0-aarch64-linux-android",
                Some("tool"),
                Some("1.0"),
                "aarch64-android",
                "",
            ),
            (
                "firmware-1.0-arm-none-eabi",
                Some("firmware"),
                Some("1.0"),
                "arm",
                "none eabi",
            ),
            (
                "go1.23.4.linux-amd64",
                Some("go"),
                Some("1.23.4"),
                "x86_64-linux",
                "",
            ),
            (
                "hugo_extended_0.140.0_linux-amd64",
                Some("hugo_extended"),
                Some("0.140.0"),
                "x86_64-linux",
                "",
            ),
            (
                "zig-linux-x86_64-0.13.0",
                Some("zig"),
                Some("0.13.0"),
                "x86_64-linux",
                "",
            ),
            (
                "mediavert-2026-11-28-x86_64-linux",
                Some("mediavert"),
                Some("2026-11-28"),
                "x86_64-linux",
                "",
            ),
            (
                "mediavert-2026-11-28-1-x86_64-linux",
                Some("mediavert"),
                Some("2026-11-28-1"),
                "x86_64-linux",
                "",
            ),
            (
                "gh_2.63.2_linux_amd64",
                Some("gh"),
                Some("2.63.2"),
                "x86_64-linux",
                "",
            ),
            (
                "lazygit_0.44.1_Linux_x86_64",
                Some("lazygit"),
                Some("0.44.1"),
                "x86_64-linux",
                "",
            ),
            (
                "bun-linux-x64-baseline",
                Some("bun"),
                None,
                "x86_64-linux",
                "baseline",
            ),
            (
                "apache-maven-3.9.9-bin",
                Some("apache-maven"),
                Some("3.9.9"),
                "unknown",
                "",
            ),
            (
                "sqlite-tools-linux-x64-3470200",
                Some("sqlite-tools"),
                Some("3470200"),
                "x86_64-linux",
                "",
            ),
            ("jq-macos-14-arm64", Some("jq"), None, "aarch64-macos", "14"),
            (
                "tool-1.0.0-rc.1-linux-x86-64",
                Some("tool"),
                Some("1.0.0-rc.1"),
                "x86_64-linux",
                "",
            ),
            (
                "cargo-zigbuild-x86_64-unknown-linux-gnu.2.17",
                Some("cargo-zigbuild"),
                None,
                "x86_64-linux-gnu",
                "",
            ),
            (
                "uv-aarch64-linux-android",
                Some("uv"),
                None,
                "aarch64-android",
                "",
            ),
            (
                "fzf-0.56.3-linux_armv7",
                Some("fzf"),
                Some("0.56.3"),
                "arm-linux",
                "",
            ),
            (
                "larp-v1.3.1-linux-rc.4-linux-FULL",
                Some("larp"),
                Some("1.3.1-linux-rc.4"),
                "linux",
                "FULL",
            ),
            (
                "larp-v1.3.1-amd-rc.4-windows-amd-FULL",
                Some("larp"),
                Some("1.3.1-amd-rc.4"),
                "windows",
                "amd amd FULL",
            ),
            (
                "larp-v1.3.1-linux-linux-FULL",
                Some("larp"),
                Some("1.3.1"),
                "linux",
                "FULL",
            ),
            (
                "tool-1.0-linux-rc-2-x64",
                Some("tool"),
                Some("1.0-linux-rc-2"),
                "x86_64-linux",
                "",
            ),
            (
                "tool-1.0-x86_64-rc1",
                Some("tool"),
                Some("1.0"),
                "x86_64",
                "rc1",
            ),
            // Headers and the like, rather than a pre-release.
            (
                "tool-1.0-linux-dev",
                Some("tool"),
                Some("1.0"),
                "linux",
                "dev",
            ),
            ("v1.0-linux-rc.2", None, Some("1.0-linux-rc.2"), "linux", ""),
            (
                "a-1.0-win32-x64",
                Some("a"),
                Some("1.0"),
                "x86_64-windows",
                "",
            ),
            ("a-win32-arm64", Some("a"), None, "aarch64-windows", ""),
            ("a-1.0-win32", Some("a"), Some("1.0"), "x86-windows", ""),
            ("a-linux-x86_64-v3", Some("a"), None, "x86_64-linux", "v3"),
            ("a_linux_amd64_v1", Some("a"), None, "x86_64-linux", ""),
            ("a-linux-v3", Some("a"), Some("3"), "linux", ""),
            ("linux-amd64", None, None, "x86_64-linux", ""),
            ("i3-4.23", Some("i3"), Some("4.23"), "unknown", ""),
            ("7zip-24.09", Some("7zip"), Some("24.09"), "unknown", ""),
            ("package", Some("package"), None, "unknown", ""),
            (
                "openssl-1.1.1w",
                Some("openssl"),
                Some("1.1.1w"),
                "unknown",
                "",
            ),
            (
                "blender-5.2.1-blahbha",
                Some("blender"),
                Some("5.2.1"),
                "unknown",
                "blahbha",
            ),
            ("", None, None, "unknown", ""),
        ] {
            let p = parse(stem);
            assert_eq!(p.name.as_deref(), name, "name of {stem}");
            assert_eq!(p.version.as_deref(), version, "version of {stem}");
            assert_eq!(p.platform.to_string(), platform, "platform of {stem}");
            assert_eq!(p.extra.join(" "), extra, "extra of {stem}");
        }
    }

    #[test]
    fn files() {
        for (file, name, version, platform, extra) in [
            (
                "ripgrep_14.1.0-1_amd64.deb",
                "ripgrep",
                "14.1.0-1",
                "x86_64-linux",
                "",
            ),
            (
                "fd-musl_10.2.0_amd64.deb",
                "fd",
                "10.2.0",
                "x86_64-linux-musl",
                "",
            ),
            (
                "tool_1.2.3~rc1-1_all.deb",
                "tool",
                "1.2.3~rc1-1",
                "linux",
                "",
            ),
            (
                "bat-0.24.0-1.aarch64.rpm",
                "bat",
                "0.24.0-1",
                "aarch64-linux",
                "",
            ),
            ("bat-0.24.0.x86_64.rpm", "bat", "0.24.0", "x86_64-linux", ""),
            (
                "bat-0.24.0-1.fc43.x86_64.rpm",
                "bat",
                "0.24.0",
                "x86_64-linux",
                "fc43",
            ),
            ("bat-0.24.0-1.noarch.rpm", "bat", "0.24.0-1", "linux", ""),
            (
                "kubectl-1.31.0-150500.1.1.x86_64.rpm",
                "kubectl",
                "1.31.0",
                "x86_64-linux",
                "",
            ),
            ("a-1.0-1.src.rpm", "a", "1.0", "linux", "src"),
            (
                "PowerShell-7.4.6-win-x64.msi",
                "PowerShell",
                "7.4.6",
                "x86_64-windows",
                "",
            ),
            ("a_1.2.3.0_neutral.msix", "a", "1.2.3.0", "windows", ""),
            ("a-1.0.msixbundle", "a", "1.0", "windows", ""),
            ("a_1.0_arm64_x64.msixbundle", "a", "1.0", "windows", ""),
            ("a_1.0_arm64.appxbundle", "a", "1.0", "aarch64-windows", ""),
            ("a-1.0.tar.gz", "a", "1.0", "unknown", ""),
            ("a-1.0-all.zip", "a", "1.0", "unknown", "all"),
        ] {
            let (p, _) = parse_file(file).unwrap();
            assert_eq!(p.name.as_deref(), Some(name), "name of {file}");
            assert_eq!(p.version.as_deref(), Some(version), "version of {file}");
            assert_eq!(p.platform.to_string(), platform, "platform of {file}");
            assert_eq!(p.extra.join(" "), extra, "extra of {file}");
        }

        assert_eq!(parse_file("a-1.0.txt"), None);
    }

    #[test]
    fn tags() {
        for (tag, prefix, version, versioned) in [
            ("v1.2.3", "", "1.2.3", true),
            ("14.1.0", "", "14.1.0", true),
            ("jq-1.7.1", "jq-", "1.7.1", true),
            ("bun-v1.1.0", "bun-", "1.1.0", true),
            ("2026-11-28", "", "2026-11-28", true),
            ("v2.0.0-rc.1", "", "2.0.0-rc.1", true),
            ("v1.3.1-linux-rc.4", "", "1.3.1-linux-rc.4", true),
            ("v1.2.4-linux", "", "1.2.4", true),
            ("r42", "r42", "r42", false),
            ("20240107", "", "20240107", true),
            ("nightly", "nightly", "nightly", false),
            ("kustomize/v5.4.1", "kustomize/", "5.4.1", true),
            ("@scope/pkg@2.0.0", "@scope/pkg@", "2.0.0", true),
            ("v8/v1.2.3-4", "v8/", "1.2.3-4", true),
            ("v1.2.3/linux", "", "1.2.3", true),
            ("a/b", "a/b", "a/b", false),
            ("GE-Proton9-20", "GE-Proton", "9-20", true),
            ("GE-Proton10-1", "GE-Proton", "10-1", true),
            ("v1.0.0-hotfix.1", "", "1.0.0-hotfix.1", true),
            ("v1.0.0-hotfix-1", "", "1.0.0-hotfix-1", true),
            ("v1.0.0-p1", "", "1.0.0-p1", true),
            ("v1.0.0-next.3", "", "1.0.0-next.3", true),
            ("v1.0.0-20240102", "", "1.0.0-20240102", true),
            // How often it has been packaged.
            ("v14.2.1-1.1", "", "14.2.1-1.1", true),
            ("v14.2.1-1.1.2-rc.1", "", "14.2.1-1.1.2-rc.1", true),
            ("v14.2.1-1.2-linux", "", "14.2.1-1.2", true),
            // Something else which is released along with it.
            ("v1.0.0-ui", "", "1.0.0", true),
            ("v1.0.0-cuda12", "", "1.0.0", true),
        ] {
            let t = Tag::parse(tag);
            assert_eq!(t.prefix, prefix, "{tag}");
            assert_eq!(t.version, version, "{tag}");
            assert_eq!(t.versioned, versioned, "{tag}");
        }
    }

    #[test]
    fn segments() {
        assert_eq!(parse_version_only("v1.2.3").as_deref(), Some("1.2.3"));
        assert_eq!(parse_version_only("0.13.0").as_deref(), Some("0.13.0"));
        assert_eq!(parse_version_only("foo-1.2"), None);
        assert_eq!(parse_version_only("42"), None);
    }

    #[test]
    fn cleaning() {
        assert_eq!(clean("../../etc").as_deref(), Some("etc"));
        assert_eq!(clean("a/b").as_deref(), Some("a-b"));
        assert_eq!(clean(".."), None);
        assert_eq!(clean("ö"), None);
        assert_eq!(clean("1.0+x").as_deref(), Some("1.0+x"));
    }
}
