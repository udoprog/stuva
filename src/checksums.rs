//! Reading files with checksums, as projects have next to what they release.
//!
//! These are the ways that they are written:
//!
//! * `<checksum>  <name>` or `<checksum> *<name>` by `sha256sum`.
//! * `SHA256 (<name>) = <checksum>` by `sha256sum --tag` and on BSD.
//! * `Algorithm : SHA256`, `Hash : <checksum>` and `Path : <name>` on a line each
//!   by `Get-FileHash | Format-List` in PowerShell.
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

/// The text in a file with checksums. Windows PowerShell writes UTF-16 with a
/// byte order mark when its output goes to a file.
pub fn decode(data: &[u8]) -> String {
    let (data, unit): (_, fn([u8; 2]) -> u16) = match data {
        [0xff, 0xfe, data @ ..] => (data, u16::from_le_bytes),
        [0xfe, 0xff, data @ ..] => (data, u16::from_be_bytes),
        data => return String::from_utf8_lossy(data).into_owned(),
    };

    let (units, _) = data.as_chunks();
    let units = units.iter().copied().map(unit);

    char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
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

    let entries = lines.filter_map(|line| entry(line, algorithm));

    for (path, checksum) in entries.chain(properties(text, algorithm)) {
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

/// What PowerShell lists the checksums of, with a property on each line and an
/// empty line between files.
fn properties(text: &str, algorithm: Algorithm) -> Vec<(&str, Checksum)> {
    let mut out = Vec::new();
    let (mut tag, mut hash, mut path) = (None, None, None);

    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            (tag, hash, path) = (None, None, None);
            continue;
        };

        let value = Some(value.trim());

        // One that is there already belongs to another file, even if there is no
        // empty line before it.
        match key.trim() {
            "Algorithm" if tag.is_some() => (tag, hash, path) = (value, None, None),
            "Algorithm" => tag = value,
            "Hash" if hash.is_some() => (tag, hash, path) = (None, value, None),
            "Hash" => hash = value,
            "Path" if path.is_some() => (tag, hash, path) = (None, None, value),
            "Path" => path = value,
            _ => continue,
        }

        if let (Some(t), Some(h), Some(p)) = (tag, hash, path) {
            if t.eq_ignore_ascii_case(algorithm.tag())
                && let Some(checksum) = algorithm.decode(h)
            {
                out.push((p, checksum));
            }

            (tag, hash, path) = (None, None, None);
        }
    }

    out
}

/// GitHub replaces spaces in the names of what is uploaded.
fn is_same(path: &str, name: &str) -> bool {
    path == name || path.replace(' ', ".") == name
}

#[cfg(test)]
mod tests {
    use super::Algorithm::{Sha256, Sha512};
    use super::{Checksum, Hasher, decode, find};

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

    /// What `Get-FileHash | Format-List` writes.
    fn listed(algorithm: &str, hash: &str, path: &str) -> String {
        format!("\r\nAlgorithm : {algorithm}\r\nHash      : {hash}\r\nPath      : {path}\r\n\r\n")
    }

    #[test]
    fn finds_in_properties() {
        let (a, b) = (sum('A'), sum('B'));
        let long = b.repeat(2);
        let path = r"C:\a\tool\target\release\tool.zip";
        let one = listed("SHA256", &a, path);

        for text in [
            one.clone(),
            one.replace('\r', ""),
            one.trim().to_owned(),
            format!("\u{feff}{one}"),
            format!("Algorithm: SHA256\nHash: {a}\nPath: tool.zip"),
            listed("SHA256", &b, r"C:\a\other.zip") + &one,
            one.clone() + &listed("SHA256", &b, r"C:\a\other.zip"),
            one.clone() + &listed("SHA512", &long, path),
            one.clone() + &one,
            format!("Algorithm : SHA256\nHash : {b}\n{}", one.trim()),
        ] {
            for alone in [true, false] {
                let found = find(&text, "tool.zip", alone, Sha256);
                assert_eq!(found, Some(A), "{text}");
            }
        }

        let text = one + &listed("SHA512", &long, path);
        let expected = Some(Checksum::Sha512(Box::new([0xbb; 64])));
        assert_eq!(find(&text, "tool.zip", true, Sha512), expected);
    }

    #[test]
    fn does_not_guess_from_properties() {
        let (a, b) = (sum('A'), sum('B'));
        let path = r"C:\a\tool.zip";

        for text in [
            listed("SHA256", &a, r"C:\a\tool.exe"),
            // Others that are as long.
            listed("SHA3_256", &a, path),
            listed("SHA512", &a, path),
            listed("SHA256", &"A".repeat(40), path),
            listed("SHA256", &a, path) + &listed("SHA256", &b, path),
            format!("Hash : {a}\nPath : {path}"),
            format!("Algorithm : SHA256\nHash : {a}"),
            // These are not of the same file.
            format!("Algorithm : SHA256\nHash : {a}\n\nPath : {path}"),
            format!("Algorithm : SHA256\nHash : {a}\nAlgorithm : SHA256\nPath : {path}"),
        ] {
            for alone in [true, false] {
                assert_eq!(find(&text, "tool.zip", alone, Sha256), None, "{text}");
            }
        }
    }

    #[test]
    fn decodes_text() {
        let text = listed("SHA256", &sum('A'), r"C:\å\🦀\tool.zip");
        let marked = format!("\u{feff}{text}");
        let little = marked.encode_utf16().flat_map(u16::to_le_bytes);
        let big = marked.encode_utf16().flat_map(u16::to_be_bytes);

        for data in [little.collect::<Vec<_>>(), big.collect()] {
            assert_eq!(decode(&data), text);
        }

        assert_eq!(decode(marked.as_bytes()), marked);
        assert_eq!(decode(b"\xff\xfea\0b"), "a");
        assert_eq!(decode(b"a\xff"), "a\u{fffd}");
        assert_eq!(decode(b""), "");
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
