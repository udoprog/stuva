//! What is told about what commands change.

use crate::editing::ENTRY;
use crate::{Env, Output, release_vodka};

const TOOL: &[&str] = &["bin/tool", "bin/other", ENTRY];

/// Make sure that the last thing that was done is `done`, and that `expected` is
/// what is told to be different because of it.
#[track_caller]
fn tells(output: &Output, done: &str, expected: &str) {
    let notes = output.notes();
    let last = notes.last().unwrap_or_else(|| panic!("{output:#?}"));
    let (first, details) = split(last);
    assert!(first.contains(done), "{output:#?}");
    assert_eq!(details, expected, "{output:#?}");
}

/// What a note starts with, and its details as lines.
fn split(note: &str) -> (&str, String) {
    match note.split_once('\n') {
        Some((first, details)) => (first, format!("{details}\n")),
        None => (note, String::new()),
    }
}

async fn installed() -> Env {
    let env = Env::new().await;
    env.tool("1.0", TOOL);
    env.ok(&["install", "owner/tool"]).await;
    env
}

async fn run(env: &Env, args: &[&str]) -> Output {
    env.ok(args).await
}

#[tokio::test]
async fn installing() {
    let env = Env::new().await;
    env.tool("1.0", TOOL);
    env.put(env.path("bin/other"), b"mine\n");

    let output = run(&env, &["install", "owner/tool", "--force"]).await;
    let expected = "  changed link /root/bin/other
    - a file of 5 B
    + ../share/stuva/packages/tool/current/bin/other
  created link /root/bin/tool
  created desktop entry /root/share/applications/org.example.Tool.desktop
";
    tells(&output, "Installed tool 1.0", expected);

    let output = run(&env, &["install", "owner/tool"]).await;
    tells(&output, "already installed", "");

    let output = run(&env, &["install", "owner/tool", "--stow"]).await;
    let expected = "  stow: no -> yes
  removed link /root/bin/other
  removed link /root/bin/tool
  removed desktop entry /root/share/applications/org.example.Tool.desktop
";
    tells(&output, "Changed how tool 1.0 is exposed", expected);

    let args = ["install", "owner/tool", "--entry", "o=bin/other"];
    let output = run(&env, &args).await;
    let expected = "  entrypoint o: none -> bin/other\n  created link /root/bin/o\n";
    tells(&output, "Added o to tool 1.0", expected);
}

#[tokio::test]
async fn updating_and_switching() {
    let env = installed().await;

    // Everything goes through the same path, so there is nothing to tell.
    env.tool("2.0", TOOL);
    tells(&run(&env, &["update"]).await, "up from 1.0", "");

    let output = run(&env, &["use", "tool@1.0"]).await;
    tells(&output, "Using tool 1.0", "  version: 2.0 -> 1.0\n");
    let output = run(&env, &["use", "tool@1.0"]).await;
    tells(&output, "Using tool 1.0", "");

    env.ok(&["entry", "edit", "tool", "other", "--as", "o"])
        .await;
    env.tool("3.0", &["bin/tool", ENTRY]);
    let output = run(&env, &["update", "--allow-missing", "o"]).await;
    let notes = output.notes();
    let installed = notes
        .iter()
        .find(|note| note.starts_with("Installed tool 3.0"));
    let installed = installed.unwrap_or_else(|| panic!("{output:#?}"));
    let expected = "  entrypoint o: bin/other -> none\n  removed link /root/bin/o\n";
    let (_, details) = split(installed);
    assert!(details.starts_with(expected), "{output:#?}");
}

#[tokio::test]
async fn generated_text() {
    let env = installed().await;

    // What is in it is not to be trusted.
    let args = ["entry", "edit", "tool", "tool", "--title", "T\x1b[1m"];
    let output = run(&env, &args).await;
    let expected = "  title of tool: default -> T\u{fffd}[1m
  changed desktop entry /root/share/applications/org.example.Tool.desktop
    @@ -1,7 +1,6 @@
      # stuva-package: tool
      [Desktop Entry]
    - Name=Tool
    - Name[sv]=Verktyg
    + Name=T\u{fffd}[1m
      Icon=tool
      Exec=/root/bin/tool --new %U
      MimeType=text/plain;
";
    tells(&output, "Changed tool", expected);

    let output = run(&env, &["entry", "edit", "tool", "tool", "--as", "t"]).await;
    let expected = "  name of tool: tool -> t
  changed desktop entry /root/share/applications/org.example.Tool.desktop
    @@ -2,9 +2,9 @@
      [Desktop Entry]
      Name=T\u{fffd}[1m
      Icon=tool
    - Exec=/root/bin/tool --new %U
    + Exec=/root/bin/t --new %U
      MimeType=text/plain;

      [Desktop Action x]
      Name=X
    - Exec=/root/bin/tool x
    + Exec=/root/bin/t x
  created link /root/bin/t
  removed link /root/bin/tool
";
    tells(&output, "Changed tool to t", expected);

    let output = run(&env, &["entry", "edit", "tool", "t", "--no-desktop"]).await;
    let expected = "  desktop of t: yes -> no
  removed desktop entry /root/share/applications/org.example.Tool.desktop
";
    tells(&output, "Changed t", expected);

    let output = run(&env, &["entry", "edit", "tool", "t", "--reset"]).await;
    let expected = "  name of t: t -> tool
  desktop of tool: no -> yes
  title of tool: T\u{fffd}[1m -> default
  created link /root/bin/tool
  created desktop entry /root/share/applications/org.example.Tool.desktop
  removed link /root/bin/t
";
    tells(&output, "Reset t to tool", expected);
}

#[tokio::test]
async fn links() {
    let env = installed().await;

    let args = ["entry", "add", "tool", "bin/other", "--as", "o"];
    let expected = "  entrypoint o: none -> bin/other\n  created link /root/bin/o\n";
    tells(&run(&env, &args).await, "Added o", expected);

    let args = ["entry", "edit", "tool", "o", "--path", "bin/tool"];
    let expected = "  path of o: bin/other -> bin/tool
  changed link /root/bin/o
    - ../share/stuva/packages/tool/current/bin/other
    + ../share/stuva/packages/tool/current/bin/tool
";
    tells(&run(&env, &args).await, "Changed o", expected);

    // Nothing is asked to be different.
    tells(&run(&env, &args).await, "already is like that", "");

    let expected = "  entrypoint o: bin/tool -> none\n  removed link /root/bin/o\n";
    let output = run(&env, &["entry", "remove", "tool", "o"]).await;
    tells(&output, "Removed o", expected);

    let expected = "  entrypoint other: bin/other -> none\n  removed link /root/bin/other\n";
    let output = run(&env, &["entry", "remove", "tool", "other"]).await;
    tells(&output, "Removed other", expected);
}

/// What the user has put in place of something is left alone, so it is not
/// told to be removed.
#[tokio::test]
async fn left_alone() {
    let env = installed().await;
    env.remove(env.path("bin/other"));
    env.put(env.path("bin/other"), b"mine\n");

    let output = run(&env, &["entry", "remove", "tool", "other"]).await;
    let warnings = output.warnings();
    let alone = "leaving /root/bin/other alone";
    assert!(warnings.iter().any(|w| w.starts_with(alone)), "{output:#?}");
    tells(
        &output,
        "Removed other",
        "  entrypoint other: bin/other -> none\n",
    );
}

#[tokio::test]
async fn icons_and_settings_of_packages() {
    let env = Env::new().await;
    release_vodka(&env, "0.6.1", 1);

    let args = ["install", "owner/vodka", "--platform", "windows"];
    let expected = "  platform: default -> windows
  created script /root/bin/vodka
  created script /root/bin/vodka-launcher
";
    tells(&run(&env, &args).await, "Installed vodka", expected);

    let output = run(&env, &["install", "owner/vodka", "--desktop"]).await;
    let expected = "  desktop: no -> yes
  created desktop entry /root/share/applications/vodka-launcher.desktop
  created icon /root/share/stuva/icons/vodka-launcher.png
";
    tells(&output, "Changed how vodka 0.6.1 is exposed", expected);

    let icon = env.path("share/stuva/icons/vodka-launcher.png");
    let before = env.read(&icon).len();
    release_vodka(&env, "0.6.2", 2);
    let output = run(&env, &["update"]).await;
    let after = env.read(&icon).len();
    let icon = icon.display();
    let expected = format!("  changed icon {icon} ({before} B -> {after} B)\n");
    tells(&output, "Installed vodka 0.6.2", &expected);
}

#[tokio::test]
async fn files() {
    let env = installed().await;

    for (decision, paths, expected) in [
        (
            "keep",
            &["a", "b"][..],
            "  a: undecided -> kept\n  b: undecided -> kept\n",
        ),
        ("keep", &["a"], ""),
        ("ignore", &["a"], "  a: kept -> ignored\n"),
        ("forget", &["a"], "  a: ignored -> undecided\n"),
    ] {
        let output = run(&env, &[&["files", decision, "tool"], paths].concat()).await;
        tells(&output, "a", expected);
    }
}

#[tokio::test]
async fn quiet() {
    let env = installed().await;

    for option in ["-q", "--quiet"] {
        let args = ["entry", "edit", "tool", "tool", "--title", "x", option];
        run(&env, &args).await.only_line();
        env.ok(&["entry", "edit", "tool", "tool", "--reset"]).await;
    }
}

/// Nothing is told to be different unless it is.
#[tokio::test]
async fn failing() {
    let mut failures = 0;

    for args in [
        &["entry", "edit", "tool", "tool", "--as", "t", "--title", "T"][..],
        &["entry", "remove", "tool", "tool"],
        &["install", "owner/tool", "--stow"],
    ] {
        for after in 0..80 {
            let env = installed().await;
            let _ = env.fs.fail(after, 1);
            let output = env.run(args).await;
            let _ = env.fs.fail(0, 0);

            if !output.ok {
                failures += 1;

                for note in output.notes() {
                    for told in ["Changed", "Removed"] {
                        assert!(!note.starts_with(told), "{output:#?}");
                    }

                    for told in [" -> ", "\n  created", "\n  removed"] {
                        assert!(!note.contains(told), "{output:#?}");
                    }
                }
            }
        }
    }

    assert!(failures > 10, "{failures}");

    let env = installed().await;
    env.put(env.path("bin/mine"), b"mine");
    let args = ["entry", "edit", "tool", "tool", "--as", "mine"];
    let output = env
        .fails_hinting(&args, "", &["use --force to replace what exists"])
        .await;
    assert!(
        !output.notes().iter().any(|n| n.contains("->")),
        "{output:#?}"
    );
}
