//! What the user adds to be used by name, with `stuva asset`.

use crate::test_memory::MemoryExt;
use std::io::Cursor;

use ico::IconImage;

use crate::fixtures::{Item, program, tar_gz, target};
use crate::server::Asset;
use crate::{Env, icon};

const SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\"/>";
const THEME: &str = "share/icons/hicolor";

impl Env {
    /// Install a package with a program that is in the menu.
    async fn in_menu(&self, name: &str) {
        let path = format!("bin/{name}");
        let archive = tar_gz(&[Item::Program(&path, program("1.0"))]);
        let file = format!("{name}-1.0-{}.tar.gz", target());
        let repo = format!("owner/{name}");
        self.server
            .release(&repo, "v1.0", vec![Asset::new(&file, archive)]);
        self.ok(&["install", &repo]).await;
        self.ok(&["entry", "edit", name, name, "--desktop"]).await;
    }

    async fn choose(&self, name: &str, icon: &str) {
        self.ok(&["entry", "edit", name, name, "--icon", icon])
            .await;
    }

    /// The URIs of every asset, and what they are used for.
    async fn listed(&self) -> Vec<(String, String)> {
        let output = self.ok(&["asset", "list"]).await;

        let lines = output.stdout.lines().map(|line| {
            let mut columns = line.split("  ").filter(|column| !column.is_empty());
            let uri = columns.next().unwrap().trim().to_owned();
            (uri, columns.last().unwrap().trim().to_owned())
        });

        lines.collect()
    }

    /// The icon of a program in one size.
    fn sized(&self, name: &str, size: u32) -> IconImage {
        let path = format!("{THEME}/{size}x{size}/apps/stuva-{name}.png");
        IconImage::read_png(Cursor::new(self.read(self.path(&path)))).unwrap()
    }

    fn is_themed(&self, name: &str) -> bool {
        let text = self.text(&format!("share/applications/{name}.desktop"));
        text.contains(&format!("\nIcon=stuva-{name}\n"))
    }
}

fn listed(rows: &[(&str, &str)]) -> Vec<(String, String)> {
    let rows = rows.iter();
    rows.map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
        .collect()
}

fn png(width: u32, height: u32, color: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let pixels = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
    let pixels = pixels.flat_map(|(x, y)| color(x, y)).collect();
    let mut out = Vec::new();
    IconImage::from_rgba_data(width, height, pixels)
        .write_png(&mut out)
        .unwrap();
    out
}

#[tokio::test]
async fn everything_that_can_be_done() {
    let env = Env::new().await;
    env.in_menu("a").await;
    env.in_menu("b").await;
    assert!(env.listed().await.is_empty());

    let (one, two) = (icon(1), icon(2));
    env.put(env.path("Logo.png"), &one.1);
    env.put(env.path("two.png"), &two.1);

    let output = env.ok(&["asset", "add", "Logo.png"]).await;
    assert!(
        output.told("Added stuva://asset/icon/logo\n"),
        "{output:#?}"
    );
    let output = env.ok(&["asset", "add", "Logo.png"]).await;
    assert!(output.stderr.contains("already is there"), "{output:#?}");
    let args = ["asset", "add", "two.png", "--as", "logo"];
    env.fails(&args, "already is something else").await;
    env.remove(env.path("Logo.png"));

    // Used by several packages, in either way.
    env.choose("a", "logo").await;
    env.choose("b", "stuva://asset/icon/logo").await;
    let uri = "stuva://asset/icon/logo";
    assert_eq!(env.listed().await, listed(&[(uri, "a in a, b in b")]));

    for name in ["a", "b"] {
        assert!(env.is_themed(name));
        assert_eq!(env.sized(name, 32).rgba_data(), one.0);
    }

    let output = env.ok(&["entry", "info", "a"]).await.stdout;
    let expected = format!("  icon      {uri}, as chosen\n");
    assert!(output.contains(&expected), "{output}");
    assert!(
        output.contains("icons/hicolor/*/apps/stuva-a.png"),
        "{output}"
    );

    // Everything that uses it follows along.
    env.ok(&["asset", "edit", "logo", "--as", "mark"]).await;
    let output = env
        .ok(&["asset", "edit", "mark", "--path", "two.png"])
        .await;
    assert!(
        output
            .stderr
            .contains("icons/hicolor/*/apps/stuva-b.png in 3 sizes"),
        "{output:#?}"
    );
    let uri = "stuva://asset/icon/mark";
    assert_eq!(env.listed().await, listed(&[(uri, "a in a, b in b")]));

    for name in ["a", "b"] {
        assert_eq!(env.sized(name, 32).rgba_data(), two.0);
    }

    // What was in it before is gone.
    let stored = env.fs.list(env.path("share/stuva/assets"));
    assert_eq!(stored.len(), 1, "{stored:?}");
    env.verifies().await;

    let info = env.ok(&["asset", "info", "mark"]).await.stdout;

    for expected in [
        "  type      PNG of 32x32\n",
        "  is for    every package\n",
        "  used by   a in a, b in b\n",
        "stuva asset rm stuva://asset/icon/mark\n",
    ] {
        assert!(info.contains(expected), "{info}");
    }

    let path = env.ok(&["path", uri]).await.stdout;
    assert_eq!(path, format!("{}\n", stored[0].display()));

    // Removing a package leaves it for the others.
    env.ok(&["remove", "b"]).await;
    assert_eq!(env.listed().await, listed(&[(uri, "a in a")]));

    env.fails_hinting(
        &["asset", "rm", "mark"],
        "is the icon of a in a",
        &["use --force"],
    )
    .await;
    env.ok(&["asset", "rm", "mark", "--force"]).await;
    assert!(env.listed().await.is_empty());
    assert!(!env.is_themed("a"));
    assert!(env.fs.list(env.path("share/stuva/assets")).is_empty());
    assert!(env.fs.list(env.path(THEME)).is_empty());
    env.verifies().await;

    for args in [
        &["asset", "info", "mark"][..],
        &["asset", "rm", "mark"],
        &["asset", "edit", "mark", "--as", "x"],
    ] {
        env.fails(args, "there is no asset mark").await;
    }
}

#[tokio::test]
async fn by_name() {
    let env = Env::new().await;
    env.in_menu("a").await;
    env.in_menu("b").await;
    env.put(env.path("pictures/logo.svg"), SVG);
    env.put(env.path("one.png"), icon(1).1);

    // Imported by a package, so another one can't use it.
    env.choose("a", "pictures/logo.svg").await;
    let own = "stuva://asset/a/icon/logo";
    assert_eq!(env.listed().await, listed(&[(own, "a in a")]));
    let edit = ["entry", "edit", "b", "b", "--icon"];
    env.fails(
        &[&edit[..], &["logo"]].concat(),
        "there is no asset or file called logo",
    )
    .await;
    env.fails(&[&edit[..], &[own]].concat(), "belongs to a, so b can't")
        .await;

    // There also being one that is global is only a problem for the first.
    env.ok(&["asset", "add", "one.png", "--as", "logo"]).await;
    env.choose("b", "logo").await;
    let global = "stuva://asset/icon/logo";
    let both = format!("logo could be any of {global}, {own}");
    env.fails(&["entry", "edit", "a", "a", "--icon", "logo"], &both)
        .await;
    env.fails(&["asset", "rm", "logo"], &both).await;
    env.choose("a", global).await;
    env.choose("a", own).await;

    // As is a file by that name.
    env.put(env.path("logo"), SVG);
    let expected = format!("logo could be any of {global}, /root/logo");
    env.fails(&[&edit[..], &["logo"]].concat(), &expected).await;

    // What is imported does not get in the way of what is there.
    env.put(env.path("other/logo.png"), icon(3).1);
    env.choose("b", "other/logo.png").await;
    let expected = [
        (global, "not used"),
        (own, "a in a"),
        ("stuva://asset/b/icon/logo-2", "b in b"),
    ];
    assert_eq!(env.listed().await, listed(&expected));

    let only = env.ok(&["asset", "list", "b"]).await.stdout;
    assert!(only.starts_with("stuva://asset/b/icon/logo-2  "), "{only}");
    assert_eq!(only.lines().count(), 1);

    // They go away along with their package.
    env.ok(&["remove", "a"]).await;
    env.ok(&["remove", "b"]).await;
    assert_eq!(env.listed().await, listed(&[(global, "not used")]));

    for (uri, expected) in [
        ("stuva://asset/icon/none", "there is no asset"),
        ("stuva://asset/sound/logo", "expected stuva://asset/"),
        ("a b", "can't be the name of an asset"),
    ] {
        env.fails(&["asset", "info", uri], expected).await;
    }

    env.fails_hinting(&["asset", "edit", "logo"], "", &["use --as or --path"])
        .await;
    let args = ["asset", "add", "one.png", "--as", "x/y"];
    env.fails(&args, "can't be the name of an asset").await;
}

/// What is not square is put on what is around it, or else on nothing.
#[tokio::test]
async fn made_square() {
    const RED: [u8; 4] = [255, 0, 0, 255];
    let env = Env::new().await;
    env.in_menu("a").await;

    for background in [[255; 4], [0, 0, 0, 0]] {
        let logo = png(100, 50, |x, y| match (x, y) {
            (20..80, 10..40) => RED,
            _ => background,
        });
        env.put(env.path("logo.png"), logo);
        env.choose("a", "logo.png").await;

        let mut sizes = env.fs.list(env.path(THEME));
        sizes.retain(|path| path.ends_with("stuva-a.png"));
        assert_eq!(sizes.len(), 6, "{sizes:?}");

        for size in [16, 24, 32, 48, 64, 128] {
            let image = env.sized("a", size);
            assert_eq!((image.width(), image.height()), (size, size));
            let pixels = image.rgba_data().as_chunks::<4>().0;
            assert_eq!(pixels[0], background, "{size}");
            let middle = (size * size / 2 + size / 2) as usize;
            // The filter overshoots a little next to an edge.
            let mut parts = pixels[middle].iter().zip(RED);
            assert!(parts.all(|(a, b)| a.abs_diff(b) < 8), "{size}");
        }
    }

    // Going to fewer sizes removes the others.
    env.put(env.path("small.png"), png(20, 10, |_, _| RED));
    env.choose("a", "small.png").await;
    assert_eq!(env.fs.list(env.path(THEME)).len(), 2);
    env.verifies().await;
}

/// Something of someone else is not replaced.
#[tokio::test]
async fn in_the_way() {
    let env = Env::new().await;
    env.in_menu("a").await;
    env.put(env.path("one.png"), icon(1).1);
    let path = env.path(&format!("{THEME}/24x24/apps/stuva-a.png"));
    env.put(&path, "mine");
    let before = env.fs.list(env.path("share"));

    let args = ["entry", "edit", "a", "a", "--icon", "one.png"];
    env.fails_hinting(&args, "exists", &["use --force to replace what exists"])
        .await;
    assert_eq!(env.fs.list(env.path("share")), before);
    assert!(env.listed().await.is_empty());
    assert_eq!(env.read(&path), b"mine");
}

/// How large a file is does not matter, since it is resized anyway.
#[tokio::test]
async fn larger_than_there_is_use_for() {
    let env = Env::new().await;
    env.in_menu("a").await;

    env.put(
        env.path("large.png"),
        png(1280, 1280, |_, _| [9, 8, 7, 255]),
    );
    env.ok(&["asset", "add", "large.png"]).await;
    let info = env.ok(&["asset", "info", "large"]).await.stdout;
    assert!(info.contains("PNG of 1024x1024\n"), "{info}");
    env.ok(&["asset", "add", "large.png"]).await;
    env.remove(env.path("large.png"));
    env.choose("a", "large").await;
    assert_eq!(env.fs.list(env.path(THEME)).len(), 8);

    // More than what is read of those in packages.
    let svg = format!("{SVG}<!-- {} -->", "a".repeat(3 * 1024 * 1024));
    env.put(env.path("large.svg"), svg);
    env.ok(&["asset", "edit", "large", "--path", "large.svg"])
        .await;
    let info = env.ok(&["asset", "info", "large"]).await.stdout;
    assert!(info.contains("type      SVG\n"), "{info}");
    env.verifies().await;
}
