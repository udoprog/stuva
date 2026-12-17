//! Letting programs do some of what only root can.

#![cfg(target_os = "linux")]

use crate::fixtures::{Item, program, tar_gz, target};
use crate::server::Asset;
use crate::{Env, Executable, Way};

const BOTH: &str = "cap_net_admin,cap_net_raw";
const NAMES: &str = "cap_net_admin, cap_net_raw";

impl Env {
    /// An environment with `sudo`.
    async fn with_sudo(way: Way) -> Self {
        let env = Self::with(way).await;
        env.put(env.path("bin/sudo"), "");
        env.fs.set_executable(env.path("bin/sudo"), true).unwrap();
        env
    }

    fn sniffers(&self, version: &str) {
        let name = format!("sniffnet-{version}-{}.tar.gz", target());

        let data = tar_gz(&[
            Item::Program("bin/sniffnet", program(version)),
            Item::Program("bin/other", program("other")),
            Item::Program("bin/run.sh", b"#!/bin/sh\n".to_vec()),
        ]);

        self.server
            .release("owner/sniffnet", version, vec![Asset::new(&name, data)]);
    }

    /// What has been run as root since the last time.
    fn ran(&self) -> Vec<String> {
        let ran = std::mem::take(&mut *self.sudo.ran.lock().unwrap());
        let root = format!("{}/", self.root.display());
        ran.iter().map(|text| text.replace(&root, "")).collect()
    }

    async fn allowed(&self, name: &str) -> String {
        let output = self.ok(&["entry", "info", "sniffnet", name]).await.stdout;
        let line = output.lines().find_map(|l| l.strip_prefix("  allowed   "));
        line.unwrap_or_default().to_owned()
    }
}

/// What is asked before capabilities are given.
const GIVE: &str = "give sniffnet these capabilities?";
/// What is asked before sudo is run.
const RUN: &str = "run it?";

fn gives(what: &str, name: &str) -> String {
    format!("sudo setcap {what}=ep share/stuva/packages/sniffnet/current/bin/{name}")
}

#[tokio::test]
async fn recommended_the_first_time() {
    let env = Env::with_sudo(Way::default()).await;
    env.sniffers("1.0");

    let output = env
        .answer(&["install", "owner/sniffnet"], &[(GIVE, "y")])
        .await;
    assert!(output.ok, "{output:#?}");
    assert_eq!(output.asked, [GIVE]);

    for expected in [
        "Installed sniffnet 1.0",
        "sniffnet might need capabilities to work",
        "  cap_net_raw    see and send anything on the network",
        "  cap_net_admin  change the settings of the network",
        "Running sudo setcap cap_net_admin,cap_net_raw=ep /root/",
        "Gave cap_net_admin, cap_net_raw to sniffnet",
    ] {
        assert!(output.stderr.contains(expected), "{expected}: {output:#?}");
    }

    assert_eq!(env.ran(), [gives(BOTH, "sniffnet")]);
    assert_eq!(env.allowed("sniffnet").await, format!("{NAMES}, as chosen"));
    assert_eq!(env.allowed("other").await, "");
    let output = env.ok(&["info", "sniffnet"]).await.stdout;
    let expected = format!("  allowed   sniffnet: {NAMES}, as chosen\n");
    assert!(output.contains(&expected), "{output}");

    // There is nothing left to do or ask about.
    let output = env.answer(&["install", "owner/sniffnet"], &[]).await;
    assert!(!output.stderr.contains("capabilities"), "{output:#?}");

    // Another version has not been given them, but that they should be is known.
    env.sniffers("2.0");
    let output = env.answer(&["update"], &[(RUN, "")]).await;
    assert!(output.ok, "{output:#?}");
    assert_eq!(output.asked, [RUN]);
    assert_eq!(env.ran(), [gives(BOTH, "sniffnet")]);
    assert_eq!(env.allowed("sniffnet").await, format!("{NAMES}, as chosen"));
}

#[tokio::test]
async fn never_given_without_asking() {
    let env = Env::with_sudo(Way::default()).await;
    env.sniffers("1.0");

    // There is no one to ask.
    let output = env.ok(&["install", "owner/sniffnet"]).await;
    let expected = "use `stuva entry edit sniffnet sniffnet --capabilities cap_net_admin,cap_net_raw` to give it that";
    assert!(output.stderr.contains(expected), "{output:#?}");
    let expected = format!("none, but {NAMES} is recommended");
    assert_eq!(env.allowed("sniffnet").await, expected);

    // Input which ends decides nothing, unlike a no, and says how to choose.
    let install = ["install", "owner/sniffnet", "--force"];
    let output = env.answer(&install, &[]).await;
    assert!(output.ok, "{output:#?}");
    assert_eq!(output.asked, [GIVE]);
    let hints = output.hints();
    let instead = "use `stuva entry edit sniffnet sniffnet --capabilities cap_net_admin,cap_net_raw` to give it that, or `stuva entry edit sniffnet sniffnet --no-capabilities` to not be told again";
    assert_eq!(
        hints.iter().filter(|h| **h == instead).count(),
        1,
        "{output:#?}"
    );
    assert_eq!(env.allowed("sniffnet").await, expected);

    // So it is asked again.
    let output = env.answer(&install, &[(GIVE, "")]).await;
    assert_eq!(output.asked, [GIVE]);
    assert!(
        output.stderr.contains("if you change your mind"),
        "{output:#?}"
    );
    assert_eq!(env.allowed("sniffnet").await, "none, as chosen");

    for args in [&install[..], &["update"]] {
        let output = env.answer(args, &[(GIVE, "y")]).await;
        assert!(output.ok, "{output:#?}");
        assert!(!output.stderr.contains("capabilities"), "{output:#?}");
        env.sniffers("2.0");
    }

    assert!(env.ran().is_empty());

    // It can be asked about again.
    env.ok(&["entry", "edit", "sniffnet", "sniffnet", "--reset"])
        .await;
    let output = env
        .answer(&["install", "owner/sniffnet"], &[(GIVE, "y")])
        .await;
    assert!(output.ok, "{output:#?}");
    assert_eq!(env.ran(), [gives(BOTH, "sniffnet")]);
}

#[tokio::test]
async fn recipes_can_recommend_others() {
    let env = Env::with_sudo(Way::default()).await;
    env.sniffers("1.0");
    env.ok(&["recipe", "disable", "capabilities"]).await;
    env.put(
        env.path("recipe.toml"),
        "description = \"d\"\n[[files]]\nis = \"privileged\"\nmatch = [\"oth*\"]\ncapabilities = [\"cap_sys_nice\"]\n",
    );
    env.ok(&["recipe", "edit", "mine", "--from", "recipe.toml"])
        .await;

    let question = "give other these capabilities?";
    let output = env
        .answer(&["install", "owner/sniffnet"], &[(question, "y")])
        .await;
    assert!(output.ok, "{output:#?}");
    assert_eq!(env.ran(), [gives("cap_sys_nice", "other")]);
}

#[tokio::test]
async fn chosen_by_hand() {
    let env = Env::with_sudo(Way::default()).await;
    env.sniffers("1.0");
    env.ok(&["install", "owner/sniffnet"]).await;

    let edit = |name: &'static str, option: &'static [&'static str]| {
        [&["entry", "edit", "sniffnet", name][..], option].concat()
    };

    // No one is there to give a password, so this is left to the user.
    let give = edit("other", &["--capabilities", "CAP_SYS_NICE"]);
    let output = env.ok(&give).await;
    let expected = "use this to change that: sudo setcap cap_sys_nice=ep /root/";
    assert!(output.stderr.contains(expected), "{output:#?}");
    let expected = "cap_sys_nice, as chosen, but it has not been given that";
    assert_eq!(env.allowed("other").await, expected);

    // It is how to try again as well.
    *env.sudo.fails.lock().unwrap() = true;
    let output = env.answer(&give, &[]).await;
    assert!(!output.ok, "{output:#?}");
    assert!(output.stderr.contains("to try again"), "{output:#?}");
    *env.sudo.fails.lock().unwrap() = false;
    let output = env.answer(&give, &[]).await;
    assert!(output.ok, "{output:#?}");
    assert_eq!(
        env.ran(),
        [
            gives("cap_sys_nice", "other"),
            gives("cap_sys_nice", "other")
        ]
    );

    let output = env.answer(&give, &[]).await;
    assert!(output.ok && env.ran().is_empty(), "{output:#?}");

    // What is taken away is asked about if that is not what was asked for.
    let output = env
        .answer(&edit("other", &["--reset"]), &[(RUN, "y")])
        .await;
    assert_eq!(output.asked, [RUN]);
    let takes = "sudo setcap -r share/stuva/packages/sniffnet/current/bin/other";
    assert_eq!(env.ran(), [takes]);
    assert_eq!(env.allowed("other").await, "");

    env.answer(&give, &[]).await;
    let output = env
        .answer(&edit("other", &["--no-capabilities"]), &[])
        .await;
    assert!(
        output
            .stderr
            .contains("Took away the capabilities of other"),
        "{output:#?}"
    );
    assert_eq!(env.ran().pop().unwrap(), takes);

    for (option, expected) in [
        (["run.sh", "cap_net_raw"], "run.sh is not a native program"),
        (["nothing", "cap_net_raw"], "nothing is not an entrypoint"),
    ] {
        let [name, names] = option;
        let args = ["entry", "edit", "sniffnet", name, "--capabilities", names];
        env.fails(&args, expected).await;
    }
}

/// Without hard links the file in use is another one every time.
#[tokio::test]
async fn switching_versions() {
    for (way, again) in [
        (Way::default(), false),
        (
            Way {
                current: Some("copy"),
                ..Way::default()
            },
            true,
        ),
    ] {
        let env = Env::with_sudo(way).await;

        for version in ["1.0", "2.0"] {
            env.sniffers(version);
            let source = format!("owner/sniffnet@{version}");
            let mut args = vec!["install", &source];
            args.extend(way.current.iter().flat_map(|how| ["--current", how]));
            let output = env.answer(&args, &[(GIVE, "y"), (RUN, "y")]).await;
            assert!(output.ok, "{output:#?}");
        }

        assert_eq!(env.ran().len(), 2);
        let output = env.answer(&["use", "sniffnet@1.0"], &[(RUN, "n")]).await;
        assert!(output.ok, "{output:#?}");
        assert!(env.ran().is_empty());
        assert_eq!(
            output.stderr.contains("are not as chosen"),
            again,
            "{output:#?}"
        );
    }
}

#[tokio::test]
async fn trying_it_out() {
    let env = Env::with_sudo(Way::default()).await;
    env.sniffers("1.0");
    let output = env
        .answer(&["install", "owner/sniffnet", "--dry-run"], &[(GIVE, "y")])
        .await;
    assert!(output.ok, "{output:#?}");
    let expected =
        "Dry run: This would be run as root: sudo setcap cap_net_admin,cap_net_raw=ep /root/";
    assert!(output.stderr.contains(expected), "{output:#?}");
    assert!(env.ran().is_empty());
}
