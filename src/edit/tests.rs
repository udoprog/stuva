use std::path::PathBuf;

use super::{Edits, FileEdit, Setting};
use crate::expose::Content;
use crate::strategy::LinkKind;
use crate::ui::Tone;

fn file(data: impl AsRef<[u8]>) -> Option<Content> {
    Some(Content::File {
        data: data.as_ref().to_vec(),
        executable: false,
    })
}

fn describe(files: Vec<FileEdit>) -> Vec<(Tone, String)> {
    let edits = Edits {
        settings: Vec::new(),
        files,
        removed: Vec::new(),
    };

    let lines = edits.describe().into_iter();
    lines.map(|line| (line.tone, line.text)).collect()
}

fn edit(kind: LinkKind, before: Option<Content>, after: Option<Content>) -> FileEdit {
    FileEdit {
        path: PathBuf::from("/a/b"),
        kind,
        before,
        after,
    }
}

fn line(tone: Tone, text: &str) -> (Tone, String) {
    (tone, text.to_owned())
}

#[test]
fn nothing() {
    assert!(Edits::default().describe().is_empty());
}

#[test]
fn settings() {
    let edits = Edits {
        settings: vec![Setting {
            what: String::from("desktop"),
            before: String::from("no"),
            after: String::from("yes"),
        }],
        files: Vec::new(),
        removed: Vec::new(),
    };

    let lines = edits.describe();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].text, "desktop: no -> yes");
}

#[test]
fn text() {
    let old = "1\n2\n3\n4\n5\n6\n7\n8\n";
    let new = "1\n2\n3\n4\nfive\n6\n7\n8";
    let lines = describe(vec![edit(LinkKind::Desktop, file(old), file(new))]);

    assert_eq!(
        lines,
        [
            line(Tone::Changed, "desktop entry /a/b"),
            line(Tone::Hunk, "@@ -2,7 +2,7 @@"),
            line(Tone::Context, "2"),
            line(Tone::Context, "3"),
            line(Tone::Context, "4"),
            line(Tone::Delete, "5"),
            line(Tone::Insert, "five"),
            line(Tone::Context, "6"),
            line(Tone::Context, "7"),
            line(Tone::Delete, "8"),
            line(Tone::Insert, "8"),
            line(Tone::Context, "\\ No newline at end of file"),
        ]
    );
}

#[test]
fn long() {
    let new = "x\n".repeat(1000);
    let lines = describe(vec![edit(LinkKind::Wrapper, file("y\n"), file(new))]);
    assert_eq!(lines.len(), 202);
    assert_eq!(lines[201], line(Tone::Hunk, "… and 802 more lines"));
}

#[test]
fn not_text() {
    let same = "(4 B -> 2 B)";

    for (kind, old) in [(LinkKind::Icon, "<svg"), (LinkKind::Wrapper, "a\0bc")] {
        let lines = describe(vec![edit(kind, file(old), file("ab"))]);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].1.ends_with(same), "{lines:?}");
    }
}

#[test]
fn links() {
    let link = |path: &str| Some(Content::Symlink(PathBuf::from(path)));

    assert_eq!(
        describe(vec![edit(LinkKind::Symlink, link("/x"), link("/y"))]),
        [
            line(Tone::Changed, "link /a/b"),
            line(Tone::Delete, "/x"),
            line(Tone::Insert, "/y"),
        ]
    );

    assert_eq!(
        describe(vec![edit(LinkKind::Wrapper, link("/x"), file("ab"))]),
        [
            line(Tone::Changed, "script /a/b"),
            line(Tone::Delete, "/x"),
            line(Tone::Insert, "a file of 2 B"),
        ]
    );
}

#[test]
fn executable() {
    let after = Some(Content::File {
        data: b"a".to_vec(),
        executable: true,
    });

    assert_eq!(
        describe(vec![edit(LinkKind::Wrapper, file("a"), after)]),
        [line(Tone::Changed, "script /a/b, which can be run now")]
    );
}

#[test]
fn many() {
    let files = |count: usize| {
        (0..count)
            .map(|n| FileEdit {
                path: PathBuf::from(format!("/man1/{n}")),
                ..edit(LinkKind::Symlink, None, file(""))
            })
            .collect::<Vec<_>>()
    };

    assert_eq!(describe(files(8)).len(), 8);
    assert_eq!(
        describe(files(9)),
        [line(Tone::Created, "9 links in /man1")]
    );
}
