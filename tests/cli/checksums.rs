//! Comparing what is downloaded with the checksums that projects have of it.

use sha2::{Digest, Sha256, Sha512};

use crate::Env;
use crate::fixtures::{Item, program, tar_gz, target};
use crate::server::Asset;

fn sum(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn long(data: &[u8]) -> String {
    let digest = Sha512::digest(data);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn name() -> String {
    format!("tool-1.0-{}.tar.gz", target())
}

/// What a file with checksums is called once something was verified with it.
fn short(file: &str) -> String {
    match file.strip_prefix(&name()) {
        Some(rest) => format!("its {rest}"),
        None => file.to_owned(),
    }
}

fn archive() -> Vec<u8> {
    tar_gz(&[Item::Program("tool", program("1"))])
}

impl Env {
    /// Release something along with other files, where `known` is whether GitHub
    /// has a checksum of it.
    fn summed(&self, known: bool, others: &[(&str, String)]) {
        let mut asset = Asset::new(&name(), archive());

        if !known {
            asset.digest = None;
        }

        let others = others
            .iter()
            .map(|(name, text)| Asset::new(name, text.clone().into_bytes()));

        let assets = others.chain([asset]).collect();
        self.server.release("owner/tool", "v1.0", assets);
    }
}

#[tokio::test]
async fn is_compared_to_checksums() {
    let (name, good) = (name(), sum(&archive()));
    let own = format!("{name}.sha256");
    let other = "0".repeat(64);

    for known in [true, false] {
        for (file, text) in [
            (
                "SHA256SUMS.txt",
                format!("{other}  other.zip\n{good}  {name}\n"),
            ),
            ("tool_1.0_checksums.txt", format!("{good} *{name}\n")),
            (own.as_str(), format!("{good}\n")),
        ] {
            let env = Env::new().await;
            env.summed(known, &[(file, text)]);

            let output = env.ok(&["install", "owner/tool"]).await;
            let expected = format!(", and verified it with {}\n", short(file));
            assert!(output.stderr.contains(&expected), "{output:#?}");
            assert_eq!(env.read(env.path("bin/tool")), program("1"));

            // Only what is installed is kept.
            assert_eq!(env.cached().len(), 1);
        }
    }
}

#[tokio::test]
async fn rejects_wrong_checksums() {
    let name = name();
    let own = format!("{name}.sha256");
    let bad = "0".repeat(64);

    for (known, expected) in [
        (true, "GitHub has another checksum of it"),
        (false, "its checksum differs"),
    ] {
        for (file, text) in [
            ("SHA256SUMS.txt", format!("{bad}  {name}\n")),
            (own.as_str(), bad.clone()),
        ] {
            let env = Env::new().await;
            env.summed(known, &[(file, text)]);

            let output = env.fails(&["install", "owner/tool"], expected).await;
            let expected = format!("is not what {file} says it should be");
            assert!(output.stderr.contains(&expected), "{output:#?}");
            assert!(env.cached().is_empty());
            assert!(env.bin().is_empty());

            // It is up to the user if they know better.
            env.ok(&["recipe", "disable", "checksums"]).await;
            env.ok(&["install", "owner/tool"]).await;
        }
    }
}

/// Having checksums of something else is the same as not having any.
#[tokio::test]
async fn ignores_other_checksums() {
    let name = name();
    let own = format!("{name}.sha256");
    let bad = "0".repeat(64);

    for (file, text) in [
        ("SHA256SUMS.txt", format!("{bad}  other.zip\n")),
        ("SHA256SUMS.txt", String::from("sums")),
        ("SHA512SUMS", format!("{bad}  {name}\n")),
        ("B3SUMS", format!("{bad}  {name}\n")),
        // Of the program in the archive.
        (own.as_str(), format!("{bad}  target/release/tool\n")),
    ] {
        let env = Env::new().await;
        env.summed(false, &[(file, text)]);
        let output = env.ok(&["install", "owner/tool"]).await;
        assert!(!output.stderr.contains("verified"), "{output:#?}");
    }

    // One that does not have it does not keep another one from being used.
    let env = Env::new().await;
    let good = format!("{}  {name}\n", sum(&archive()));
    let other = format!("{bad}  other.zip\n");
    env.summed(
        false,
        &[("sha256sum-arm.txt", other), ("sha256sum-x64.txt", good)],
    );
    let output = env.ok(&["install", "owner/tool"]).await;
    let expected = "verified it with sha256sum-x64.txt";
    assert!(output.stderr.contains(expected), "{output:#?}");
}

#[tokio::test]
async fn verifies_what_is_in_the_cache() {
    let env = Env::new().await;
    let good = format!("{}  {}\n", sum(&archive()), name());
    env.summed(true, &[("SHA256SUMS", good)]);
    env.ok(&["install", "owner/tool"]).await;

    let again = &["install", "owner/tool", "--force"];
    let downloads = env.server.downloads();
    let output = env.ok(again).await;
    let expected = format!("Verified {} with SHA256SUMS\n", name());
    assert!(output.stderr.contains(&expected), "{output:#?}");
    assert!(!output.stderr.contains("Downloaded"), "{output:#?}");
    assert_eq!(env.server.downloads(), downloads + 1);

    // It still has the same size.
    let cached = env.fs.list(env.path("cache/stuva/archives")).remove(0);
    env.put(&cached, vec![0; archive().len()]);
    let output = env.ok(again).await;
    assert!(output.stderr.contains("is damaged"), "{output:#?}");
    assert!(output.stderr.contains("Downloaded"), "{output:#?}");
    assert_eq!(env.read(&cached), archive());
    assert_eq!(env.read(env.path("bin/tool")), program("1"));
}

#[tokio::test]
async fn other_algorithms() {
    let name = name();
    let good = long(&archive());
    let bad = "0".repeat(128);
    let own = format!("{name}.sha512");

    for known in [true, false] {
        for (file, good, bad) in [
            (
                "SHA512SUMS",
                format!("{good}  {name}\n"),
                format!("{bad}  {name}\n"),
            ),
            (
                "checksums.txt",
                format!("SHA512 ({name}) = {good}\n"),
                format!("SHA512 ({name}) = {bad}\n"),
            ),
            (&own, good.clone(), bad.clone()),
        ] {
            let env = Env::new().await;
            env.summed(known, &[(file, bad.clone())]);
            let output = env
                .fails(&["install", "owner/tool"], "its checksum differs")
                .await;
            let expected = format!("is not what {file} says it should be");
            assert!(output.stderr.contains(&expected), "{output:#?}");
            assert!(env.cached().is_empty());

            let env = Env::new().await;
            env.summed(known, &[(file, good)]);
            let output = env.ok(&["install", "owner/tool"]).await;
            let expected = format!(", and verified it with {}\n", short(file));
            assert!(output.stderr.contains(&expected), "{output:#?}");

            // What is in the cache is compared to it in the same way.
            let again = &["install", "owner/tool", "--force"];
            let output = env.ok(again).await;
            let expected = format!("Verified {name} with {}\n", short(file));
            assert!(output.stderr.contains(&expected), "{output:#?}");
            env.summed(known, &[(file, bad)]);
            env.fails(again, "its checksum differs").await;
        }
    }
}
