//! Paths which are written as `stuva://` URIs.

use crate::Env;

#[tokio::test]
async fn resolves() {
    let mut env = Env::new().await;
    env.home = None;

    for (uri, path) in [
        ("stuva://bin/tool", "/root/bin/tool\n"),
        ("stuva://data", "/root/share\n"),
        (
            "stuva://config/stuva/config.toml",
            "/root/config/stuva/config.toml\n",
        ),
        (
            "stuva://package/tool/current/a b",
            "/root/share/stuva/packages/tool/current/a b\n",
        ),
        (
            "stuva://package/tool/1.0.0/tool",
            "/root/share/stuva/packages/tool/1.0.0/tool\n",
        ),
        (
            "stuva://prefix/tool/wine",
            "/root/share/stuva/prefixes/tool/wine\n",
        ),
    ] {
        let output = env.ok(&["path", uri]).await;
        assert_eq!(output.stdout, path);
        assert!(output.told_nothing(), "{output:#?}");
    }

    let output = env.fails(&["path", "stuva://home/a"], "is HOME set?").await;
    assert_eq!(output.stdout, "");

    env.home = Some(env.path("home"));
    let output = env.ok(&["path", "stuva://home/a"]).await;
    assert_eq!(output.stdout, "/root/home/a\n");

    // Nothing was made by any of it.
    assert!(!env.exists(env.path("share")));
}

#[tokio::test]
async fn refuses() {
    let env = Env::new().await;

    for (uri, expected) in [
        ("stuva://other/a", "home, bin, data, cache, config"),
        ("stuva://data/../a", "empty, `.` or `..`"),
        ("stuva://package/tool", "stuva://package/<name>/<version>"),
        ("a/b", "expected stuva://<what>/<path>"),
        ("/usr/bin/wine", "is a path and not a URI"),
        ("/root/bin/tool", "which would be stuva://bin/tool"),
    ] {
        let output = env.fails(&["path", uri], expected).await;
        assert_eq!(output.stdout, "");
    }
}

#[tokio::test]
async fn lists() {
    let mut env = Env::new().await;
    env.home = None;

    let rest = "\
stuva://bin                       /root/bin
stuva://data                      /root/share
stuva://cache                     /root/cache
stuva://config                    /root/config
stuva://package/<name>/<version>  /root/share/stuva/packages/<name>/<version>
stuva://prefix/<name>             /root/share/stuva/prefixes/<name>
stuva://asset/<name>              /root/share/stuva/assets/<name>
";

    let output = env.ok(&["paths"]).await;
    let home = "stuva://home                      could not be determined, is HOME set?\n";
    assert_eq!(output.stdout, format!("{home}{rest}"));

    env.home = Some(env.path("home"));
    let output = env.ok(&["paths"]).await;
    let home = "stuva://home                      /root/home\n";
    assert_eq!(output.stdout, format!("{home}{rest}"));
    assert!(!env.exists(env.path("share")));
}

#[tokio::test]
async fn lists_every_setting() {
    let mut env = Env::new().await;
    env.put(env.path("config/stuva/config.toml"), "");

    let output = env.ok(&["config"]).await;
    let expected = "\
bin_dir        \"/root/bin\"               default
github_api     \"https://api.github.com\"  default
keep_archives  5                         default
keep_versions  2                         default
parallel       4                         default
wine           -                         default
";
    assert_eq!(output.stdout, expected);
    let expected = "The configuration file is /root/config/stuva/config.toml";
    assert!(output.stderr.contains(expected), "{output:#?}");

    // Something is from the file even if it is the same as the default.
    env.configure("bin_dir = \"~/programs\"\nkeep_versions = 2\nparallel = 8\n");
    assert_eq!(env.setting("bin_dir").await, "\"/root/programs\"  file");
    assert_eq!(env.setting("keep_versions").await, "2  file");
    assert_eq!(env.setting("parallel").await, "8  file");
    assert_eq!(env.setting("keep_archives").await, "5  default");

    env.vars = vec![("XDG_BIN_HOME", String::from("/root/other"))];
    assert_eq!(
        env.setting("bin_dir").await,
        "\"/root/other\"  XDG_BIN_HOME"
    );
}
