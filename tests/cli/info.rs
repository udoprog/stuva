use crate::{Env, release_vodka, target, vodka_zip};

#[tokio::test]
async fn versions_and_where_they_are_from() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    env.release("tool", "2.0");
    env.ok(&["update"]).await;

    let host = target();

    let header = format!("tool\n  platform  {host}, that of this computer\n  menu      no\n");

    let block = |version: &str, state: &str| {
        format!(
            "\n  {version}{state}\n    from      github.com/owner/tool\n    tag       v{version}\n    file      tool-{version}-{host}.tar.gz\n    location  {}\n",
            env.package(&format!("tool/{version}")).display()
        )
    };

    let unused = "    exposes   nothing while it is not in use\n";

    let used = format!(
        "    current   {} (hardlink)\n    exposes\n      {} links to tool\n      {} links to doc/tool.1\n",
        env.unpacked("tool/current").display(),
        env.path("bin/tool").display(),
        env.path("share/man/man1/tool.1").display()
    );

    let output = env.ok(&["info", "tool"]).await;
    assert_eq!(
        output.stdout,
        format!(
            "{header}{}{unused}{}{used}",
            block("1.0", ""),
            block("2.0", " (in use)")
        )
    );

    let output = env.ok(&["info", "tool@1.0"]).await;
    assert_eq!(
        output.stdout,
        format!("{header}{}{unused}", block("1.0", ""))
    );

    env.fails(&["info", "tool@3.0"], "tool 3.0 is not installed")
        .await;
    env.fails(&["info", "other"], "other is not installed")
        .await;
}

#[tokio::test]
async fn windows_programs_and_the_menu() {
    let env = Env::new().await;
    release_vodka(&env, "0.6.1", 1);
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;

    let args = ["install", "owner/vodka", "--platform", "windows"];
    env.ok(&[&args[..], &["--no-desktop"]].concat()).await;
    assert_eq!(env.commands(), ["tool", "vodka", "vodka-launcher"]);

    let output = env.ok(&["info", "vodka", "tool"]).await;
    assert!(
        output
            .stdout
            .starts_with("vodka\n  platform  windows, as chosen\n  menu      no, as chosen\n"),
        "{output:#?}"
    );
    assert!(output.stdout.contains("\n\ntool\n"), "{output:#?}");

    let wine = format!(
        "      {} uses Wine to run vodka.exe\n",
        env.path("bin/vodka").display()
    );
    assert!(output.stdout.contains(&wine), "{output:#?}");

    env.ok(&[&args[..], &["--desktop"]].concat()).await;
    let output = env.ok(&["info", "vodka"]).await;
    assert!(output.stdout.contains("  menu      yes\n"), "{output:#?}");
    assert!(
        output
            .stdout
            .contains(".desktop starts vodka-launcher.exe\n"),
        "{output:#?}"
    );
}

#[tokio::test]
async fn from_a_file() {
    let env = Env::new().await;
    let path = env.path("vodka-0.6.1.zip");
    env.put(&path, vodka_zip(1));

    let args = ["install", path.to_str().unwrap(), "--platform", "windows"];
    env.ok(&args).await;

    let output = env.ok(&["info", "vodka"]).await;
    let from = format!("    from      file://{}\n", path.display());
    assert!(output.stdout.contains(&from), "{output:#?}");
    assert!(!output.stdout.contains(" tag "), "{output:#?}");
}
