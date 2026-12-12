use std::path::Path;

use flate2::Compression;
use flate2::write::GzEncoder;

use super::{Area, Context, LinkKind, Outcome, decide, remarks};
use crate::archive::Archive;
use crate::format::tests::{elf_program, pe_program};
use crate::fs::MemoryFs;
use crate::platform::{Arch, Host, Libc, Os, Platform};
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
    Man(&'static str),
    Link(&'static str, &'static str),
    Hard(&'static str, &'static str),
}

use Item::*;

pub(crate) fn tree(items: &[Item]) -> Tree {
    let encoder = GzEncoder::new(Vec::new(), Compression::fast());
    let mut builder = tar::Builder::new(encoder);

    for item in items {
        let mut header = tar::Header::new_gnu();

        let (name, mode, data) = match *item {
            Elf(name) => (name, 0o755, elf_program(62)),
            Arm(name) => (name, 0o755, elf_program(183)),
            Exe(name) => (name, 0o644, pe_program(0x8664, 3)),
            Gui(name) => (name, 0o644, pe_program(0x8664, 2)),
            Script(name) => (name, 0o755, b"#!/bin/sh\n".to_vec()),
            Text(name) => (name, 0o644, b"text".to_vec()),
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

    let data = builder.into_inner().unwrap().finish().unwrap();
    let path = Path::new("/a.tar.gz");
    let fs = MemoryFs::new();
    fs.put(path, &data).unwrap();

    Tree::scan(&fs, Archive::TarGz, path, &|_| {}).unwrap()
}

#[track_caller]
fn check(name: &str, items: &[Item], strategy: &str, expected: &[&str]) {
    check_for(&HOST, name, items, strategy, expected);
}

#[track_caller]
fn check_for(host: &Host, name: &str, items: &[Item], strategy: &str, expected: &[&str]) {
    let tree = tree(items);
    assert!(tree.rejected.is_empty(), "{:?}", tree.rejected);

    let cx = Context {
        tree: &tree,
        host,
        name,
        recipe: None,
        package: None,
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
        }
        Outcome::Rejected(reasons) => panic!("rejected: {reasons:?}"),
    }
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
        recipe: None,
        package: None,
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
            recipe: None,
            package: None,
        };

        assert!(matches!(decide(&cx), Outcome::Rejected(reasons) if reasons.len() == 3));

        let remarks = remarks(&cx);

        match remark {
            Some(remark) => assert!(remarks.iter().any(|r| r.contains(remark)), "{remarks:?}"),
            None => assert!(remarks.is_empty(), "{remarks:?}"),
        }
    }
}

#[test]
fn unwraps_only_when_links_survive() {
    let t = tree(&[Text("a/b"), Link("a/c", "../a/b")]);
    assert_eq!(t.root.as_str(), "");

    let t = tree(&[Text("a/b"), Link("a/c", "b"), Hard("a/d", "a/b")]);
    assert_eq!(t.root.as_str(), "a");
    assert!(t.file("d".as_ref()).is_some());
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
