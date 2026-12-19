//! The Wine prefixes of programs for Windows.

use crate::test_memory::MemoryExt;
use std::path::{Path, PathBuf};

use terrarium::Kind;

use crate::{Env, release_vodka};

const INSTALL: &[&str] = &["install", "owner/vodka", "--platform", "windows"];

impl Env {
    fn prefix(&self, path: &str) -> PathBuf {
        self.path("share/stuva/prefixes").join(path)
    }

    fn symlink(&self, target: impl AsRef<Path>, path: impl AsRef<Path>) {
        self.fs.symlink(target.as_ref(), path.as_ref()).unwrap();
    }

    /// Do what Wine does the first time that it runs something, and then save
    /// something. Returns everything that is in the prefixes.
    fn play(&self) -> Vec<PathBuf> {
        self.put(self.path("documents/mine"), b"mine");
        self.put(self.prefix("vodka/wine/drive_c/save"), b"saved");
        self.put(self.prefix("vodka/proton/pfx/drive_c/save"), b"saved");

        let devices = self.prefix("vodka/wine/dosdevices");
        self.fs.create_dir_all(&devices).unwrap();
        self.symlink("../drive_c", devices.join("c:"));
        self.symlink("/", devices.join("z:"));
        self.symlink(
            self.path("documents"),
            self.prefix("vodka/wine/drive_c/Documents"),
        );

        self.saved()
    }

    fn saved(&self) -> Vec<PathBuf> {
        self.fs.list(self.prefix("vodka"))
    }
}

#[tokio::test]
async fn belong_to_the_package() {
    let env = Env::new().await;
    release_vodka(&env, "0.6.1", 1);
    env.ok(&[INSTALL, &["--no-desktop"]].concat()).await;

    let shared = || {
        ["bin/vodka", "bin/vodka-launcher"].iter().all(|path| {
            let finds = |name| PathBuf::from(env.finds(path, name));

            finds("wine_prefix") == env.prefix("vodka/wine")
                && finds("proton_prefix") == env.prefix("vodka/proton")
        })
    };

    assert!(shared());

    let before = env.play();
    assert_eq!(before.len(), 5);

    // Whatever happens to its versions.
    for version in ["0.7.0", "0.8.0", "0.9.0"] {
        release_vodka(&env, version, 2);
        env.ok(&["update"]).await;
        assert!(shared());
        assert_eq!(env.saved(), before);
    }

    assert!(!env.exists(env.package("vodka/0.7.0")));
    env.ok(&["use", "vodka@0.8.0"]).await;
    assert!(shared());
    env.configure("keep_versions = 1\n");
    env.ok(&["prune"]).await;
    assert_eq!(env.ok(&["verify"]).await.stdout, "vodka 0.8.0: ok\n");

    env.ok(&[INSTALL, &["--force"]].concat()).await;
    let output = env.ok(&["remove", "vodka@0.9.0"]).await;
    assert!(!output.stderr.contains("prefix"), "{output:#?}");
    assert_eq!(env.saved(), before);

    // It goes along with the last one.
    let output = env.ok(&["remove", "vodka@0.8.0"]).await;
    let expected = format!(
        "Removed vodka 0.8.0 and its Wine prefix in {}\n",
        env.prefix("vodka").display()
    );
    assert!(output.told(&expected), "{output:#?}");
    assert!(!env.exists(env.prefix("vodka")));
    assert_eq!(env.read(env.path("documents/mine")), b"mine");
    assert!(env.exists(env.path("config/stuva/config.toml")));
}

#[tokio::test]
async fn are_left_alone_unless_removed() {
    let env = Env::new().await;
    release_vodka(&env, "0.6.1", 1);
    env.ok(INSTALL).await;
    let before = env.play();

    let changed = env.package("vodka/0.6.1/settings.ini");
    env.put(&changed, b"mine");
    env.fails_hinting(&["remove", "vodka"], "", &["use --force to remove it"])
        .await;
    assert_eq!(env.saved(), before);
    env.remove(&changed);

    // Wherever it fails, since nothing can be brought back, up until the
    // prefix itself is being removed, which is last and only told of.
    let mut failures = 0;

    for after in 0.. {
        let _ = env.fs.fail(after, 1);
        let output = env.run(&["remove", "vodka"]).await;
        let failed = env.fs.fail(0, 0);

        if output.ok {
            assert!(!env.exists(env.prefix("vodka")), "{after}: {output:#?}");

            // Some failures are of no consequence, like that of creating a
            // directory which is already there.
            assert!(failed, "{after}: nothing failed before the prefix");
            env.ok(&[INSTALL, &["--force"]].concat()).await;
            assert_eq!(env.play(), before, "{after}");
            continue;
        }

        if output
            .stderr
            .contains("was removed, but not its Wine prefix")
        {
            break;
        }

        failures += 1;
        assert_eq!(env.saved(), before, "{after}: {output:#?}");
        env.ok(&[INSTALL, &["--force"]].concat()).await;
    }

    assert!(failures > 3, "{failures}");
}

#[tokio::test]
async fn links_are_not_followed() {
    let env = Env::new().await;
    release_vodka(&env, "0.6.1", 1);

    // One of them has been moved elsewhere, and then all of them.
    for (link, path) in [("vodka/wine", "wine/save"), ("vodka", "save")] {
        env.ok(INSTALL).await;

        let elsewhere = env.path("elsewhere");
        env.put(elsewhere.join(path), b"saved");
        let link = env.prefix(link);
        env.fs.create_dir_all(link.parent().unwrap()).unwrap();
        env.symlink(&elsewhere, &link);

        let output = env.ok(&["remove", "vodka"]).await;
        assert!(env.fs.symlink_metadata(&link).is_err());
        assert_eq!(env.read(elsewhere.join(path)), b"saved");

        if link == env.prefix("vodka") {
            let expected = format!(
                "but not its Wine prefix which is a link to {}",
                elsewhere.display()
            );
            assert!(output.stderr.contains(&expected), "{output:#?}");
        }
    }

    let metadata = env.fs.symlink_metadata(env.prefix("")).unwrap();
    assert_eq!(metadata.kind(), Kind::Dir);
}

#[tokio::test]
async fn are_shown() {
    let env = Env::new().await;
    release_vodka(&env, "0.6.1", 1);
    env.release("tool", "1.0");
    env.ok(INSTALL).await;
    env.ok(&["install", "owner/tool"]).await;

    let text = |wine: &str, proton: &str| {
        format!(
            "  prefixes\n    wine      {}{wine}\n    proton    {}{proton}\n\n  0.6.1 (in use)\n",
            env.prefix("vodka/wine").display(),
            env.prefix("vodka/proton").display()
        )
    };

    let unused = " (not used yet)";
    let output = env.ok(&["info", "vodka"]).await;
    assert!(output.stdout.contains(&text(unused, unused)), "{output:#?}");

    env.put(env.prefix("vodka/wine/system.reg"), b"");
    let output = env.ok(&["info", "vodka@0.6.1"]).await;
    assert!(output.stdout.contains(&text("", unused)), "{output:#?}");

    // Only what is run through Wine has any.
    let output = env.ok(&["info", "tool"]).await;
    assert!(!output.stdout.contains("prefix"), "{output:#?}");
    let output = env.ok(&["remove", "tool"]).await;
    assert!(!output.stderr.contains("prefix"), "{output:#?}");
}
