//! Reading files with checksums, as projects have next to what they release.
//!
//! These are the ways that they are written:
//!
//! * `<checksum>  <name>` or `<checksum> *<name>` by `sha256sum`.
//! * `SHA256 (<name>) = <checksum>` by `sha256sum --tag` and on BSD.
//! * Only the checksum, if it is for a single file.

use serde::Deserialize;
use sha2::Digest;

use crate::db::Sha256;
use crate::hex;

/// What checksums are calculated with. Nothing in a checksum tells, and several
/// of them are as long as each other, so recipes have to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Algorithm {
    Sha256,
    Sha512,
}

impl Algorithm {
    /// What comes before the name of a file when it is told next to it.
    fn tag(self) -> &'static str {
        match self {
            Self::Sha256 => "SHA256",
            Self::Sha512 => "SHA512",
        }
    }

    fn decode(self, hex: &str) -> Option<Checksum> {
        Some(match self {
            Self::Sha256 => Checksum::Sha256(hex::decode(hex)?),
            Self::Sha512 => Checksum::Sha512(Box::new(hex::decode(hex)?)),
        })
    }
}

/// The checksum of a file that is downloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checksum {
    Sha256(Sha256),
    Sha512(Box<[u8; 64]>),
}

impl Checksum {
    pub fn algorithm(&self) -> Algorithm {
        match self {
            Self::Sha256(..) => Algorithm::Sha256,
            Self::Sha512(..) => Algorithm::Sha512,
        }
    }
}

/// Calculates the checksums of something a piece at a time. SHA-256 is always
/// one of them, since that is what is remembered.
#[derive(Clone)]
pub struct Hasher {
    sha256: sha2::Sha256,
    sha512: Option<sha2::Sha512>,
}

impl Hasher {
    pub fn new(algorithms: impl IntoIterator<Item = Algorithm>) -> Self {
        let mut out = Self {
            sha256: sha2::Sha256::new(),
            sha512: None,
        };

        for algorithm in algorithms {
            match algorithm {
                Algorithm::Sha256 => {}
                Algorithm::Sha512 => out.sha512 = Some(sha2::Sha512::new()),
            }
        }

        out
    }

    pub fn update(&mut self, chunk: &[u8]) {
        self.sha256.update(chunk);

        if let Some(sha512) = &mut self.sha512 {
            sha512.update(chunk);
        }
    }

    pub fn finish(self) -> Digests {
        Digests {
            sha256: self.sha256.finalize().into(),
            sha512: self.sha512.map(|sha512| sha512.finalize().into()),
        }
    }
}

/// What a [`Hasher`] ended up with.
pub struct Digests {
    pub sha256: Sha256,
    sha512: Option<[u8; 64]>,
}

impl Digests {
    /// Whether this is what a checksum is of, which it is not if that was not
    /// calculated.
    pub fn matches(&self, checksum: &Checksum) -> bool {
        match checksum {
            Checksum::Sha256(sha256) => self.sha256 == *sha256,
            Checksum::Sha512(sha512) => self.sha512.as_ref() == Some(sha512),
        }
    }
}

/// The checksum of the file called `name`, if it is in there.
///
/// One without any name is only used if `alone`, which is if the file with
/// checksums is named after the other one. If there are several that differ then
/// there is no telling which one it is.
pub fn find(text: &str, name: &str, alone: bool, algorithm: Algorithm) -> Option<Checksum> {
    let text = text.trim_start_matches('\u{feff}');
    let lines = text.lines().map(str::trim).filter(|line| !line.is_empty());

    if alone
        && let Some(checksum) = lines.clone().next().and_then(|line| algorithm.decode(line))
        && lines.clone().count() == 1
    {
        return Some(checksum);
    }

    // What is called exactly that goes before something in a directory.
    let (mut exact, mut inside) = (Vec::new(), Vec::new());

    for (path, checksum) in lines.filter_map(|line| entry(line, algorithm)) {
        if is_same(path, name) {
            exact.push(checksum);
        } else if path
            .rsplit(['/', '\\'])
            .next()
            .is_some_and(|p| is_same(p, name))
        {
            inside.push(checksum);
        }
    }

    let mut found = if exact.is_empty() { inside } else { exact };
    let first = found.pop()?;
    found.iter().all(|other| *other == first).then_some(first)
}

/// What a line has the checksum of, and what that is.
fn entry(line: &str, algorithm: Algorithm) -> Option<(&str, Checksum)> {
    if let Some(rest) = line.strip_prefix(algorithm.tag()) {
        let (path, checksum) = rest.trim_start().strip_prefix('(')?.rsplit_once(')')?;
        let checksum = checksum.trim_start().strip_prefix('=')?;
        return Some((path, algorithm.decode(checksum.trim())?));
    }

    let (checksum, path) = line.split_once(char::is_whitespace)?;
    let path = path.trim_start();
    let path = path.strip_prefix('*').unwrap_or(path);
    Some((path, algorithm.decode(checksum)?))
}

/// GitHub replaces spaces in the names of what is uploaded.
fn is_same(path: &str, name: &str) -> bool {
    path == name || path.replace(' ', ".") == name
}

#[cfg(test)]
mod tests {
    use super::Algorithm::{Sha256, Sha512};
    use super::{Checksum, Hasher, find};

    const A: Checksum = Checksum::Sha256([0xaa; 32]);

    fn sum(digit: char) -> String {
        digit.to_string().repeat(64)
    }

    #[test]
    fn finds_by_name() {
        let (a, b) = (sum('a'), sum('b'));

        for text in [
            format!("{b}  other.zip\n{a}  tool.zip\n"),
            format!("{b} *other.zip\r\n{a} *tool.zip\r\n"),
            format!("\u{feff}{}  ./tool.zip\n", a.to_uppercase()),
            format!("{a}  C:\\dist\\tool.zip\n"),
            format!("SHA256 (other.zip) = {b}\nSHA256 (tool.zip) = {a}\n"),
            format!("MD5 (tool.zip) = 00\nSHA256 (tool.zip) = {a}\n"),
            // As when it is signed.
            format!("-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA256\n\n{a}  tool.zip\n"),
            format!("{b}  old/tool.zip\n{a}  tool.zip\n"),
            format!("{a}  tool.zip\n{a}  dist/tool.zip\n"),
        ] {
            assert_eq!(find(&text, "tool.zip", false, Sha256), Some(A), "{text}");
        }

        let text = format!("{a}  My Tool.zip");
        assert_eq!(find(&text, "My.Tool.zip", false, Sha256), Some(A));
    }

    #[test]
    fn does_not_guess() {
        let (a, b) = (sum('a'), sum('b'));

        for text in [
            String::new(),
            String::from("sums"),
            a.clone(),
            format!("{a}  tool.zip.sig"),
            format!("{a}  my-tool.zip"),
            // SHA-512 and SHA-1.
            format!("{a}{a}  tool.zip"),
            format!("{}  tool.zip", "a".repeat(40)),
            format!("SHA512 (tool.zip) = {a}"),
            format!("{a}  x/tool.zip\n{b}  y/tool.zip"),
            format!("{a}  tool.zip\n{b}  tool.zip"),
        ] {
            assert_eq!(find(&text, "tool.zip", false, Sha256), None, "{text}");
        }
    }

    #[test]
    fn without_a_name() {
        let (a, b) = (sum('a'), sum('b'));
        assert_eq!(find(&format!("{a}\n"), "tool.zip", true, Sha256), Some(A));
        assert_eq!(find(&format!("{a}\n{b}\n"), "tool.zip", true, Sha256), None);

        // This is for the program in the archive.
        let text = format!("{a}  target/release/tool");
        assert_eq!(find(&text, "tool.zip", true, Sha256), None);
    }

    #[test]
    fn finds_by_algorithm() {
        let long = sum('b').repeat(2);
        let expected = Some(Checksum::Sha512(Box::new([0xbb; 64])));

        for text in [
            format!("{}  tool.zip\n{long}  tool.zip\n", sum('a')),
            format!(
                "SHA256 (tool.zip) = {}\nSHA512 (tool.zip) = {long}",
                sum('a')
            ),
        ] {
            assert_eq!(find(&text, "tool.zip", false, Sha256), Some(A));
            assert_eq!(find(&text, "tool.zip", false, Sha512), expected);
        }

        assert_eq!(find(&long, "tool.zip", true, Sha512), expected);
        assert_eq!(find(&long, "tool.zip", true, Sha256), None);
    }

    #[test]
    fn hashes_in_pieces() {
        let checksums = [
            Sha256.decode("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
            Sha512.decode(
                "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
                 2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
            ),
        ];

        let mut hasher = Hasher::new([Sha512]);
        hasher.update(b"a");
        hasher.update(b"bc");
        let digests = hasher.finish();

        for checksum in checksums {
            assert!(digests.matches(&checksum.unwrap()));
        }

        assert!(!digests.matches(&A));
        let other = Hasher::new([]).finish();
        assert!(!other.matches(&Checksum::Sha512(Box::new([0; 64]))));
    }
}
