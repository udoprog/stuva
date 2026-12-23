use std::io::Write;
use std::path::Path;

use flate2::Compression;
use flate2::write::GzEncoder;
use terrarium::Memory;

use super::{Area, Context, LinkKind, Outcome, decide, remarks};
use crate::archive::Archive;
use crate::format::tests::{elf_program, pe_program};
use crate::platform::{Arch, Host, Libc, Os, Platform};
use crate::recipe::Heuristics;
use crate::tree::Tree;

pub(crate) const HOST: Host = Host {
    os: Os::Linux,
    arch: Arch::X86_64,
    libc: Libc::Gnu,
};

pub(crate) enum Item {
    Elf(&'static str),
    Arm(&'static str),
    Exe(&'static str),
    Gui(&'static str),
    Script(&'static str),
    Text(&'static str),
    /// A script with something in it.
    Run(&'static str, &'static str),
    /// Any other file with something in it.
    File(&'static str, &'static str),
    Man(&'static str),
    Link(&'static str, &'static str),
    Hard(&'static str, &'static str),
}

use Item::*;

pub(crate) fn tree(items: &[Item]) -> Tree {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(&tar(items)).unwrap();
    scan(Archive::TarGz, &encoder.finish().unwrap())
}

/// The same for what is in a deb.
fn deb(items: &[Item]) -> Tree {
    let control = File(
        "control",
        "Package: tool\nVersion: 1.0-1\nArchitecture: all\n",
    );

    let mut out = b"!<arch>\n".to_vec();

    for (name, data) in [
        ("debian-binary", b"2.0\n".to_vec()),
        ("control.tar", tar(&[control])),
        ("data.tar", tar(items)),
    ] {
        let size = data.len();
        let header = format!("{name:<16}{:<12}{:<6}{:<6}{:<8}{size:<10}`\n", 0, 0, 0, 644);
        out.extend(header.as_bytes());
        out.extend(&data);
        out.resize(out.len().next_multiple_of(2), b'\n');
    }

    scan(Archive::Deb, &out)
}

fn scan(archive: Archive, data: &[u8]) -> Tree {
    let path = Path::new("/archive");
    let fs = Memory::new();
    fs.put(path, data).unwrap();
    Tree::scan(&fs.clone().into(), archive.into(), path, &|_| {}).unwrap()
}

fn tar(items: &[Item]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());

    for item in items {
        let mut header = tar::Header::new_gnu();
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);

        let (name, mode, data) = match *item {
            Elf(name) => (name, 0o755, elf_program(62)),
            Arm(name) => (name, 0o755, elf_program(183)),
            Exe(name) => (name, 0o644, pe_program(0x8664, 3)),
            Gui(name) => (name, 0o644, pe_program(0x8664, 2)),
            Script(name) => (name, 0o755, b"#!/bin/sh\n".to_vec()),
            Text(name) => (name, 0o644, b"text".to_vec()),
            Run(name, text) => (name, 0o755, format!("#!/bin/sh\n{text}\n").into_bytes()),
            File(name, text) => (name, 0o644, text.as_bytes().to_vec()),
            Man(name) => (name, 0o644, b".TH A 1\n".to_vec()),
            Link(name, target) | Hard(name, target) => {
                header.set_entry_type(if matches!(item, Link(..)) {
                    tar::EntryType::Symlink
                } else {
                    tar::EntryType::Link
                });

                header.set_size(0);
                header.set_mode(0o777);
                builder.append_link(&mut header, name, target).unwrap();
                continue;
            }
        };

        header.set_size(data.len() as u64);
        header.set_mode(mode);
        builder
            .append_data(&mut header, name, data.as_slice())
            .unwrap();
    }

    builder.into_inner().unwrap()
}

#[track_caller]
fn check(name: &str, items: &[Item], strategy: &str, expected: &[&str]) {
    check_for(&HOST, name, items, strategy, expected);
}

#[track_caller]
fn check_for(host: &Host, name: &str, items: &[Item], strategy: &str, expected: &[&str]) {
    let tree = tree(items);
    check_tree(&tree, host, None, name, strategy, expected);
}

/// Returns the notes, where `package` is what it is for if it is a package.
#[track_caller]
fn check_tree(
    tree: &Tree,
    host: &Host,
    package: Option<Platform>,
    name: &str,
    strategy: &str,
    expected: &[&str],
) -> Vec<String> {
    assert!(tree.rejected.is_empty(), "{:?}", tree.rejected);

    let cx = Context {
        tree,
        host,
        name,
        package,
        heuristics: &Heuristics::built_in(),
    };

    match decide(&cx) {
        Outcome::Planned(found, plan) => {
            let mut links = plan
                .links
                .iter()
                .map(|l| {
                    let kind = match l.kind {
                        LinkKind::Symlink => "->",
                        LinkKind::Wrapper => "=>",
                        LinkKind::WineWrapper => "W>",
                        LinkKind::Wine => "w>",
                        LinkKind::Desktop => "~>",
                        LinkKind::Launcher => "l>",
                        LinkKind::Icon => "i>",
                    };
                    format!("{}/{} {kind} {}", l.area.as_str(), l.dest, l.source)
                })
                .collect::<Vec<_>>();

            links.sort();
            assert_eq!(links, expected);
            assert_eq!(found, strategy);
            plan.notes
        }
        Outcome::Rejected(reasons) => panic!("rejected: {reasons:?}"),
    }
}

#[test]
fn named_after_targets() {
    check(
        "xpack",
        &[
            Elf("bin/arm-none-eabi-ar"),
            Elf("bin/arm-none-eabi-gcc"),
            Elf("bin/musl-gcc"),
        ],
        "prefix",
        &[
            "bin/arm-none-eabi-ar -> bin/arm-none-eabi-ar",
            "bin/arm-none-eabi-gcc -> bin/arm-none-eabi-gcc",
            "bin/musl-gcc -> bin/musl-gcc",
        ],
    );

    // Only what has the name already keeps the other from being shortened.
    check(
        "codex",
        &[Elf("codex"), Elf("codex-linux-sandbox"), Text("LICENSE")],
        "flat",
        &[
            "bin/codex -> codex",
            "bin/codex-linux-sandbox -> codex-linux-sandbox",
        ],
    );
}

#[test]
fn ripgrep() {
    check(
        "ripgrep",
        &[
            Elf("ripgrep-14.1.0/rg"),
            Text("ripgrep-14.1.0/README.md"),
            Man("ripgrep-14.1.0/doc/rg.1"),
            Text("ripgrep-14.1.0/complete/rg.bash"),
            Text("ripgrep-14.1.0/complete/rg.fish"),
            Text("ripgrep-14.1.0/complete/_rg"),
            Text("ripgrep-14.1.0/complete/_rg.ps1"),
        ],
        "flat",
        &[
            "bin/rg -> rg",
            "data/bash-completion/completions/rg -> complete/rg.bash",
            "data/fish/vendor_completions.d/rg.fish -> complete/rg.fish",
            "data/man/man1/rg.1 -> doc/rg.1",
            "data/zsh/site-functions/_rg -> complete/_rg",
        ],
    );
}

#[test]
fn node() {
    check(
        "node",
        &[
            Elf("node-v22/bin/node"),
            Link("node-v22/bin/npm", "../lib/node_modules/npm/bin/npm-cli.js"),
            Script("node-v22/lib/node_modules/npm/bin/npm-cli.js"),
            Man("node-v22/lib/node_modules/npm/man/man1/npm.1"),
            Man("node-v22/share/man/man1/node.1"),
            Text("node-v22/include/node/node.h"),
        ],
        "prefix",
        &[
            "bin/node -> bin/node",
            "bin/npm => bin/npm",
            "data/man/man1/node.1 -> share/man/man1/node.1",
        ],
    );
}

#[test]
fn desktop_application() {
    check(
        "nvim",
        &[
            Elf("nvim/bin/nvim"),
            Text("nvim/lib/nvim/parser/c.so"),
            Text("nvim/share/applications/nvim.desktop"),
            Text("nvim/share/icons/hicolor/128x128/apps/nvim.png"),
            Text("nvim/share/icons/hicolor/index.theme"),
        ],
        "prefix",
        &[
            "bin/nvim -> bin/nvim",
            "data/applications/nvim.desktop ~> share/applications/nvim.desktop",
            "data/icons/hicolor/128x128/apps/nvim.png -> share/icons/hicolor/128x128/apps/nvim.png",
        ],
    );
}

#[test]
fn names_with_platforms() {
    check(
        "yq",
        &[Elf("./yq_linux_amd64"), Text("./install-man-page.sh")],
        "flat",
        &["bin/yq -> yq_linux_amd64"],
    );
}

#[test]
fn several_programs() {
    check(
        "mediavert",
        &[Elf("mediavert"), Elf("bookvert"), Text("README.md")],
        "flat",
        &["bin/bookvert -> bookvert", "bin/mediavert -> mediavert"],
    );
}

#[test]
fn only_a_bin_directory() {
    check("a", &[Elf("bin/a")], "prefix", &["bin/a -> bin/a"]);
}

#[test]
fn nested() {
    check(
        "a",
        &[
            Text("a/README"),
            Elf("a/build/out/a"),
            Hard("a/build/out/b", "a/build/out/a"),
        ],
        "lone",
        &["bin/a -> build/out/a"],
    );
}

#[test]
fn script_named_after_the_package() {
    check(
        "neofetch",
        &[Script("n/neofetch"), Script("n/install.sh")],
        "flat",
        &["bin/neofetch => neofetch"],
    );
}

#[test]
fn windows() {
    let windows = HOST.with(Platform::WINDOWS);

    // What is in vodka-win64.zip.
    check_for(
        &windows,
        "vodka",
        &[
            Exe("vodka.exe"),
            Gui("vodka-launcher.exe"),
            Text("README.md"),
            Text("scripts/get-runtimes.ps1"),
            Text("shader-replace/002e93a6cc2aa355.compute.dxil"),
        ],
        "flat",
        &[
            "bin/vodka w> vodka.exe",
            "bin/vodka-launcher w> vodka-launcher.exe",
        ],
    );

    check_for(
        &windows,
        "a",
        &[
            Exe("a/bin/a_windows_amd64.EXE"),
            Exe("a/bin/b.dll"),
            Elf("a/bin/c"),
        ],
        "prefix",
        &["bin/a w> bin/a_windows_amd64.EXE"],
    );

    check_for(
        &windows,
        "a",
        &[Exe("x/y/a.exe"), Exe("x/crashpad_handler.exe"), Text("b")],
        "lone",
        &["bin/a w> x/y/a.exe"],
    );
}

#[test]
fn graphical_programs() {
    let tree = tree(&[
        Exe("vodka.exe"),
        Gui("vodka-launcher.exe"),
        Gui("Setup.exe"),
        Gui("unins000.exe"),
        Gui("UnityCrashHandler64.exe"),
        Gui("other/hidden.exe"),
    ]);

    let cx = Context {
        tree: &tree,
        host: &HOST.with(Platform::WINDOWS),
        name: "vodka",
        package: None,
        heuristics: &Heuristics::built_in(),
    };

    let Outcome::Planned(_, mut plan) = decide(&cx) else {
        panic!("rejected");
    };

    let graphical = cx.graphical(&plan);
    let names = graphical.iter().map(|l| l.dest.as_str());
    assert_eq!(names.collect::<Vec<_>>(), ["vodka-launcher"]);

    let before = plan.links.len();
    plan.launch(&graphical[0]);

    let added = plan.links[before..]
        .iter()
        .map(|l| (l.area, l.dest.as_str(), l.source.as_str(), l.kind))
        .collect::<Vec<_>>();

    assert_eq!(
        added,
        [
            (
                Area::Data,
                "applications/vodka-launcher.desktop",
                "vodka-launcher.exe",
                LinkKind::Launcher
            ),
            (
                Area::Data,
                "stuva/icons/vodka-launcher.png",
                "vodka-launcher.exe",
                LinkKind::Icon
            ),
        ]
    );
}

#[test]
fn rejects() {
    for (items, remark) in [
        (
            &[Text("a/Cargo.toml"), Text("a/src/main.rs")][..],
            Some("source code"),
        ),
        (&[Arm("a/a")][..], Some("a is for aarch64-linux")),
        (&[Exe("a/a.exe")][..], Some("--platform windows")),
        (&[Script("a/install.sh"), Text("a/b")][..], None),
        (&[Elf("a/x/b"), Elf("a/y/c")][..], None),
    ] {
        let tree = tree(items);

        let cx = Context {
            tree: &tree,
            host: &HOST,
            name: "a",
            package: None,
            heuristics: &Heuristics::built_in(),
        };

        assert!(matches!(decide(&cx), Outcome::Rejected(reasons) if reasons.len() == 3));

        let remarks = remarks(&cx);

        match remark {
            Some(remark) => assert!(
                remarks
                    .iter()
                    .any(|r| format!("{} {:?}", r.text, r.hint).contains(remark)),
                "{remarks:?}"
            ),
            None => assert!(remarks.is_empty(), "{remarks:?}"),
        }
    }
}

const LINUX: Platform = Platform {
    os: Some(Os::Linux),
    arch: Some(Arch::X86_64),
    libc: None,
};

#[track_caller]
fn check_deb(items: &[Item], expected: &[&str]) -> Vec<String> {
    check_tree(&deb(items), &HOST, Some(LINUX), "a", "system", expected)
}

#[track_caller]
fn check_windows(tree: &Tree, name: &str, expected: &[&str]) -> Vec<String> {
    let host = HOST.with(Platform::WINDOWS);
    check_tree(
        tree,
        &host,
        Some(Platform::WINDOWS),
        name,
        "windows",
        expected,
    )
}

#[track_caller]
fn rejection(tree: &Tree, host: &Host, package: Platform) -> String {
    let cx = Context {
        tree,
        host,
        name: "a",
        package: Some(package),
        heuristics: &Heuristics::built_in(),
    };

    match decide(&cx) {
        Outcome::Planned(strategy, plan) => panic!("{strategy}: {plan:?}"),
        Outcome::Rejected(reasons) => reasons[0].1.clone(),
    }
}

#[test]
fn packages_with_an_application_in_opt() {
    let notes = check_deb(
        &[
            Elf("opt/My App/app"),
            Elf("opt/My App/app-cli"),
            Elf("opt/My App/chrome-sandbox"),
            Elf("opt/My App/helper"),
            File(
                "usr/share/applications/app.desktop",
                "[Desktop Entry]\nExec=\"/opt/My App/app\" %U\n[Desktop Action x]\nExec=\"/opt/My App/helper\" x\n",
            ),
            Text("usr/share/icons/hicolor/16x16/apps/app.png"),
        ],
        &[
            "bin/app -> opt/My App/app",
            "bin/helper -> opt/My App/helper",
            "data/applications/app.desktop ~> usr/share/applications/app.desktop",
            "data/icons/hicolor/16x16/apps/app.png -> usr/share/icons/hicolor/16x16/apps/app.png",
        ],
    );

    assert!(notes.is_empty(), "{notes:?}");
}

#[test]
fn packages_with_links_to_an_application() {
    // Through a link to a directory, and with an entry which is one itself.
    check_deb(
        &[
            Elf("opt/a-1.0/run"),
            Link("opt/a", "/opt/a-1.0"),
            Link("usr/bin/a", "/opt/a/run"),
            Link(
                "usr/share/applications/a.desktop",
                "../../../opt/a-1.0/a.desktop",
            ),
            File("opt/a-1.0/a.desktop", "[Desktop Entry]\nExec=/opt/a/run\n"),
        ],
        &[
            "bin/a -> usr/bin/a",
            "bin/run -> opt/a/run",
            "data/applications/a.desktop ~> usr/share/applications/a.desktop",
        ],
    );
}

#[test]
fn every_directory_for_programs_in_packages() {
    check_deb(
        &[
            Elf("usr/bin/a"),
            // Not the same as what is named after the platform in an archive.
            Elf("usr/bin/x86_64-linux-gnu-b"),
            Elf("sbin/c"),
            Script("usr/sbin/d"),
            Elf("usr/games/e"),
            Elf("usr/local/bin/f"),
            Arm("usr/bin/g"),
            Text("usr/bin/h"),
            Man("usr/share/man/man8/c.8"),
            Man("usr/local/share/man/man1/f.1"),
        ],
        &[
            "bin/a -> usr/bin/a",
            "bin/c -> sbin/c",
            "bin/d => usr/sbin/d",
            "bin/e -> usr/games/e",
            "bin/f -> usr/local/bin/f",
            "bin/x86_64-linux-gnu-b -> usr/bin/x86_64-linux-gnu-b",
            "data/man/man1/f.1 -> usr/local/share/man/man1/f.1",
            "data/man/man8/c.8 -> usr/share/man/man8/c.8",
        ],
    );
}

#[test]
fn applications_in_packages_with_the_same_name() {
    let notes = check_deb(
        &[
            Elf("opt/a/run"),
            Elf("opt/b/run"),
            File(
                "usr/share/applications/a.desktop",
                "[Desktop Entry]\nExec=/opt/a/run\n",
            ),
            File(
                "usr/share/applications/b.desktop",
                "[Desktop Entry]\nExec=/opt/b/run\n",
            ),
        ],
        &[
            "bin/run -> opt/a/run",
            "data/applications/a.desktop ~> usr/share/applications/a.desktop",
        ],
    );

    assert!(
        matches!(notes.as_slice(), [note] if note.contains("b.desktop is left out")),
        "{notes:?}"
    );
}

#[test]
fn scripts_in_packages_with_full_paths() {
    for (script, found) in [
        ("exec /usr/lib/a/a \"$@\"", Some("/usr/lib/a/a")),
        ("cd /usr/lib/a && ./a", Some("/usr/lib/a")),
        (". \"/etc/default/a\"", Some("/etc/default/a")),
        ("exec \"$(dirname \"$0\")/../lib/a/a\"", None),
        (
            "# /usr/lib/a/a\nPATH=/usr/bin:/usr/lib exec python3 /usr/bin/a",
            None,
        ),
    ] {
        let notes = check_deb(
            &[
                Run("usr/bin/a", script),
                Elf("usr/lib/a/a"),
                Text("etc/default/a"),
            ],
            &["bin/a => usr/bin/a"],
        );

        let expected = found.map(|path| {
            format!(
                "usr/bin/a uses {path}, which is not where that is installed, so it might not work"
            )
        });

        assert_eq!(notes, Vec::from_iter(expected), "{script}");
    }
}

#[test]
fn unclear_packages() {
    let package = deb(&[
        Elf("opt/a/x"),
        Elf("opt/a/y"),
        // Not in the package, and not a program.
        File(
            "usr/share/applications/a.desktop",
            "[Desktop Entry]\nExec=/opt/b/x\n",
        ),
        File(
            "usr/share/applications/b.desktop",
            "[Desktop Entry]\nExec=/opt/a/data\n",
        ),
        Text("opt/a/data"),
    ]);

    let reason = rejection(&package, &HOST, LINUX);
    assert!(reason.contains("nothing that can be run here"), "{reason}");

    let windows = HOST.with(Platform::WINDOWS);
    let package = tree(&[Exe("x/b.exe"), Exe("y/c.exe"), Exe("z/unins000.exe")]);
    let reason = rejection(&package, &windows, Platform::WINDOWS);
    assert!(reason.ends_with("for the application: x, y"), "{reason}");

    let package = tree(&[Exe("x/Setup.exe"), Text("a")]);
    let reason = rejection(&package, &windows, Platform::WINDOWS);
    assert!(reason.contains("no programs for Windows"), "{reason}");
}

#[test]
fn packages_for_windows() {
    // What else there is comes with what is in the outermost directory.
    let notes = check_windows(
        &tree(&[
            Text("Common/Vendor/shared.dll"),
            Gui("PFiles/Vendor/App/app.exe"),
            Exe("PFiles/Vendor/App/app-cli.exe"),
            Gui("PFiles/Vendor/App/Uninstall.exe"),
            Exe("PFiles/Vendor/App/crashpad_handler.exe"),
            Exe("PFiles/Vendor/App/resources/elevate.exe"),
        ]),
        "a",
        &[
            "bin/app w> PFiles/Vendor/App/app.exe",
            "bin/app-cli w> PFiles/Vendor/App/app-cli.exe",
        ],
    );

    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(notes[0].starts_with("Uninstall.exe is only used internally"));

    // Next to what it needs.
    check_windows(
        &tree(&[
            Text("other/a"),
            Exe("nu/bin/nu.exe"),
            Exe("nu/bin/less.exe"),
            Exe("nu/lib/x/y.exe"),
            Man("nu/share/man/man1/nu.1"),
        ]),
        "a",
        &[
            "bin/less w> nu/bin/less.exe",
            "bin/nu w> nu/bin/nu.exe",
            "data/man/man1/nu.1 -> nu/share/man/man1/nu.1",
        ],
    );

    // Named after the package, even if it sounds like something internal.
    check_windows(
        &tree(&[Exe("Tools/other.exe"), Gui("App/My Installer.exe")]),
        "my-installer",
        &["bin/My Installer w> App/My Installer.exe"],
    );
}

#[test]
fn applications_of_an_msix() {
    let items = [
        Gui("app/App.exe"),
        Exe("app/resources/svc.exe"),
        Exe("tools/x.exe"),
    ];

    let mut tree = tree(&items);
    tree.applications = vec!["app/App.exe".into(), "app/App.exe".into()];
    check_windows(&tree, "a", &["bin/App w> app/App.exe"]);

    // Goes by the structure if that does not lead anywhere.
    tree.applications = vec!["tools".into()];
    let reason = rejection(&tree, &HOST.with(Platform::WINDOWS), Platform::WINDOWS);
    assert!(reason.contains("app, app/resources, tools"), "{reason}");
}

#[test]
fn unwraps_only_when_links_survive() {
    let t = tree(&[Text("a/b"), Link("a/c", "../a/b")]);
    assert_eq!(t.root.as_str(), "");

    let t = tree(&[Text("a/b"), Link("a/c", "b"), Hard("a/d", "a/b")]);
    assert_eq!(t.root.as_str(), "a");
    assert!(t.file("d".as_ref()).is_some());

    // Through a link to a directory.
    let t = tree(&[
        Text("a/b"),
        Link("c", "a"),
        Link("d", "c/b"),
        Link("e", "e/b"),
    ]);
    assert!(t.file("d".as_ref()).is_some());
    assert!(t.file("c/b".as_ref()).is_some());
    assert!(t.file("c".as_ref()).is_none());
    assert!(t.file("e".as_ref()).is_none());
}

#[test]
fn rejects_unsafe_entries() {
    for items in [
        &[Text("a/b"), Link("a/c", "../../etc")][..],
        &[Text("a/b"), Link("a/c", "/etc")][..],
        // Writing through a link.
        &[Text("x"), Link("a", "b"), Text("a/c")][..],
        &[Text("x"), Hard("a", "missing")][..],
        // Links have to come after what they name.
        &[Hard("a", "x"), Text("x")][..],
    ] {
        assert_eq!(tree(items).rejected.len(), 1);
    }
}
