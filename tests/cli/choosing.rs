//! Choosing what programs for Windows are run with, and where they keep their
//! files.

use std::path::Path;

use crate::wine::gamer;
use crate::{Env, release_vodka};

const INSTALL: &[&str] = &["install", "owner/vodka", "--platform", "windows"];
const OWN: &str = "/root/share/stuva/prefixes/vodka";
const HOTFIX: &str = "/root/share/Steam/steamapps/common/Proton Hotfix/proton";

async fn with_vodka() -> Env {
    let env = gamer().await;
    release_vodka(&env, "0.6.1", 1);
    env.ok(&[INSTALL, &["--desktop"]].concat()).await;
    env
}

impl Env {
    async fn edit(&self, name: &str, args: &[&str]) -> String {
        let args = [&["entry", "edit", name], args].concat();
        let output = self.ok(&args).await;
        self.verifies().await;
        output.stderr
    }

    /// What a program is run with according to the script for it: its prefixes
    /// for Wine and Proton, and what was chosen.
    fn runs_with(&self, name: &str) -> [String; 3] {
        let script = format!("bin/{name}");
        ["wine_prefix", "proton_prefix", "chosen"].map(|name| self.finds(&script, name))
    }

    async fn shows(&self, name: &str, expected: &str) {
        let output = self.ok(&["entry", "info", name]).await.stdout;
        assert!(output.contains(expected), "{output}");
    }
}

fn own() -> [String; 2] {
    ["wine", "proton"].map(|kind| format!("{OWN}/{kind}"))
}

#[tokio::test]
async fn is_remembered() {
    let env = with_vodka().await;
    let [wine, proton] = own();
    let default = [wine.clone(), proton.clone(), String::new()];
    assert_eq!(env.runs_with("vodka-launcher"), default);

    let prefix = env.path("my games/it");
    let prefix = prefix.to_str().unwrap().to_owned();
    let args = ["--wine", "Proton-Hotfix", "--prefix", "my games/it"];
    let text = env.edit("vodka-launcher", &args).await;
    let expected = "Changed vodka-launcher in vodka 0.6.1, which runs vodka-launcher.exe with proton-hotfix and is in the menu\n";
    assert!(text.contains(expected), "{text}");

    // Nothing is created before it is needed.
    assert!(!env.exists(&prefix));

    let chosen = [prefix.clone(), prefix.clone(), HOTFIX.to_owned()];
    assert_eq!(env.runs_with("vodka-launcher"), chosen);
    assert_eq!(env.runs_with("vodka"), default);

    // What is in the menu goes through the same script.
    let entry = env.text("share/applications/vodka-launcher.desktop");
    assert!(entry.contains("/root/bin/vodka-launcher"), "{entry}");

    // Whatever happens to its versions.
    release_vodka(&env, "0.7.0", 2);
    env.ok(&["update"]).await;
    assert_eq!(env.runs_with("vodka-launcher"), chosen);
    env.ok(&["use", "vodka@0.6.1"]).await;
    assert_eq!(env.runs_with("vodka-launcher"), chosen);
    env.ok(&[INSTALL, &["--force"]].concat()).await;
    assert_eq!(env.runs_with("vodka-launcher"), chosen);

    // Or to its name.
    env.edit("vodka-launcher", &["--as", "start", "--title", "T"])
        .await;
    assert_eq!(env.runs_with("start"), chosen);
    assert!(env.text("bin/start").contains("stuva entry edit start"));
    assert!(env.edit("start", &args).await.contains("already is like"));

    // Each goes back on its own.
    env.edit("start", &["--no-wine"]).await;
    let only_prefix = [prefix.clone(), prefix, String::new()];
    assert_eq!(env.runs_with("start"), only_prefix);
    env.edit("start", &["--wine", "proton", "--no-prefix"])
        .await;
    let only_wine = [wine, proton, String::from("proton")];
    assert_eq!(env.runs_with("start"), only_wine);
    let text = env.edit("start", &["--no-prefix"]).await;
    assert!(text.contains("already is like that"), "{text}");
    env.shows("start", "  title     T, as chosen\n").await;

    let text = env.edit("start", &["--reset", "--wine", "wine"]).await;
    assert!(text.contains("Reset start to vodka-launcher"), "{text}");
    assert_eq!(env.runs_with("vodka-launcher")[2], "wine");
    env.edit("vodka-launcher", &["--reset"]).await;
    assert_eq!(env.runs_with("vodka-launcher"), default);
}

#[tokio::test]
async fn is_shown() {
    let mut env = with_vodka().await;
    let [wine, proton] = own();
    let unused = "(not used yet)";

    let found =
        format!("  wine      wine, as found (/root/bin/wine)\n  prefix    {wine} {unused}\n");
    env.shows("vodka", &found).await;

    let indented = |text: &str| {
        text.replace("  wine  ", "      wine  ")
            .replace("  prefix  ", "      prefix  ")
    };
    let output = env.ok(&["info", "vodka"]).await.stdout;
    let expected = format!(
        "  run with\n    vodka, vodka-launcher\n{}  prefixes\n",
        indented(&found)
    );
    assert!(output.contains(&expected), "{output}");

    env.edit("vodka", &["--wine", "proton"]).await;
    let experimental = "/root/share/Steam/steamapps/common/Proton - Experimental/proton";
    let best = format!(
        "  wine      proton, as chosen, which finds proton-experimental-fa7047 ({experimental})\n  prefix    {proton} {unused}\n"
    );
    env.shows("vodka", &best).await;

    env.fs.create_dir_all(env.path("mine")).unwrap();
    env.edit("vodka", &["--wine", HOTFIX, "--prefix", "mine"])
        .await;
    let both = format!(
        "  wine      proton-hotfix, as chosen ({HOTFIX})\n  prefix    /root/mine, as chosen\n"
    );
    env.shows("vodka", &both).await;

    let output = env.ok(&["info", "vodka"]).await.stdout;
    let expected = format!(
        "  run with\n    vodka\n{}    vodka-launcher\n{}  prefixes\n    wine      {wine} {unused}\n    proton    {proton} {unused}\n",
        indented(&both),
        indented(&found)
    );
    assert!(output.contains(&expected), "{output}");

    for hint in [
        "    choose which Wine or Proton a program is run with\n      stuva entry edit <NAME> --wine <wine|proton|NAME|PATH>\n",
        "    stop running a program with the Wine or Proton that you chose\n      stuva entry edit vodka --no-wine\n",
        "    choose where a program keeps its files, which is its Wine prefix\n      stuva entry edit <NAME> --prefix <DIR>\n",
        "    stop using the Wine prefix that you chose for a program\n      stuva entry edit vodka --no-prefix\n",
    ] {
        assert!(output.contains(hint), "{output}");
    }

    // One that stuva would not find by itself, with and without a name.
    let other = env.runnable(env.path("opt/wine-11/bin/wine"));
    env.edit("vodka", &["--wine", "opt/wine-11/bin/wine"]).await;
    env.shows("vodka", &format!("  wine      {other}, as chosen\n"))
        .await;
    env.ok(&["wine", "add", &other]).await;
    let named = format!("  wine      wine-11, as chosen ({other})\n");
    env.shows("vodka", &named).await;

    // These go before it, but are not what it is run with from the menu.
    env.vars = vec![
        ("STUVA_WINE", String::from("proton")),
        ("STUVA_PREFIX", String::from("/once")),
    ];
    let output = env.ok(&["entry", "info", "vodka"]).await;
    assert!(output.stdout.contains(&named), "{output:#?}");

    for expected in [
        "STUVA_WINE is set to proton, which goes before the Wine or Proton that is shown",
        "STUVA_PREFIX is set to /once, which goes before the prefix that is shown",
    ] {
        assert!(output.stderr.contains(expected), "{output:#?}");
    }
}

#[tokio::test]
async fn nothing_else_is_used_if_it_is_gone() {
    let env = with_vodka().await;
    let wine = env.runnable(env.path("opt/wine-11/bin/wine"));
    env.ok(&["wine", "add", &wine]).await;
    env.edit("vodka", &["--wine", "wine-11"]).await;
    env.edit("vodka-launcher", &["--wine", "proton-hotfix"])
        .await;

    // It can still be used by its path once there is no name for it.
    let output = env.ok(&["wine", "remove", "wine-11"]).await;
    let expected = format!("vodka in vodka still is run with {wine}");
    assert!(output.notes().ends_with(&[&expected]), "{output:#?}");
    let hint = "use `stuva entry edit vodka --wine <wine|proton|NAME|PATH>` to change that";
    assert_eq!(output.hints(), [hint]);
    assert!(!output.stderr.contains("vodka-launcher"), "{output:#?}");
    assert_eq!(env.runs_with("vodka")[2], wine);
    env.verifies().await;

    env.remove(&wine);
    env.remove(HOTFIX);
    let gone = |path: &str| {
        format!("  wine      {path}, as chosen, but there is nothing there that can be run\n")
    };
    env.shows("vodka", &gone(&wine)).await;
    env.shows("vodka-launcher", &gone(HOTFIX)).await;
    let output = env.ok(&["info", "vodka"]).await.stdout;
    assert!(output.contains(&gone(&wine)), "{output}");

    // Changing something else does not change that either.
    env.edit("vodka", &["--title", "Vodka"]).await;
    release_vodka(&env, "0.7.0", 2);
    env.ok(&["update"]).await;
    assert_eq!(env.runs_with("vodka")[2], wine);
    assert_eq!(env.runs_with("vodka-launcher")[2], HOTFIX);

    // Those which are looked for might be there later.
    env.remove("/root/bin/wine");
    let text = env.edit("vodka", &["--wine", "wine"]).await;
    let expected = "vodka can't be run for now, since there is none in your PATH";
    assert!(text.contains(expected), "{text}");
    let expected = "  wine      wine, as chosen, but there is none in your PATH\n";
    env.shows("vodka", expected).await;
}

#[tokio::test]
async fn tells_when_the_prefix_changes() {
    let env = with_vodka().await;
    let [wine, proton] = own();

    let text = env.edit("vodka", &["--wine", "proton"]).await;
    let expected =
        format!("vodka uses the prefix in {proton} from now on, instead of the one in {wine}\n");
    assert!(text.contains(&expected), "{text}");

    // It is the same one for every Proton, and for what is found anyway.
    let text = env.edit("vodka", &["--wine", "proton-hotfix"]).await;
    assert!(!text.contains("uses the prefix"), "{text}");
    let text = env.edit("vodka-launcher", &["--wine", "wine"]).await;
    assert!(!text.contains("uses the prefix"), "{text}");

    env.put(format!("{proton}/pfx/drive_c/save"), b"saved");
    let text = env.edit("vodka", &["--no-wine"]).await;
    let expected = format!(
        "vodka uses the prefix in {wine} from now on, which does not have what was saved on the C: drive before; that still is in {proton}\n"
    );
    assert!(text.contains(&expected), "{text}");

    // Both use the directory that was chosen, but not the same things in it.
    env.put("/root/mine/drive_c/save", b"saved");
    let text = env.edit("vodka", &["--prefix", "mine"]).await;
    assert!(text.contains("uses the prefix in /root/mine"), "{text}");
    assert!(!text.contains("has been used with"), "{text}");
    let text = env.edit("vodka", &["--wine", "proton"]).await;
    assert!(!text.contains("uses the prefix"), "{text}");
    assert!(
        text.contains("/root/mine has been used with Wine"),
        "{text}"
    );
    let text = env.edit("vodka", &["--title", "Vodka"]).await;
    assert!(!text.contains("has been used"), "{text}");

    env.put("/root/other/pfx/drive_c/save", b"saved");
    let args = ["--wine", "wine", "--prefix", "/root/other"];
    let text = env.edit("vodka", &args).await;
    let expected = "/root/other has been used with Proton";
    assert!(text.contains(expected), "{text}");

    assert_eq!(env.read("/root/other/pfx/drive_c/save"), b"saved");
    assert_eq!(env.read(format!("{proton}/pfx/drive_c/save")), b"saved");
}

#[tokio::test]
async fn a_prefix_that_was_chosen_is_never_removed() {
    let env = with_vodka().await;
    env.edit("vodka", &["--prefix", "games/vodka"]).await;
    let args = ["entry", "add", "vodka", "vodka.exe", "--as", "other"];
    env.ok(&[&args[..], &["--prefix", "/root/more"]].concat())
        .await;
    assert_eq!(env.runs_with("other")[0], "/root/more");

    let saves = ["games/vodka/drive_c/save", "more/pfx/drive_c/save"].map(|path| env.path(path));
    let are_there = || saves.iter().all(|path| env.read(path) == b"saved");

    for path in &saves {
        env.put(path, b"saved");
    }
    env.put(format!("{OWN}/wine/drive_c/save"), b"saved");

    env.edit("other", &["--no-prefix"]).await;
    env.edit("other", &["--prefix", "more"]).await;
    env.ok(&["entry", "remove", "other"]).await;
    assert!(are_there());

    release_vodka(&env, "0.7.0", 2);
    env.ok(&["update"]).await;
    env.configure("keep_versions = 1\n");
    env.ok(&["prune"]).await;
    assert!(are_there());

    let output = env.ok(&["remove", "vodka", "--force"]).await;
    assert!(output.stderr.contains(OWN), "{output:#?}");
    assert!(!env.exists(OWN));
    assert!(are_there());

    // It is forgotten along with the rest of what was chosen.
    env.ok(INSTALL).await;
    assert_eq!(env.runs_with("vodka")[0], own()[0]);
}

#[tokio::test]
async fn refuses_prefixes_that_would_be_removed() {
    let env = with_vodka().await;
    let before = env.runs_with("vodka");
    env.put("/root/file", b"");
    let link = env.path("link");
    env.fs
        .symlink(Path::new("/root/share/stuva/prefixes"), &link)
        .unwrap();
    let looping = env.path("loop");
    env.fs.symlink(&looping, &looping).unwrap();

    let inside = "is in the directory of stuva";

    for (path, expected) in [
        ("share/stuva", inside),
        ("share/stuva/prefixes/vodka/wine", inside),
        ("/root/share/stuva/prefixes/other", inside),
        ("bin/../share/./stuva/x", inside),
        ("missing/../share/stuva/x", inside),
        ("link", inside),
        ("link/vodka/wine", inside),
        ("link/../packages/vodka", inside),
        ("loop", "/root/loop is not a directory"),
        ("file", "/root/file is not a directory"),
        ("file/prefix", "/root/file/prefix can't be a directory"),
    ] {
        let args = ["entry", "edit", "vodka", "--prefix", path];
        env.fails(&args, expected).await;
    }

    assert_eq!(env.runs_with("vodka"), before);

    for (path, expected) in [
        ("share/stuva-games", "/root/share/stuva-games"),
        ("./a/./b/", "/root/a/b"),
        ("bin/../c", "/root/c"),
        ("link/../../d", "/root/share/d"),
    ] {
        env.edit("vodka", &["--prefix", path]).await;
        assert_eq!(env.runs_with("vodka")[0], expected, "{path}");
    }
}

#[tokio::test]
async fn refuses_what_is_not_there() {
    let env = with_vodka().await;
    env.put("/root/opt/wine-11/bin/wine", b"");

    for (wine, expected, hints) in [
        ("other", "there is no Wine or Proton called other", &[][..]),
        (
            "proton-experimental",
            "does not tell which one it is",
            &["use one of these names instead"],
        ),
        ("./other", "there is nothing at /root/other", &[]),
        (
            "opt/wine-11",
            "is a directory",
            &["use the `wine` or `proton` in it"],
        ),
        (
            "opt/wine-11/bin/wine",
            "is not something that can be run",
            &[],
        ),
    ] {
        let args = ["entry", "edit", "vodka", "--wine", wine];
        env.fails_hinting(&args, expected, hints).await;
    }

    assert_eq!(env.runs_with("vodka")[2], "");
}

#[tokio::test]
async fn is_only_for_what_uses_wine() {
    let env = gamer().await;
    env.kit("1.0", &["tools/run", "extra/app.exe"]);
    env.ok(&["install", "owner/kit", "--stow"]).await;
    let add = |name| ["entry", "add", "kit", "tools/run", "--as", name];

    for (option, value) in [("--wine", "wine"), ("--prefix", "mine")] {
        let expected = format!("{option} is for what is run through Wine, while run links to");
        env.fails(&[&add("run")[..], &[option, value]].concat(), &expected)
            .await;
    }

    assert!(env.commands().iter().all(|name| name == "wine"));
    env.ok(&add("run")).await;
    let edit = ["entry", "edit", "run"];
    let both = ["--wine", "wine", "--prefix", "mine"];
    let expected = "--wine and --prefix are for what is run through Wine";
    env.fails(&[&edit[..], &both].concat(), expected).await;
    let output = env.ok(&["entry", "info", "run"]).await.stdout;
    assert!(!output.contains("wine  "), "{output}");

    // It is there for when it is run through Wine again.
    let args = ["entry", "add", "kit", "extra/app.exe", "--no-desktop"];
    env.ok(&[&args[..], &both].concat()).await;
    let chosen = ["/root/mine", "/root/mine", "wine"];
    assert_eq!(env.runs_with("app"), chosen);
    let edit = ["entry", "edit", "app", "--kind"];
    let output = env.ok(&[&edit[..], &["link"]].concat()).await;
    let expected = "app is not run through Wine, so what was chosen for that is not used";
    assert!(output.stderr.contains(expected), "{output:#?}");
    env.ok(&[&edit[..], &["wine"]].concat()).await;
    assert_eq!(env.runs_with("app"), chosen);
}

/// Scripts of a package choose what to run with, but not where.
#[tokio::test]
#[cfg(target_os = "linux")]
async fn scripts_only_have_a_prefix() {
    let env = gamer().await;
    crate::scripts::release_larp(&env, "v1.0", &["linux"]);
    crate::scripts::install_larp(&env, "owner/larp").await;
    let edit = ["entry", "edit", "larp"];

    let expected = "larp is a script which chooses what to run with on its own";
    env.fails(&[&edit[..], &["--wine", "wine"]].concat(), expected)
        .await;

    env.put("/root/mine/pfx/drive_c/save", b"saved");
    let output = env.ok(&[&edit[..], &["--prefix", "mine"]].concat()).await;
    let expected = "larp uses the prefix in /root/mine from now on";
    assert!(output.stderr.contains(expected), "{output:#?}");
    assert!(!output.stderr.contains("has been used"), "{output:#?}");
    assert_eq!(env.finds("bin/larp", "wine_prefix"), "/root/mine");
    env.verifies().await;

    let output = env.ok(&["entry", "info", "larp"]).await.stdout;
    let expected = "  wine      up to the script\n  prefix    /root/mine, as chosen\n";
    assert!(output.contains(expected), "{output}");
    assert!(!output.contains("--wine"), "{output}");
    assert!(output.contains("--no-prefix"), "{output}");
}

/// What nothing has been chosen for is run with the default, which is kept with
/// everything else that is chosen for stuva as a whole.
#[tokio::test]
async fn default_goes_after_what_is_chosen() {
    let env = with_vodka().await;
    let [wine, proton] = own();
    env.edit("vodka-launcher", &["--wine", "wine"]).await;
    assert_eq!(env.setting("wine").await, "-  default");

    let output = env.ok(&["wine", "default"]).await;
    assert_eq!(output.stdout, "", "{output:#?}");
    assert!(
        output.stderr.contains("Nothing has been chosen"),
        "{output:#?}"
    );

    let output = env.ok(&["wine", "default", "Proton-Hotfix"]).await;
    let expected = "proton-hotfix is the default for programs for Windows\n";
    assert!(output.told(expected), "{output:#?}");
    let chosen = [wine.clone(), proton.clone(), HOTFIX.to_owned()];
    assert_eq!(env.runs_with("vodka"), chosen);
    let edit = "stuva wine default <wine|proton|NAME|PATH>";
    assert_eq!(env.finds("bin/vodka", "edit"), edit);
    assert_eq!(env.runs_with("vodka-launcher")[2], "wine");
    env.verifies().await;
    env.shows("vodka", "  wine      proton-hotfix, as the default (")
        .await;

    // Where paths are like everywhere else in the database.
    let expected = "\"stuva://data/Steam/steamapps/common/Proton Hotfix/proton\"  chosen";
    assert_eq!(env.setting("wine").await, expected);

    let listed = env.ok(&["wine", "list"]).await;
    let default = listed.stdout.lines().filter(|line| line.starts_with('*'));
    let default = default.collect::<Vec<_>>();
    assert!(
        matches!(default[..], [line] if line.starts_with("*  proton-hotfix ")),
        "{listed:#?}"
    );
    assert!(
        listed
            .stderr
            .contains("proton-hotfix is used since it is the default")
    );

    let output = env.ok(&["wine", "default"]).await;
    assert!(output.stdout.starts_with("proton-hotfix, as the default ("));
    let output = env.ok(&["wine", "default", "proton-hotfix"]).await;
    assert!(
        output.told("proton-hotfix already is the default\n"),
        "{output:#?}"
    );

    // Whatever happens to its versions.
    release_vodka(&env, "0.7.0", 2);
    env.ok(&["update"]).await;
    assert_eq!(env.runs_with("vodka"), chosen);

    // Not even the variable changes what is in the scripts.
    let mut env = env;
    env.vars = vec![("STUVA_WINE", String::from("wine"))];
    let output = env.ok(&["wine", "default", "proton"]).await;
    assert!(
        output
            .stderr
            .contains("STUVA_WINE is set, which goes before the default")
    );
    assert_eq!(env.runs_with("vodka")[2], "proton");
    assert_eq!(env.setting("wine").await, "\"wine\"  STUVA_WINE");
    env.vars = Vec::new();

    let output = env.ok(&["wine", "default", "--reset"]).await;
    let expected = "Programs for Windows are run with what is found\n";
    assert!(output.told(expected), "{output:#?}");
    assert_eq!(env.runs_with("vodka"), [wine, proton, String::new()]);
    assert_eq!(env.setting("wine").await, "-  default");
    assert_eq!(env.runs_with("vodka-launcher")[2], "wine");
    env.verifies().await;
}
