//! Where something can be installed from.

use std::path::PathBuf;

use because::Context;
use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use reqwest::Url;
use terrarium::{Filesystem, Kind};

use crate::archive::Archive;
use crate::error::{Message, Result, fail};
use crate::system::Env;

/// Something to install, as given on the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A release on GitHub, which is the latest one unless there is a tag. The
    /// archive is picked based on the platform unless it is named.
    Github {
        repo: String,
        tag: Option<String>,
        asset: Option<String>,
    },
    /// An archive to download.
    Url(Url),
    /// An archive which is already here.
    File(PathBuf),
}

impl Source {
    /// Parse a source, which is either the URL of an archive or a repository,
    /// the path to an archive, or `<owner>/<repo>[@<tag>]`.
    pub fn parse(text: &str, fs: &Filesystem, env: &Env) -> Result<Self> {
        if text.is_empty() {
            fail!(Message::BadSource {
                text: text.to_owned()
            });
        }
        if let Some((scheme, _)) = text.split_once("://") {
            let url = Url::parse(text).with_context(|| Message::BadUrl {
                text: text.to_owned(),
            })?;

            return match scheme.to_ascii_lowercase().as_str() {
                "http" | "https" => Self::from_url(url),
                "file" => match url.to_file_path() {
                    Ok(path) => Ok(Self::File(path)),
                    Err(()) => fail!(Message::NotFileUrl {
                        text: text.to_owned()
                    }),
                },
                _ => fail!(Message::BadScheme {
                    text: text.to_owned()
                }),
            };
        }

        let path = match &env.current_dir {
            Some(dir) => dir.join(text),
            None => PathBuf::from(text),
        };

        // Whatever is wrong with it, it is not an archive that can be read.
        if let Ok(path) = fs.canonicalize(&path)
            && fs
                .symlink_metadata(&path)
                .is_ok_and(|m| matches!(m.kind(), Kind::File | Kind::Dir))
        {
            return Ok(Self::File(path));
        }

        // What is clearly meant as a path should not be looked up on GitHub.
        if text.starts_with(['/', '.', '~']) || Archive::split_name(text).is_some() {
            fail!(Message::NoArchive {
                text: text.to_owned()
            });
        }

        let (repo, tag) = match text.split_once('@') {
            Some((repo, tag)) if !tag.is_empty() => (repo, Some(tag.to_owned())),
            _ => (text, None),
        };

        if !is_repo(repo) {
            fail!(Message::BadSource {
                text: text.to_owned()
            });
        }

        Ok(Self::Github {
            repo: repo.to_owned(),
            tag,
            asset: None,
        })
    }

    fn from_url(url: Url) -> Result<Self> {
        if !matches!(url.host_str(), Some("github.com" | "www.github.com")) {
            return Ok(Self::Url(url));
        }

        let segments = segments(&url);

        let [owner, repo, rest @ ..] = segments.as_slice() else {
            fail!(Message::NotRepository {
                url: url.to_string()
            });
        };

        let repo = format!("{owner}/{}", repo.strip_suffix(".git").unwrap_or(repo));

        if !is_repo(&repo) {
            fail!(Message::NotRepository {
                url: url.to_string()
            });
        }

        let rest = rest.iter().map(String::as_str).collect::<Vec<_>>();

        // Tags can contain slashes.
        let (tag, asset) = match rest.as_slice() {
            [] | ["releases"] | ["releases", "latest"] => (None, None),
            ["releases", "latest", "download", asset] => (None, Some(*asset)),
            ["releases", "tag", tag @ ..] if !tag.is_empty() => (Some(tag.join("/")), None),
            ["releases", "download", tag @ .., asset] if !tag.is_empty() => {
                (Some(tag.join("/")), Some(*asset))
            }
            // Such as an archive of the source code.
            _ => return Ok(Self::Url(url)),
        };

        Ok(Self::Github {
            repo,
            tag,
            asset: asset.map(str::to_owned),
        })
    }
}

/// What something is installed from is recorded as, if it was on this computer:
/// what was in it and what it was called, but not where it was. That is often
/// somewhere it does not stay, like where downloads go.
pub fn local_url(sha256: &[u8; 32], name: &str) -> String {
    // What a segment of the path of a URL can't have as it is.
    const SEGMENT: &AsciiSet = &CONTROLS
        .add(b' ')
        .add(b'"')
        .add(b'#')
        .add(b'%')
        .add(b'/')
        .add(b'<')
        .add(b'>')
        .add(b'?')
        .add(b'`')
        .add(b'{')
        .add(b'}');

    let name = utf8_percent_encode(name, SEGMENT);
    format!("local:///{}/{name}", crate::hex::encode(sha256))
}

/// What something that was installed from this computer was called, if that is
/// where it came from.
pub fn local_name(url: &str) -> Option<String> {
    let url = Url::parse(url).ok().filter(|url| url.scheme() == "local")?;
    Some(segments(&url).pop().unwrap_or_default())
}

/// How to show where something came from.
pub fn describe(url: &str) -> String {
    match local_name(url) {
        Some(name) => format!("{name} (local)"),
        None => url.to_owned(),
    }
}

/// The segments of the path of a URL, decoded.
pub fn segments(url: &Url) -> Vec<String> {
    url.path_segments()
        .into_iter()
        .flatten()
        .filter(|segment| !segment.is_empty())
        .map(|segment| percent_decode_str(segment).decode_utf8_lossy().into_owned())
        .collect()
}

/// Test if something is a repository, like `udoprog/stuva`.
fn is_repo(text: &str) -> bool {
    let valid = |part: &str| {
        !part.is_empty()
            && !matches!(part, "." | "..")
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };

    text.split_once('/')
        .is_some_and(|(owner, repo)| valid(owner) && valid(repo))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use terrarium::Memory;

    use super::Source;
    use crate::system::Env;

    fn parse(text: &str) -> crate::error::Result<Source> {
        let fs = Memory::new();
        fs.put("/dir/sub/a.zip", b"").unwrap();

        let mut env = Env::default();
        env.current_dir = Some(PathBuf::from("/dir/sub"));

        Source::parse(text, &fs.clone().into(), &env)
    }

    fn github(repo: &str, tag: Option<&str>, asset: Option<&str>) -> Source {
        Source::Github {
            repo: repo.to_owned(),
            tag: tag.map(str::to_owned),
            asset: asset.map(str::to_owned),
        }
    }

    #[test]
    fn local_urls_keep_names() {
        for name in ["tool-1.0.zip", "a b.zip", "100%.tar.gz", "å #?.zip", "a/b"] {
            let url = super::local_url(&[0xab; 32], name);
            assert!(reqwest::Url::parse(&url).is_ok(), "{url}");
            assert_eq!(super::local_name(&url).as_deref(), Some(name), "{url}");
        }

        assert_eq!(super::local_name("file:///a.zip"), None);
        assert_eq!(super::describe("local:///ab/a%20b.zip"), "a b.zip (local)");
    }

    #[test]
    fn parses() {
        for (text, expected) in [
            ("a/b", github("a/b", None, None)),
            ("a/b.c@v1.0", github("a/b.c", Some("v1.0"), None)),
            ("a/b@x/1.0", github("a/b", Some("x/1.0"), None)),
            ("https://github.com/a/b", github("a/b", None, None)),
            ("https://github.com/a/b.git", github("a/b", None, None)),
            ("https://github.com/a/b/", github("a/b", None, None)),
            ("https://github.com/a/b/releases", github("a/b", None, None)),
            (
                "https://github.com/a/b/releases/tag/v1%2B2",
                github("a/b", Some("v1+2"), None),
            ),
            (
                "https://github.com/a/b/releases/latest/download/b.zip",
                github("a/b", None, Some("b.zip")),
            ),
            (
                "https://github.com/a/b/releases/download/x/v1/b.zip",
                github("a/b", Some("x/v1"), Some("b.zip")),
            ),
        ] {
            assert_eq!(parse(text).unwrap(), expected, "{text}");
        }

        for text in [
            "https://example.com/a.zip",
            "https://github.com/a/b/archive/refs/tags/v1.tar.gz",
        ] {
            assert!(matches!(parse(text).unwrap(), Source::Url(..)));
        }

        for text in [
            "a",
            "a/b/c",
            "./a/b",
            "/missing.zip",
            "a/missing.tar.gz",
            "ftp://example.com/a.zip",
            "https://github.com/a",
            "../b",
            "",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn files() {
        let expected = Source::File(PathBuf::from("/dir/sub/a.zip"));

        for text in [
            "a.zip",
            "./a.zip",
            "../sub/a.zip",
            "/dir/sub/a.zip",
            "file:///dir/sub/a.zip",
        ] {
            assert_eq!(parse(text).unwrap(), expected, "{text}");
        }
    }
}
