use terrarium::Filesystem;

use crate::Env;
use crate::fixtures::{Item, program, tar_gz, target};
use crate::server::Asset;

#[tokio::test]
async fn guided_login_verifies_saves_and_authenticates() {
    let env = Env::new().await;
    env.server.accept_token("github_pat_valid123");

    // Initially unauthenticated (60/60 rate limit).
    let status = env.ok(&["login", "--status"]).await.stdout;
    assert!(status.contains("not authenticated"), "{status}");
    assert!(status.contains("60/60"), "{status}");

    // Guided login shows token creation instructions for read-only public repos.
    let token = "GitHub token?";
    let out = env
        .answer(&["login"], &[(token, "github_pat_valid123")])
        .await;
    assert_eq!(out.asked, [token]);
    assert!(out.ok, "{out:?}");
    assert!(
        out.stderr
            .contains("https://github.com/settings/personal-access-tokens/new"),
        "{}",
        out.stderr
    );
    assert!(
        out.stderr.contains("Public Repositories (read-only)"),
        "{}",
        out.stderr
    );
    assert!(out.stderr.contains("5000/5000"), "{}", out.stderr);

    // Status now shows authenticated via saved token file with 5000/5000 limit.
    let status = env.ok(&["login", "--status"]).await.stdout;
    assert!(status.contains("github_token"), "{status}");
    assert!(status.contains("5000/5000"), "{status}");

    // Subsequent API calls send the saved token automatically.
    let target = target();
    let archive = tar_gz(&[Item::Program("tool", program("1.0"))]);
    env.server.release(
        "owner/tool",
        "v1.0.0",
        vec![Asset::new(&format!("tool-1.0.0-{target}.tar.gz"), archive)],
    );

    env.ok(&["install", "owner/tool"]).await;
    let seen = env.server.seen_auth();
    assert_eq!(
        seen.last(),
        Some(&Some(String::from("github_pat_valid123")))
    );

    // Logout removes the saved token.
    env.ok(&["logout"]).await;
    let status = env.ok(&["login", "--status"]).await.stdout;
    assert!(status.contains("not authenticated"), "{status}");
}

#[tokio::test]
async fn login_rejects_invalid_token_and_respects_env_precedence() {
    let mut env = Env::new().await;
    env.server.accept_token("github_pat_good");
    env.server.accept_token("github_pat_env");

    // Invalid token via `--with-token` is rejected and not saved.
    env.pipe("github_pat_bad");
    let out = env.run(&["login", "--with-token"]).await;
    assert!(!out.ok, "{out:?}");
    assert!(out.stderr.contains("401 Unauthorized"), "{}", out.stderr);
    assert!(
        env.fs
            .symlink_metadata(&env.path("config/stuva/github_token"))
            .is_err()
    );

    // Valid token via `--with-token` succeeds without printing the interactive guide.
    env.pipe("github_pat_good");
    let out = env.run(&["login", "--with-token"]).await;
    assert!(out.ok, "{out:?}");
    assert!(
        !out.stderr.contains("Public Repositories"),
        "{}",
        out.stderr
    );

    // Environment variable takes precedence over the saved token.
    env.vars
        .push(("GITHUB_TOKEN", String::from("github_pat_env")));
    let status = env.ok(&["login", "--status"]).await.stdout;
    assert!(
        status.contains("authenticated via GITHUB_TOKEN"),
        "{status}"
    );
}
