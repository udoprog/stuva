//! Reading releases from GitHub, and picking what to download from them.

use core::cmp::Ordering;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result, bail};
use glob::{MatchOptions, Pattern};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{Client, StatusCode};
use serde::Deserialize;

use crate::archive::Archive;
use crate::db::Sha256;
use crate::fs::Filesystem;
use crate::identify::{self, Parsed, Tag};
use crate::platform::{Host, Libc, Platform};
use crate::system::Env;
use crate::version;

/// The environment variables which might have a token, in order of preference.
const TOKENS: &[&str] = &["GITHUB_TOKEN", "GH_TOKEN"];

/// URL for creating a fine-grained GitHub personal access token with minimal
/// read-only access to public repositories.
pub const TOKEN_URL: &str = "https://github.com/settings/personal-access-tokens/new?name=stuva&description=Read-only+public+releases+for+stuva";

/// Where an active GitHub token came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenSource {
    Env(&'static str),
    File,
}

/// Core REST API rate-limit status returned by GitHub.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimit {
    pub limit: u64,
    pub remaining: u64,
}

#[derive(Deserialize)]
struct RateLimitResponse {
    resources: RateLimitResources,
}

#[derive(Deserialize)]
struct RateLimitResources {
    core: RateLimitCore,
}

#[derive(Deserialize)]
struct RateLimitCore {
    limit: u64,
    remaining: u64,
}

/// Load a saved GitHub token from `path`, returning `None` if the file does not
/// exist or is empty.
pub fn load_token(fs: &dyn Filesystem, path: &Path) -> Option<String> {
    let text = fs.read_to_string(path).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Save a GitHub token to `path` with owner-only (`0o600`) permissions.
pub fn save_token(fs: &dyn Filesystem, path: &Path, token: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs.create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }

    let tmp = path.with_extension("tmp");
    _ = fs.remove_file(&tmp);

    let write = (|| -> std::io::Result<()> {
        let mut file = fs.create_private(&tmp)?;
        file.write_all(token.as_bytes())?;
        file.write_all(b"\n")?;
        file.flush()
    })();

    if let Err(err) = write {
        _ = fs.remove_file(&tmp);
        return Err(err).with_context(|| format!("writing {}", path.display()));
    }

    if let Err(err) = fs.rename(&tmp, path) {
        _ = fs.remove_file(&tmp);
        return Err(err).with_context(|| format!("saving {}", path.display()));
    }

    Ok(())
}

/// Remove the saved GitHub token file, returning whether one existed.
pub fn remove_token(fs: &dyn Filesystem, path: &Path) -> Result<bool> {
    match fs.remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err).with_context(|| format!("removing {}", path.display())),
    }
}

/// Check if an environment variable provides a GitHub token.
pub fn env_token(env: &Env) -> Option<(&'static str, String)> {
    TOKENS.iter().find_map(|&name| {
        let value = env.var(name)?.to_str()?.trim();
        (!value.is_empty()).then(|| (name, value.to_owned()))
    })
}

#[derive(Debug, Clone, Deserialize)]
pub struct Release {
    pub tag_name: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
    /// Only there for what was uploaded since GitHub started calculating it.
    #[serde(default)]
    digest: Option<String>,
}

impl Asset {
    /// The digest of the file, if GitHub knows it.
    pub fn sha256(&self) -> Option<Sha256> {
        let hex = self.digest.as_deref()?.strip_prefix("sha256:")?;
        crate::hex::decode(hex)
    }

    /// Whether it is called something that only a package is.
    pub fn is_package(&self) -> bool {
        Archive::split_name(&self.name).is_some_and(|(_, archive)| archive.is_package())
    }
}

impl Release {
    /// Find an asset by its exact name.
    pub fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|asset| asset.name == name)
    }
}

#[derive(Clone)]
pub struct Github {
    client: Client,
    api: String,
    token: Option<(String, TokenSource)>,
}

impl Github {
    pub fn new(client: Client, api: &str, env: &Env, saved_token: Option<String>) -> Self {
        let token = env_token(env)
            .map(|(name, value)| (value, TokenSource::Env(name)))
            .or_else(|| {
                saved_token
                    .map(|t| t.trim().to_owned())
                    .filter(|t| !t.is_empty())
                    .map(|t| (t, TokenSource::File))
            });

        Self {
            client,
            api: api.trim_end_matches('/').to_owned(),
            token,
        }
    }

    /// Where the currently configured token came from, if any.
    pub fn token_source(&self) -> Option<TokenSource> {
        self.token.as_ref().map(|(_, source)| *source)
    }

    /// Query the core API rate limit, optionally overriding the token to verify
    /// a candidate credential before saving it.
    pub async fn rate_limit(&self, token_override: Option<&str>) -> Result<RateLimit> {
        let auth = match token_override {
            Some(token) => Some((token, None)),
            None => self
                .token
                .as_ref()
                .map(|(token, source)| (token.as_str(), Some(*source))),
        };

        let response: RateLimitResponse = self
            .get_with("rate_limit", auth)
            .await?
            .context("GitHub did not return rate limit information")?;

        Ok(RateLimit {
            limit: response.resources.core.limit,
            remaining: response.resources.core.remaining,
        })
    }

    /// The release which is marked as the latest one.
    pub async fn latest(&self, repo: &str) -> Result<Release> {
        self.get(&format!("repos/{repo}/releases/latest"))
            .await?
            .with_context(|| format!("{repo} does not exist or has no releases"))
    }

    /// The release of a tag.
    pub async fn tagged(&self, repo: &str, tag: &str) -> Result<Release> {
        let encoded = utf8_percent_encode(tag, NON_ALPHANUMERIC);
        self.get(&format!("repos/{repo}/releases/tags/{encoded}"))
            .await?
            .with_context(|| format!("{repo} has no release tagged {tag}"))
    }

    /// The most recent releases.
    pub async fn releases(&self, repo: &str) -> Result<Vec<Release>> {
        self.get(&format!("repos/{repo}/releases?per_page=100"))
            .await?
            .with_context(|| format!("{repo} does not exist"))
    }

    /// Request something, with `None` being that it does not exist.
    async fn get<T>(&self, path: &str) -> Result<Option<T>>
    where
        T: for<'de> Deserialize<'de>,
    {
        let auth = self
            .token
            .as_ref()
            .map(|(token, source)| (token.as_str(), Some(*source)));
        self.get_with(path, auth).await
    }

    async fn get_with<T>(
        &self,
        path: &str,
        auth: Option<(&str, Option<TokenSource>)>,
    ) -> Result<Option<T>>
    where
        T: for<'de> Deserialize<'de>,
    {
        let url = format!("{}/{path}", self.api);
        tracing::debug!("requesting {url}");

        let mut request = self
            .client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");

        if let Some((token, _)) = auth {
            request = request.bearer_auth(token);
        }

        let response = request
            .send()
            .await
            .with_context(|| format!("requesting {url}"))?;

        let status = response.status();

        let limited = response
            .headers()
            .get("x-ratelimit-remaining")
            .is_some_and(|remaining| remaining == "0");

        if limited
            && matches!(
                status,
                StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
            )
        {
            bail!(
                "GitHub does not allow any more requests for now, {}",
                if auth.is_some() {
                    "try again later"
                } else {
                    "try again later, run `stuva login`, or set GITHUB_TOKEN"
                }
            );
        }

        match status {
            StatusCode::NOT_FOUND => return Ok(None),
            StatusCode::UNAUTHORIZED if auth.is_some() => match auth.and_then(|(_, s)| s) {
                Some(TokenSource::Env(name)) => {
                    bail!("GitHub rejected the token in {name}")
                }
                Some(TokenSource::File) => {
                    bail!(
                        "GitHub rejected the saved token; run `stuva login` to replace it or `stuva logout` to remove it"
                    )
                }
                None => bail!("GitHub rejected the token (401 Unauthorized)"),
            },
            status if !status.is_success() => bail!("requesting {url}: {status}"),
            _ => {}
        }

        let body = response
            .bytes()
            .await
            .with_context(|| format!("requesting {url}"))?;

        serde_json::from_slice(&body)
            .map(Some)
            .with_context(|| format!("reading the response from {url}"))
    }
}

/// What to look for among the assets of a release.
#[derive(Debug, Default, Clone, Copy)]
pub struct Pick<'a> {
    /// Part of the name that the asset has to have.
    pub filter: Option<&'a str>,
    /// The asset of another version that was used, and that version.
    pub previous: Option<(&'a str, &'a str)>,
}

impl Pick<'_> {
    /// Whether packages are left out, since what is updated is an archive.
    ///
    /// The files of a release are often uploaded one at a time, so the archive
    /// might only be missing for now, and a package is laid out differently.
    pub fn only_archives(&self) -> bool {
        self.filter.is_none()
            && self
                .previous
                .and_then(|(name, _)| Archive::split_name(name))
                .is_some_and(|(_, archive)| !archive.is_package())
    }
}

const GLOB_OPTIONS: MatchOptions = MatchOptions {
    case_sensitive: true,
    require_literal_separator: false,
    require_literal_leading_dot: false,
};

/// Whether a filter string contains glob wildcard syntax.
pub fn is_glob(text: &str) -> bool {
    text.contains(['*', '?', '['])
}

/// Compile a glob pattern for matching release asset names.
pub fn compile_pattern(text: &str) -> Result<Pattern> {
    Pattern::new(text).with_context(|| format!("{text:?} is not a valid asset pattern"))
}

/// Test whether an asset name matches a filter (either a glob pattern or a
/// substring).
pub fn matches_filter(name: &str, filter: &str) -> Result<bool> {
    if is_glob(filter) {
        Ok(compile_pattern(filter)?.matches_with(name, GLOB_OPTIONS))
    } else {
        Ok(name.contains(filter))
    }
}

/// Find every asset in `release` matched by `filter` (glob pattern, exact name,
/// or substring).
pub fn matching_assets<'a>(release: &'a Release, filter: &str) -> Result<Vec<&'a Asset>> {
    if is_glob(filter) {
        let pattern = compile_pattern(filter)?;
        return Ok(release
            .assets
            .iter()
            .filter(|asset| pattern.matches_with(&asset.name, GLOB_OPTIONS))
            .collect());
    }

    if let Some(asset) = release.asset(filter) {
        return Ok(vec![asset]);
    }

    Ok(release
        .assets
        .iter()
        .filter(|asset| asset.name.contains(filter))
        .collect())
}

/// Suggest a glob pattern for matching future releases of `asset` from `tag`.
pub fn suggest_pattern(asset: &str, tag: &str) -> String {
    let parsed_tag = Tag::parse(tag);

    let version = if parsed_tag.versioned
        && !parsed_tag.version.is_empty()
        && asset.contains(&parsed_tag.version)
    {
        Some(parsed_tag.version)
    } else {
        let stem = Archive::split_name(asset).map_or(asset, |(stem, _)| stem);
        identify::parse(stem)
            .version
            .filter(|version| !version.is_empty() && asset.contains(version.as_str()))
    };

    match version {
        Some(version) => asset
            .split(&version)
            .map(Pattern::escape)
            .collect::<Vec<_>>()
            .join("*"),
        None => Pattern::escape(asset),
    }
}

/// Derive the asset pattern to remember in package policy for an explicit
/// `--asset` filter, if one can be safely reused across future releases.
pub fn policy_pattern(filter: &str, picked: &Asset, release: &Release) -> Option<String> {
    if is_glob(filter) {
        return Some(filter.to_owned());
    }

    if filter == picked.name {
        let suggested = suggest_pattern(&picked.name, &release.tag_name);

        let unique = matching_assets(release, &suggested)
            .ok()
            .is_some_and(|matched| matches!(matched.as_slice(), [one] if one.name == picked.name));

        return unique.then_some(suggested);
    }

    Some(filter.to_owned())
}

/// Pick the asset to install from a release.
pub fn pick<'a>(release: &'a Release, host: &Host, pick: Pick<'_>) -> Result<&'a Asset> {
    let version = Tag::parse(&release.tag_name).version;

    // Stay with the same variant as before.
    if pick.filter.is_none()
        && let Some((asset, previous)) = pick.previous
        && let Some(asset) = release.asset(&asset.replace(previous, &version))
    {
        return Ok(asset);
    }

    // Explicit exact name: trust the user and let Archive::detect inspect the
    // downloaded bytes instead of rejecting by filename extension.
    if let Some(filter) = pick.filter
        && !is_glob(filter)
        && let Some(asset) = release.asset(filter)
    {
        return Ok(asset);
    }

    // Explicit glob pattern: match directly without gating on known extensions
    // when unambiguous, falling back to platform scoring only to break ties.
    if let Some(filter) = pick.filter
        && is_glob(filter)
    {
        let matched = matching_assets(release, filter)?;

        match matched.as_slice() {
            [] => bail!(
                "none of the files in {} match {:?}{}",
                release.tag_name,
                filter,
                list(release.assets.iter().map(|asset| asset.name.as_str()))
            ),
            [asset] => return Ok(asset),
            _ => {
                if let Ok(asset) = pick_scored(&matched, release, host, pick) {
                    return Ok(asset);
                }

                bail!(
                    "several files in {} match {:?}, use --asset or --pick to tell which one{}",
                    release.tag_name,
                    filter,
                    list(matched.iter().map(|asset| asset.name.as_str()))
                );
            }
        }
    }

    let assets = release
        .assets
        .iter()
        .filter(|asset| {
            pick.filter
                .is_none_or(|filter| asset.name.contains(filter))
        })
        .collect::<Vec<_>>();

    match pick_scored(&assets, release, host, pick) {
        Ok(asset) => Ok(asset),
        Err(err) => {
            // If the user gave a substring filter that matched asset(s) with
            // unrecognized extensions, don't reject before magic-byte detection.
            if let Some(filter) = pick.filter
                && !only_for_windows(release, host, pick)
            {
                match assets.as_slice() {
                    [asset] => return Ok(asset),
                    many if many.len() > 1 => bail!(
                        "several files in {} have {:?} in their name, use --asset or --pick to tell which one{}",
                        release.tag_name,
                        filter,
                        list(many.iter().map(|asset| asset.name.as_str()))
                    ),
                    _ => {}
                }
            }

            Err(err)
        }
    }
}

fn pick_scored<'a>(
    assets: &[&'a Asset],
    release: &'a Release,
    host: &Host,
    pick: Pick<'_>,
) -> Result<&'a Asset> {
    let mut common = Vec::new();
    let mut other = Vec::new();
    let mut packages = Vec::new();

    for &asset in assets {
        if let Some(score) = score(&asset.name, host) {
            match score.archive {
                Archive::TarGz | Archive::Zip => common.push((score, asset)),
                Archive::TarXz | Archive::TarZst | Archive::Tar => other.push((score, asset)),
                Archive::Deb
                | Archive::Rpm
                | Archive::Msi
                | Archive::Msix
                | Archive::MsixBundle => {
                    packages.push((score, asset));
                }
            }
        }
    }

    let left_out = if pick.only_archives() {
        let packages = core::mem::take(&mut packages);
        packages.into_iter().min_by_key(|(score, _)| score.distance)
    } else {
        None
    };

    let named = |candidates: &[(Score, &Asset)]| {
        let best = candidates.iter().min_by_key(|(score, _)| score.distance);
        best.map(|(score, _)| score.named)
    };

    // The first of these is used over the next one even if that has a closer
    // match. The exception is one that does not say what it is for, since that
    // tends to be the source code.
    let first = |a: Vec<_>, b: Vec<_>| match (named(&a), named(&b)) {
        (None, _) | (Some(false), Some(true)) => b,
        _ => a,
    };

    let previous = pick.previous.filter(|_| pick.filter.is_none());

    let mut candidates = match previous.and_then(|(name, _)| like(&mut packages, name)) {
        Some(packages) => packages,
        None => first(first(common, other), packages),
    };

    candidates.sort_by_key(|(score, _)| score.distance);

    match candidates.as_slice() {
        [] => bail!(
            "none of the files in {} are a .tar, .tar.gz, .zip, .tar.xz, .tar.zst, .deb, .rpm, .msi, .msix or .msixbundle for {host}{}{}{}{}",
            release.tag_name,
            match pick.filter {
                Some(filter) => format!(" with {filter:?} in its name"),
                None => String::new(),
            },
            list(release.assets.iter().map(|asset| asset.name.as_str())),
            match left_out {
                Some((_, asset)) => format!(
                    "\nan archive is not updated to a package, install it with --asset {} to use that instead",
                    asset.name
                ),
                None => String::new(),
            },
            if only_for_windows(release, host, pick) {
                "\nuse --platform windows to install what is for Windows, and run it through Wine"
            } else {
                ""
            }
        ),
        [(_, asset)] => Ok(asset),
        [(first, asset), (second, _), ..] if first.distance < second.distance => Ok(asset),
        [(first, _), ..] => bail!(
            "several files in {} could be the one for {host}, use --asset to tell which one{}",
            release.tag_name,
            list(
                candidates
                    .iter()
                    .take_while(|(score, _)| score.distance == first.distance)
                    .map(|(_, asset)| asset.name.as_str())
            )
        ),
    }
}

/// The packages of the same kind as the one called `previous`, and out of those
/// the same variant of it if there is one. `None` if there aren't any, or if it
/// was not a package.
///
/// Only the version of the project is known, while the names of packages also
/// have a revision of their own.
fn like<'a>(
    packages: &mut Vec<(Score, &'a Asset)>,
    previous: &str,
) -> Option<Vec<(Score, &'a Asset)>> {
    let (parsed, archive) = identify::parse_file(previous)?;

    if !packages.iter().any(|(score, _)| score.archive == archive) {
        return None;
    }

    let mut same = core::mem::take(packages);
    same.retain(|(score, _)| score.archive == archive);

    let is_variant = |(score, _): &(Score, &Asset)| {
        let other = &score.parsed;
        (&other.name, other.platform, &other.extra)
            == (&parsed.name, parsed.platform, &parsed.extra)
    };

    if same.iter().any(is_variant) {
        same.retain(is_variant);
    }

    Some(same)
}

/// Test if a file could be picked for `host`, going by its name.
pub fn is_for(name: &str, host: &Host) -> bool {
    score(name, host).is_some()
}

/// Test if there is something to install for Windows, but nothing for `host`.
pub fn only_for_windows(release: &Release, host: &Host, pick: Pick<'_>) -> bool {
    let windows = host.with(Platform::WINDOWS);

    let any = |test: &dyn Fn(&str) -> bool| {
        release
            .assets
            .iter()
            .filter(|asset| {
                pick.filter
                    .is_none_or(|filter| matches_filter(&asset.name, filter).unwrap_or(false))
            })
            .any(|asset| test(&asset.name))
    };

    !any(&|name| score(name, host).is_some())
        && any(&|name| score(name, &windows).is_some_and(|score| score.named))
}

fn list<'a>(names: impl Iterator<Item = &'a str>) -> String {
    names.fold(String::new(), |mut out, name| {
        out.push_str("\n  ");
        out.push_str(name);
        out
    })
}

struct Score {
    /// How far from ideal the asset is.
    distance: (usize, u8, u8),
    /// Whether the name says which operating system it is for.
    named: bool,
    archive: Archive,
    parsed: Parsed,
}

/// Score an asset by its name, or `None` if it can't be used at all.
fn score(name: &str, host: &Host) -> Option<Score> {
    let (parsed, archive) = identify::parse_file(name)?;
    let platform = parsed.platform;

    if platform.os.is_some_and(|os| os != host.os) {
        return None;
    }

    if platform.arch.is_some_and(|arch| !host.runs(arch)) {
        return None;
    }

    let is_source = |word: &String| matches!(word.as_str(), "src" | "nosrc");

    if archive == Archive::Rpm && parsed.extra.iter().any(is_source) {
        return None;
    }

    // Anything beyond what is needed is a sign of it being a special variant.
    let mut unknown = parsed.extra.len() * 2;

    // Not saying what it is for can mean that it is for everything, but also
    // that it is the source code.
    unknown += usize::from(platform.os.is_none()) * 4;
    unknown += usize::from(platform.arch.is_none());
    unknown += usize::from(platform.arch.is_some_and(|arch| arch != host.arch));

    let libc = match (platform.libc, host.libc) {
        (Some(a), b) if a == b => 0,
        (None, _) => 1,
        // Binaries for musl are nearly always static.
        (Some(Libc::Musl), _) => 2,
        (Some(Libc::Gnu), _) => 3,
    };

    let format = match archive {
        Archive::TarGz => 0,
        Archive::Zip => 1,
        Archive::TarXz => 2,
        Archive::TarZst => 3,
        Archive::Tar => 4,
        Archive::Deb | Archive::Msi => 5,
        Archive::Rpm | Archive::Msix => 6,
        Archive::MsixBundle => 7,
    };

    Some(Score {
        distance: (unknown, libc, format),
        named: platform.os.is_some(),
        archive,
        parsed,
    })
}

/// Suggest a glob pattern for matching future release tags like `tag`.
pub fn suggest_release_pattern(tag: &str) -> String {
    let parsed = Tag::parse(tag);

    if parsed.versioned && !parsed.version.is_empty() && tag.contains(&parsed.version) {
        tag.split(&parsed.version)
            .map(Pattern::escape)
            .collect::<Vec<_>>()
            .join("*")
    } else {
        Pattern::escape(tag)
    }
}

/// Find every non-draft release in `releases` whose tag matches `filter`
/// (glob pattern, exact tag, or substring).
pub fn matching_releases<'a>(
    releases: &'a [Release],
    filter: &str,
    prereleases: bool,
) -> Result<Vec<&'a Release>> {
    let exact = !is_glob(filter);

    if exact
        && let Some(found) = releases
            .iter()
            .find(|r| !r.draft && r.tag_name == filter)
    {
        return Ok(vec![found]);
    }

    let compiled = is_glob(filter).then(|| compile_pattern(filter)).transpose()?;

    Ok(releases
        .iter()
        .filter(|release| !release.draft)
        .filter(|release| {
            prereleases
                || !(release.prerelease
                    || version::is_prerelease(&Tag::parse(&release.tag_name).version))
        })
        .filter(|release| match &compiled {
            Some(pattern) => pattern.matches_with(&release.tag_name, GLOB_OPTIONS),
            None => release.tag_name.contains(filter),
        })
        .collect())
}

/// Pick the newest release in `releases` matching `filter`.
pub fn pick_release<'a>(
    releases: &'a [Release],
    repo: &str,
    filter: &str,
    prereleases: bool,
) -> Result<&'a Release> {
    let mut matched = matching_releases(releases, filter, prereleases)?;

    if matched.is_empty() {
        let with_pre = if !prereleases {
            matching_releases(releases, filter, true).unwrap_or_default()
        } else {
            Vec::new()
        };

        let hint = if !with_pre.is_empty() {
            "\nonly prereleases match, pass --pre or use an exact tag"
        } else {
            ""
        };

        bail!(
            "none of the releases in {repo} match {filter:?}{}{hint}",
            list(
                releases
                    .iter()
                    .filter(|r| !r.draft)
                    .take(10)
                    .map(|r| r.tag_name.as_str())
            )
        );
    }

    matched.sort_by(|a, b| {
        let va = Tag::parse(&a.tag_name);
        let vb = Tag::parse(&b.tag_name);
        match (va.versioned, vb.versioned) {
            (true, true) => version::compare(&vb.version, &va.version).unwrap_or(Ordering::Equal),
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => Ordering::Equal,
        }
    });

    matched
        .into_iter()
        .next()
        .with_context(|| format!("none of the releases in {repo} match {filter:?}"))
}

/// Find releases which are newer than the version that is installed, optionally
/// constrained by a saved release tag `pattern`.
pub fn newer_matching<'a>(
    releases: &'a [Release],
    tag: &str,
    installed: &str,
    prereleases: bool,
    pattern: Option<&str>,
) -> Vec<&'a Release> {
    let Some(pattern) = pattern else {
        return newer(releases, tag, installed, prereleases);
    };

    let Ok(matched) = matching_releases(releases, pattern, prereleases) else {
        return Vec::new();
    };

    let mut found = matched
        .into_iter()
        .filter_map(|release| {
            let parsed = Tag::parse(&release.tag_name);
            if !parsed.versioned {
                return None;
            }
            (version::compare(&parsed.version, installed)? == Ordering::Greater)
                .then_some((parsed.version, release))
        })
        .collect::<Vec<_>>();

    found.sort_by(|(a, _), (b, _)| version::compare(b, a).unwrap_or(Ordering::Equal));
    found.into_iter().map(|(_, release)| release).collect()
}

/// Find releases which are newer than the version that is installed, with the
/// newest one first.
///
/// Repositories can have releases for more than one project, so only those with
/// the same prefix before their version are considered.
pub fn newer<'a>(
    releases: &'a [Release],
    tag: &str,
    installed: &str,
    prereleases: bool,
) -> Vec<&'a Release> {
    beside(releases, tag, installed, Ordering::Greater, prereleases)
}

/// Find releases of the same project as `release` which are older than it, with
/// the newest one first.
pub fn earlier<'a>(releases: &'a [Release], release: &Release) -> Vec<&'a Release> {
    let tag = Tag::parse(&release.tag_name);

    if !tag.versioned {
        return Vec::new();
    }

    beside(
        releases,
        &release.tag_name,
        &tag.version,
        Ordering::Less,
        false,
    )
}

/// Find releases of the same project as `tag`, the versions of which compare to
/// `version` in the given way.
fn beside<'a>(
    releases: &'a [Release],
    tag: &str,
    version: &str,
    ordering: Ordering,
    prereleases: bool,
) -> Vec<&'a Release> {
    let prefix = Tag::parse(tag).prefix;

    let mut found = releases
        .iter()
        .filter(|release| !release.draft)
        .filter_map(|release| {
            let tag = Tag::parse(&release.tag_name);

            if !tag.versioned || tag.prefix != prefix {
                return None;
            }

            if !prereleases && (release.prerelease || version::is_prerelease(&tag.version)) {
                return None;
            }

            (version::compare(&tag.version, version)? == ordering).then_some((tag.version, release))
        })
        .collect::<Vec<_>>();

    found.sort_by(|(a, _), (b, _)| version::compare(b, a).unwrap_or(Ordering::Equal));
    found.into_iter().map(|(_, release)| release).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{Asset, Pick, Release, earlier, newer, pick};
    use crate::identify::parse_platform;
    use crate::platform::{Arch, Host, Libc, Os};

    const HOST: Host = Host {
        os: Os::Linux,
        arch: Arch::X86_64,
        libc: Libc::Gnu,
    };

    const MAC: Host = Host {
        os: Os::Macos,
        arch: Arch::Aarch64,
        libc: Libc::Gnu,
    };

    pub(crate) fn release(tag: &str, assets: &[&str]) -> Release {
        Release {
            tag_name: tag.to_owned(),
            draft: false,
            prerelease: false,
            assets: assets
                .iter()
                .map(|name| Asset {
                    name: (*name).to_owned(),
                    browser_download_url: String::new(),
                    size: 0,
                    digest: None,
                })
                .collect(),
        }
    }

    const FD: &[&str] = &[
        "fd-musl_10.2.0_amd64.deb",
        "fd-v10.2.0-aarch64-apple-darwin.tar.gz",
        "fd-v10.2.0-aarch64-unknown-linux-gnu.tar.gz",
        "fd-v10.2.0-i686-unknown-linux-gnu.tar.gz",
        "fd-v10.2.0-x86_64-pc-windows-msvc.zip",
        "fd-v10.2.0-x86_64-unknown-linux-gnu.tar.gz",
        "fd-v10.2.0-x86_64-unknown-linux-musl.tar.gz",
    ];

    const BUN: &[&str] = &[
        "bun-darwin-aarch64-profile.zip",
        "bun-darwin-aarch64.zip",
        "bun-linux-aarch64.zip",
        "bun-linux-x64-baseline.zip",
        "bun-linux-x64-musl-baseline.zip",
        "bun-linux-x64-musl.zip",
        "bun-linux-x64-profile.zip",
        "bun-linux-x64.zip",
        "bun-windows-x64.zip",
    ];

    #[track_caller]
    fn picked(host: &Host, tag: &str, assets: &[&str], p: Pick<'_>) -> Result<String, String> {
        pick(&release(tag, assets), host, p)
            .map(|asset| asset.name.clone())
            .map_err(|e| e.to_string())
    }

    #[test]
    fn picks() {
        for (host, assets, expected) in [
            (&HOST, FD, "fd-v10.2.0-x86_64-unknown-linux-gnu.tar.gz"),
            (&MAC, FD, "fd-v10.2.0-aarch64-apple-darwin.tar.gz"),
            (&HOST, BUN, "bun-linux-x64.zip"),
            (&MAC, BUN, "bun-darwin-aarch64.zip"),
            (
                &HOST,
                &["a-linux.tar.gz", "a-src.tar.gz", "a-linux.zip"][..],
                "a-linux.tar.gz",
            ),
            // Only ever released for musl.
            (
                &HOST,
                &["rg-x86_64-unknown-linux-musl.tar.gz", "rg.deb"][..],
                "rg-x86_64-unknown-linux-musl.tar.gz",
            ),
        ] {
            assert_eq!(
                picked(host, "v10.2.0", assets, Pick::default()).as_deref(),
                Ok(expected)
            );
        }
    }

    #[test]
    fn picks_for_other_platforms() {
        const VODKA: &[&str] = &["SHA256SUMS.txt", "VODKA-Setup.exe", "vodka-win64.zip"];
        const ARM: &[&str] = &["a-windows-arm64.zip", "a-windows-x64.zip"];

        for (host, platform, assets, expected) in [
            (&HOST, "windows", VODKA, "vodka-win64.zip"),
            (&MAC, "windows", VODKA, "vodka-win64.zip"),
            (
                &HOST,
                "windows",
                FD,
                "fd-v10.2.0-x86_64-pc-windows-msvc.zip",
            ),
            (&HOST, "windows", BUN, "bun-windows-x64.zip"),
            (&MAC, "windows", ARM, "a-windows-x64.zip"),
            (&HOST, "arm64-windows", ARM, "a-windows-arm64.zip"),
            (&HOST, "windows", &["a-win32.zip"], "a-win32.zip"),
            (
                &HOST,
                "arm64-macos",
                FD,
                "fd-v10.2.0-aarch64-apple-darwin.tar.gz",
            ),
            (
                &HOST,
                "musl",
                FD,
                "fd-v10.2.0-x86_64-unknown-linux-musl.tar.gz",
            ),
            (
                &HOST,
                "i686",
                FD,
                "fd-v10.2.0-i686-unknown-linux-gnu.tar.gz",
            ),
        ] {
            let target = host.with(parse_platform(platform).unwrap());
            assert_eq!(
                picked(&target, "v10.2.0", assets, Pick::default()).as_deref(),
                Ok(expected),
                "{platform}"
            );
        }
    }

    #[test]
    fn picks_among_formats() {
        for (assets, expected) in [
            (
                &["a-linux.tar.zst", "a-linux.tar.xz", "a-linux.zip"][..],
                "a-linux.zip",
            ),
            (&["a-linux.tar.zst", "a-linux.tar.xz"], "a-linux.tar.xz"),
            (&["a-linux-musl.tar.xz", "a-linux.tzst"], "a-linux.tzst"),
            // Closer matches in the other formats.
            (
                &["a-linux-x64-musl.tar.gz", "a-linux-x64-gnu.tar.xz"],
                "a-linux-x64-musl.tar.gz",
            ),
            (
                &["a-linux-x64-baseline.zip", "a-linux-x64.tar.zst"],
                "a-linux-x64-baseline.zip",
            ),
            (&["a-linux.tar.gz", "a-linux-x64.txz"], "a-linux.tar.gz"),
            // Only useful in one of the other formats.
            (
                &["a-windows.zip", "a-macos.tar.gz", "a-linux.tar.xz"],
                "a-linux.tar.xz",
            ),
            (
                &["a-1.0.tar.gz", "a-1.0-linux.tar.xz"],
                "a-1.0-linux.tar.xz",
            ),
            (&["a-1.0.tar.gz", "a-1.0.tar.xz"], "a-1.0.tar.gz"),
        ] {
            assert_eq!(
                picked(&HOST, "v1.0", assets, Pick::default()).as_deref(),
                Ok(expected)
            );
        }

        // What was used before is stayed with, whatever the format.
        let previous = Pick {
            previous: Some(("a-0.9-linux.tar.xz", "0.9")),
            ..Pick::default()
        };
        let assets = ["a-1.0-linux.tar.gz", "a-1.0-linux.tar.xz"];
        assert_eq!(
            picked(&HOST, "v1.0", &assets, previous).as_deref(),
            Ok("a-1.0-linux.tar.xz")
        );
    }

    #[test]
    fn picks_packages() {
        const GH: &[&str] = &[
            "gh_2.63.2_checksums.txt",
            "gh_2.63.2_linux_386.deb",
            "gh_2.63.2_linux_386.rpm",
            "gh_2.63.2_linux_amd64.deb",
            "gh_2.63.2_linux_amd64.rpm",
            "gh_2.63.2_linux_amd64.tar.gz",
            "gh_2.63.2_linux_arm64.deb",
            "gh_2.63.2_macOS_arm64.zip",
            "gh_2.63.2_windows_amd64.msi",
            "gh_2.63.2_windows_amd64.zip",
        ];
        const NVIM: &[&str] = &["nvim-linux-x86_64.appimage", "nvim-win64.msi"];

        let without = |assets: &[&'static str], ext: &str| {
            let left = assets.iter().copied().filter(|name| !name.ends_with(ext));
            left.collect::<Vec<_>>()
        };

        for (platform, assets, expected) in [
            // Archives go first, even those which are further from ideal.
            ("linux", GH.to_vec(), "gh_2.63.2_linux_amd64.tar.gz"),
            ("windows", GH.to_vec(), "gh_2.63.2_windows_amd64.zip"),
            (
                "linux",
                vec!["a_1.0_amd64.deb", "a-1.0-linux-musl-debug.tar.zst"],
                "a-1.0-linux-musl-debug.tar.zst",
            ),
            ("linux", without(GH, ".tar.gz"), "gh_2.63.2_linux_amd64.deb"),
            (
                "windows",
                without(GH, ".zip"),
                "gh_2.63.2_windows_amd64.msi",
            ),
            ("windows", NVIM.to_vec(), "nvim-win64.msi"),
            // Likely the source code.
            (
                "linux",
                vec!["a-1.0.tar.gz", "a_1.0-1_amd64.deb"],
                "a_1.0-1_amd64.deb",
            ),
            (
                "linux",
                vec!["a-1.0.tar.gz", "a-1.0-x64.msi", "a_1.0-1_arm64.deb"],
                "a-1.0.tar.gz",
            ),
            (
                "linux",
                vec![
                    "fd-musl_10.2.0_amd64.deb",
                    "fd_10.2.0_amd64.deb",
                    "fd_10.2.0_i686.deb",
                ],
                "fd_10.2.0_amd64.deb",
            ),
            (
                "linux",
                vec![
                    "code-server-4.96.2-amd64.rpm",
                    "code-server_4.96.2_amd64.deb",
                ],
                "code-server_4.96.2_amd64.deb",
            ),
            (
                "linux",
                vec!["a-1.0-1.x86_64.rpm", "a_1.0-1_amd64.deb"],
                "a_1.0-1_amd64.deb",
            ),
            (
                "linux",
                vec![
                    "a-1.0-1.fc43.src.rpm",
                    "a-1.0-1.fc43.aarch64.rpm",
                    "a-1.0-1.fc43.x86_64.rpm",
                ],
                "a-1.0-1.fc43.x86_64.rpm",
            ),
            (
                "linux",
                vec!["a_1.0_all.deb", "a_1.0_armel.deb"],
                "a_1.0_all.deb",
            ),
            ("windows", vec!["a-x64.msix", "a-x64.msi"], "a-x64.msi"),
            ("windows", vec!["a-arm64.msix", "a-x64.msix"], "a-x64.msix"),
            ("windows", vec!["a.msixbundle", "a-x64.msix"], "a-x64.msix"),
            ("windows", vec!["a.msixbundle", "a-x86.msi"], "a-x86.msi"),
            (
                "windows",
                vec!["a_neutral.msixbundle", "a_neutral.msix"],
                "a_neutral.msix",
            ),
            (
                "aarch64-windows",
                vec!["a_x86_x64_arm64.msixbundle"],
                "a_x86_x64_arm64.msixbundle",
            ),
            (
                "windows",
                vec!["a-arm64.msixbundle", "a-x64.msixbundle"],
                "a-x64.msixbundle",
            ),
        ] {
            let target = HOST.with(parse_platform(platform).unwrap());
            assert_eq!(
                picked(&target, "v1.0", &assets, Pick::default()).as_deref(),
                Ok(expected)
            );
        }

        for assets in [
            &["a-1.0-1.src.rpm"][..],
            &["a_1.0_armel.deb", "a-1.0-1.armv7hl.rpm"],
            &["a_1.0_android_amd64.deb"],
        ] {
            assert!(picked(&HOST, "v1.0", assets, Pick::default()).is_err());
        }

        let error = picked(&MAC, "v1.0", &["a_1.0_arm64.deb"], Pick::default()).unwrap_err();
        assert!(!error.contains("--platform"), "{error}");
        let error = picked(&HOST, "v1.0", NVIM, Pick::default()).unwrap_err();
        assert!(error.contains("--platform windows"), "{error}");

        // Asked for, also by a name which is a part of another one.
        for (filter, assets, expected) in [
            (".deb", GH, "gh_2.63.2_linux_amd64.deb"),
            (".rpm", GH, "gh_2.63.2_linux_amd64.rpm"),
            ("a.deb", &["a.deb", "aa.deb"], "a.deb"),
        ] {
            let pick = Pick {
                filter: Some(filter),
                ..Pick::default()
            };
            assert_eq!(
                picked(&HOST, "v2.63.2", assets, pick).as_deref(),
                Ok(expected)
            );
        }
    }

    #[test]
    fn stays_with_the_same_kind_of_package() {
        const ASSETS: &[&str] = &[
            "a-1.1-2.fc43.x86_64.rpm",
            "a-1.1-2.el9.x86_64.rpm",
            "a-1.1-linux-x64.tar.gz",
            "a-musl_1.1-2_amd64.deb",
            "a_1.1-2_amd64.deb",
            "a_1.1-2_arm64.deb",
        ];

        for (previous, assets, expected) in [
            ("a_1.0-1_amd64.deb", ASSETS, "a_1.1-2_amd64.deb"),
            ("a-musl_1.0-1_amd64.deb", ASSETS, "a-musl_1.1-2_amd64.deb"),
            ("a-1.0-1.el9.x86_64.rpm", ASSETS, "a-1.1-2.el9.x86_64.rpm"),
            // Called something else.
            ("other_1.0_amd64.deb", ASSETS, "a_1.1-2_amd64.deb"),
            ("a-1.0-linux-x64.tar.gz", ASSETS, "a-1.1-linux-x64.tar.gz"),
            // There are none of the same kind.
            ("a-1.0-x64.msi", ASSETS, "a-1.1-linux-x64.tar.gz"),
            (
                "a-1.0-1.x86_64.rpm",
                &["a_1.1-1_amd64.deb"],
                "a_1.1-1_amd64.deb",
            ),
        ] {
            let pick = Pick {
                previous: Some((previous, "1.0")),
                ..Pick::default()
            };
            assert_eq!(
                picked(&HOST, "v1.1", assets, pick).as_deref(),
                Ok(expected),
                "{previous}"
            );
        }
    }

    #[test]
    fn archives_are_not_updated_to_packages() {
        let previous = Pick {
            previous: Some(("a-1.0-linux-x64.tar.gz", "1.0")),
            ..Pick::default()
        };

        let assets = ["a-1.1-2.x86_64.rpm", "a_1.1-2_amd64.deb"];
        let error = picked(&HOST, "v1.1", &assets, previous).unwrap_err();
        assert!(error.contains("none of the files"), "{error}");
        assert!(error.contains("--asset a_1.1-2_amd64.deb"), "{error}");

        // Any other archive is fine.
        let assets = ["a_1.1-2_amd64.deb", "a-1.1-linux-x64.tar.xz"];
        assert_eq!(
            picked(&HOST, "v1.1", &assets, previous).as_deref(),
            Ok("a-1.1-linux-x64.tar.xz")
        );

        let asked_for = Pick {
            filter: Some(".deb"),
            ..previous
        };
        assert_eq!(
            picked(&HOST, "v1.1", &assets, asked_for).as_deref(),
            Ok("a_1.1-2_amd64.deb")
        );
    }

    #[test]
    fn picks_what_is_asked_for() {
        let filter = Pick {
            filter: Some("linux-musl"),
            ..Pick::default()
        };
        assert_eq!(
            picked(&HOST, "v10.2.0", FD, filter).as_deref(),
            Ok("fd-v10.2.0-x86_64-unknown-linux-musl.tar.gz")
        );

        let previous = Pick {
            previous: Some(("fd-v9.0.0-x86_64-unknown-linux-musl.tar.gz", "9.0.0")),
            ..Pick::default()
        };
        assert_eq!(
            picked(&HOST, "v10.2.0", FD, previous).as_deref(),
            Ok("fd-v10.2.0-x86_64-unknown-linux-musl.tar.gz")
        );

        // Falls back to picking if it is now called something else.
        let previous = Pick {
            previous: Some(("fd-static.zip", "9.0.0")),
            ..Pick::default()
        };
        assert_eq!(
            picked(&HOST, "v10.2.0", FD, previous).as_deref(),
            Ok("fd-v10.2.0-x86_64-unknown-linux-gnu.tar.gz")
        );
    }

    #[test]
    fn does_not_guess() {
        let assets = ["a-linux-x64.tar.gz", "b-linux-x64.tar.gz"];
        let error = picked(&HOST, "v1", &assets, Pick::default()).unwrap_err();
        assert!(error.contains("--asset"), "{error}");

        let error = picked(&HOST, "v1", &["a-windows.zip"], Pick::default()).unwrap_err();
        assert!(error.contains("a-windows.zip"), "{error}");
        assert!(error.contains("--platform windows"), "{error}");

        let error = picked(&HOST, "v1", &["a-macos.zip"], Pick::default()).unwrap_err();
        assert!(!error.contains("--platform"), "{error}");
        assert!(
            error.contains(".zip, .tar.xz, .tar.zst, .deb, .rpm, .msi, .msix or .msixbundle"),
            "{error}"
        );

        let assets = ["a-1.0-x64.msi", "a-1.0-arm64.msi"];
        let error = picked(&HOST, "v1", &assets, Pick::default()).unwrap_err();
        assert!(error.contains("--platform windows"), "{error}");

        // Built for different distributions.
        let assets = ["a-1.0-1.el9.x86_64.rpm", "a-1.0-1.fc43.x86_64.rpm"];
        let error = picked(&HOST, "v1", &assets, Pick::default()).unwrap_err();
        assert!(error.contains("--asset"), "{error}");
    }

    #[test]
    fn finds_newer() {
        let mut releases = [
            "v1.0.0",
            "v1.2.0",
            "v1.10.0",
            "v1.11.0-rc.1",
            "nightly",
            "other-v9.0.0",
            "v2.0.0",
            "v3.0.0",
        ]
        .map(|tag| release(tag, &[]));

        releases[6].prerelease = true;
        releases[7].draft = true;

        let tags = |tag, installed, pre| {
            newer(&releases, tag, installed, pre)
                .iter()
                .map(|r| r.tag_name.as_str())
                .collect::<Vec<_>>()
        };

        assert_eq!(tags("v1.0.0", "1.0.0", false), ["v1.10.0", "v1.2.0"]);
        assert_eq!(
            tags("v1.2.0", "1.2.0", true),
            ["v2.0.0", "v1.11.0-rc.1", "v1.10.0"]
        );
        assert_eq!(tags("other-v1", "1", false), ["other-v9.0.0"]);
        assert!(tags("v1.10.0", "1.10.0", false).is_empty());
        assert!(tags("nightly", "nightly", true).is_empty());

        let before = |i: usize| {
            earlier(&releases, &releases[i])
                .iter()
                .map(|r| r.tag_name.as_str())
                .collect::<Vec<_>>()
        };

        assert_eq!(before(3), ["v1.10.0", "v1.2.0", "v1.0.0"]);
        assert_eq!(before(1), ["v1.0.0"]);
        assert!(before(0).is_empty());
        assert!(before(4).is_empty());
        assert!(before(5).is_empty());
    }

    #[test]
    fn explicit_asset_bypasses_extension_check() {
        let assets = [
            "umu-launcher-1.4.4-zipapp.tar",
            "umu-launcher-1.4.4-zipapp.tar.sha512sum",
            "umu-launcher-1.4.4-custom.bundle",
        ];

        // Exact match with .tar or completely unknown extension is accepted
        // so Archive::detect can inspect the downloaded bytes.
        for name in [
            "umu-launcher-1.4.4-zipapp.tar",
            "umu-launcher-1.4.4-custom.bundle",
        ] {
            let pick = Pick {
                filter: Some(name),
                ..Pick::default()
            };
            assert_eq!(picked(&HOST, "1.4.4", &assets, pick).as_deref(), Ok(name));
        }

        // Glob pattern matches directly without requiring a known extension.
        let pick = Pick {
            filter: Some("umu-launcher-*-custom.bundle"),
            ..Pick::default()
        };
        assert_eq!(
            picked(&HOST, "1.4.4", &assets, pick).as_deref(),
            Ok("umu-launcher-1.4.4-custom.bundle")
        );

        let pick = Pick {
            filter: Some("umu-launcher-*-zipapp.tar"),
            ..Pick::default()
        };
        assert_eq!(
            picked(&HOST, "1.4.4", &assets, pick).as_deref(),
            Ok("umu-launcher-1.4.4-zipapp.tar")
        );

        // Unique substring match with unknown extension falls through to Archive::detect.
        let pick = Pick {
            filter: Some("custom"),
            ..Pick::default()
        };
        assert_eq!(
            picked(&HOST, "1.4.4", &assets, pick).as_deref(),
            Ok("umu-launcher-1.4.4-custom.bundle")
        );

        // Glob matching multiple assets with a clear scored winner picks it.
        let pick = Pick {
            filter: Some("fd-v*-linux-*"),
            ..Pick::default()
        };
        assert_eq!(
            picked(&HOST, "v10.2.0", FD, pick).as_deref(),
            Ok("fd-v10.2.0-x86_64-unknown-linux-gnu.tar.gz")
        );

        // Glob matching nothing errors cleanly.
        let pick = Pick {
            filter: Some("nonexistent-*.tar"),
            ..Pick::default()
        };
        let error = picked(&HOST, "1.4.4", &assets, pick).unwrap_err();
        assert!(error.contains("match"), "{error}");
    }

    #[test]
    fn suggests_update_patterns() {
        use super::{policy_pattern, suggest_pattern};

        assert_eq!(
            suggest_pattern("umu-launcher-1.4.4-zipapp.tar", "1.4.4"),
            "umu-launcher-*-zipapp.tar"
        );
        assert_eq!(
            suggest_pattern("fd-v10.2.0-x86_64-unknown-linux-musl.tar.gz", "v10.2.0"),
            "fd-v*-x86_64-unknown-linux-musl.tar.gz"
        );
        assert_eq!(
            suggest_pattern("bun-linux-x64.zip", "bun-v1.1.0"),
            "bun-linux-x64.zip"
        );
        assert_eq!(
            suggest_pattern("tool-2.3.4-linux.tar", "nightly"),
            "tool-*-linux.tar"
        );

        let rel = release(
            "1.4.4",
            &[
                "umu-launcher-1.4.4-zipapp.tar",
                "umu-launcher-1.4.4-zipapp.tar.sha512sum",
            ],
        );
        assert_eq!(
            policy_pattern("umu-launcher-1.4.4-zipapp.tar", &rel.assets[0], &rel).as_deref(),
            Some("umu-launcher-*-zipapp.tar")
        );
        assert_eq!(
            policy_pattern("umu-launcher-*-zipapp.tar", &rel.assets[0], &rel).as_deref(),
            Some("umu-launcher-*-zipapp.tar")
        );
        assert_eq!(
            policy_pattern("zipapp", &rel.assets[0], &rel).as_deref(),
            Some("zipapp")
        );
    }

    #[test]
    fn release_patterns_and_matching() {
        use super::{newer_matching, pick_release, suggest_release_pattern};

        assert_eq!(suggest_release_pattern("cli-v1.4.4"), "cli-v*");
        assert_eq!(suggest_release_pattern("v1.4.4"), "v*");
        assert_eq!(suggest_release_pattern("1.4.4"), "*");
        assert_eq!(suggest_release_pattern("nightly"), "nightly");

        let mut releases = ["cli-v1.2.0", "cli-v1.1.0", "gui-v2.0.0", "cli-v2.0.0-rc.1"]
            .map(|tag| release(tag, &[]));
        releases[3].prerelease = true;

        assert_eq!(
            pick_release(&releases, "o/r", "cli-v*", false)
                .unwrap()
                .tag_name,
            "cli-v1.2.0"
        );
        assert_eq!(
            pick_release(&releases, "o/r", "cli-v*", true)
                .unwrap()
                .tag_name,
            "cli-v2.0.0-rc.1"
        );
        assert_eq!(
            pick_release(&releases, "o/r", "gui-v*", false)
                .unwrap()
                .tag_name,
            "gui-v2.0.0"
        );

        let updates = newer_matching(&releases, "cli-v1.1.0", "1.1.0", false, Some("cli-v*"));
        assert_eq!(
            updates.iter().map(|r| r.tag_name.as_str()).collect::<Vec<_>>(),
            ["cli-v1.2.0"]
        );
    }
}
