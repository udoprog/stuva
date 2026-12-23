//! Packages made for a package manager.

use crate::test_memory::MemoryExt;
use std::path::PathBuf;

use kolli::{deb, msi, msix, rpm};

use crate::fixtures::{Item, bundle, program, tar, tar_gz, target, xz_with_window, zip};
use crate::server::Asset;
use crate::windows::windows_program;
use crate::{ASKS_WINDOWS, Env, Output, pairs};

type Pack = fn(&str) -> Vec<u8>;

const DEB: (&str, Pack) = ("tool.deb", tool_deb);
const RPM: (&str, Pack) = ("tool.rpm", tool_rpm);
const MSI: (&str, Pack) = ("setup.msi", tool_msi);
const MSIX: (&str, Pack) = ("setup.msix", tool_msix);
const BUNDLE: (&str, Pack) = ("setup.msixbundle", tool_bundle);

/// A program for Linux on x86-64, whatever the test is running on.
pub fn linux_program(text: &str) -> Vec<u8> {
    let mut out = vec![0; 64];
    out[..7].copy_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1, 1]);
    out[16] = 2;
    out[18] = 62;
    out.extend_from_slice(text.as_bytes());
    out
}

fn exe(version: &str) -> Vec<u8> {
    let mut out = windows_program(false, None, &[]);
    out.extend_from_slice(version.as_bytes());
    out
}

fn tool_deb(version: &str) -> Vec<u8> {
    let mut builder = deb::Builder::new("tool", deb::Architecture::Amd64);
    builder.version(format!("1:{version}-2"));
    let program = builder.insert_file("usr/bin/tool");
    program.mode(0o755).contents(linux_program(version));
    let data = builder.insert_file("usr/share/tool/data");
    data.mode(0o644).contents(version.into());

    let mut out = Vec::new();
    builder.write_to(&mut out).unwrap();
    out
}

fn tool_rpm(version: &str) -> Vec<u8> {
    let mut builder = rpm::Builder::new("tool", "x86_64");
    builder.version(version).release("3.fc43");
    let program = builder.insert_file("usr/bin/tool");
    program.mode(0o100755).contents(linux_program(version));
    let data = builder.insert_file("usr/share/tool/data");
    data.mode(0o100644).contents(version.into());

    let mut out = Vec::new();
    builder.write_to(&mut out).unwrap();
    out
}

fn tool_msi(version: &str) -> Vec<u8> {
    let mut builder = msi::Builder::new("Tool", msi::Architecture::X64);
    builder.version(version);
    let program = builder.insert_file("bin/tool.exe");
    program.contents(exe(version));
    let data = builder.insert_file("share/tool/data");
    data.contents(version.into());

    let mut out = Vec::new();
    builder.write_to(&mut out).unwrap();
    out
}

fn tool_msix(version: &str) -> Vec<u8> {
    msix_for(msix::Architecture::X64, version)
}

fn msix_for(arch: msix::Architecture, version: &str) -> Vec<u8> {
    let mut program = exe(version);

    let machine = match arch {
        msix::Architecture::X86 => 0x14cu16,
        msix::Architecture::Arm64 => 0xaa64,
        _ => 0x8664,
    };

    program[68..70].copy_from_slice(&machine.to_le_bytes());

    let mut builder = msix::Builder::new("Tool", arch);
    builder.version(version);
    builder.insert_binary("bin/tool.exe").contents(program);
    let data = builder.insert_file("share/tool/data");
    data.contents(version.into());

    let mut out = Vec::new();
    builder.write_to(&mut out).unwrap();
    out
}

const X64: &str = r#"Type="application" Architecture="x64""#;
const ARM64: &str = r#"Type="application" Architecture="arm64""#;
const X86: &str = r#"Type="application" Architecture="x86""#;
const NEUTRAL: &str = r#"Type="application" Architecture="neutral""#;

/// Has something for two architectures, and what only goes along with them.
fn tool_bundle(version: &str) -> Vec<u8> {
    let package = |arch| msix_for(arch, version);
    let resource = r#"Type="resource" Architecture="x64""#;
    let stub = format!(r#"{X64} IsStub="true""#);

    bundle(&[
        ("language-sv.msix", resource, b"not a package".to_vec()),
        ("stub.msix", &stub, b"not a package".to_vec()),
        ("arm64.msix", ARM64, package(msix::Architecture::Arm64)),
        ("x64.msix", X64, package(msix::Architecture::X64)),
    ])
}

const CONTROL: &[u8] = b"Package: tool\nVersion: 1.0-1\nArchitecture: all\n";

/// A deb with anything in it, which the builder does not allow.
pub fn deb_of(items: &[Item<'_>]) -> Vec<u8> {
    deb_with("data.tar", tar(items))
}

/// A deb with the given member for its files.
fn deb_with(data_name: &str, data: Vec<u8>) -> Vec<u8> {
    let control = tar(&[Item::File("control", CONTROL)]);
    deb_members(control, data_name, data)
}

fn deb_members(control: Vec<u8>, data_name: &str, data: Vec<u8>) -> Vec<u8> {
    let mut out = b"!<arch>\n".to_vec();

    for (name, data) in [
        ("debian-binary", b"2.0\n".to_vec()),
        ("control.tar", control),
        (data_name, data),
    ] {
        let size = data.len();
        let header = format!("{name:<16}{:<12}{:<6}{:<6}{:<8}{size:<10}`\n", 0, 0, 0, 644);
        out.extend(header.as_bytes());
        out.extend(&data);
        out.resize(out.len().next_multiple_of(2), b'\n');
    }

    out
}

/// A file in [`rpm_of`], with its path, mode, inode and contents, which is the
/// target of a symbolic link.
type RpmFile<'a> = (&'a str, u16, u32, &'a [u8]);

/// An rpm with anything in it, which the builder does not allow. Files with the
/// same inode are the same, and the contents come with the last of them.
fn rpm_of(files: &[RpmFile<'_>]) -> Vec<u8> {
    rpm_with(files, None)
}

/// Like [`rpm_of`], with a payload which is compressed with xz if a size of its
/// dictionary is given.
fn rpm_with(files: &[RpmFile<'_>], window: Option<u32>) -> Vec<u8> {
    const INT16: u32 = 3;
    const INT32: u32 = 4;
    const STRING: u32 = 6;
    const STRINGS: u32 = 8;

    let strings = |texts: &mut dyn Iterator<Item = &str>| {
        texts.flat_map(|s| [s.as_bytes(), b"\0"].concat()).collect()
    };
    let ints = |ints: &mut dyn Iterator<Item = u32>| ints.flat_map(u32::to_be_bytes).collect();

    let is_link = |mode: u16| mode & 0o170000 == 0o120000;
    let target = |file: &RpmFile<'_>| if is_link(file.1) { file.3 } else { b"" }.to_vec();
    let targets = files.iter().map(target).collect::<Vec<_>>();

    // Those which are the same all have the size of what is in them.
    let size = |file: &RpmFile<'_>| {
        let same = files.iter().filter(|other| other.2 == file.2);
        same.map(|other| other.3.len() as u32).max().unwrap()
    };

    let count = files.len() as u32;
    let paths = files.iter().map(|f| f.0.rsplit_once('/').unwrap());
    let paths = paths.collect::<Vec<_>>();
    let dirs = paths.iter().map(|p| format!("/{}/", p.0));
    let dirs = dirs.collect::<Vec<_>>();
    let modes: Vec<u8> = files.iter().flat_map(|f| f.1.to_be_bytes()).collect();
    let mut targets = targets.iter().map(|t| std::str::from_utf8(t).unwrap());

    let mut tags: Vec<(u32, u32, u32, Vec<u8>)> = vec![
        (1000, STRING, 1, b"tool\0".to_vec()),
        (1001, STRING, 1, b"1.0\0".to_vec()),
        (1002, STRING, 1, b"1\0".to_vec()),
        (1022, STRING, 1, b"noarch\0".to_vec()),
        (1028, INT32, count, ints(&mut files.iter().map(size))),
        (1030, INT16, count, modes),
        (1034, INT32, count, ints(&mut files.iter().map(|_| 0))),
        (1036, STRINGS, count, strings(&mut targets)),
        (1095, INT32, count, ints(&mut files.iter().map(|_| 1))),
        (1096, INT32, count, ints(&mut files.iter().map(|f| f.2))),
        (1116, INT32, count, ints(&mut (0..count))),
        (
            1117,
            STRINGS,
            count,
            strings(&mut paths.iter().map(|p| p.1)),
        ),
        (
            1118,
            STRINGS,
            count,
            strings(&mut dirs.iter().map(String::as_str)),
        ),
        (1124, STRING, 1, b"cpio\0".to_vec()),
    ];

    if window.is_some() {
        tags.push((1125, STRING, 1, b"xz\0".to_vec()));
    }

    let (mut index, mut store) = (Vec::new(), Vec::new());

    for (tag, kind, count, data) in &tags {
        store.resize(store.len().next_multiple_of(4), 0);

        for value in [*tag, *kind, store.len() as u32, *count] {
            index.extend(value.to_be_bytes());
        }

        store.extend(data);
    }

    let header = |count: u32, size: u32| {
        let intro = [0x8e, 0xad, 0xe8, 1, 0, 0, 0, 0];
        [&intro[..], &count.to_be_bytes(), &size.to_be_bytes()].concat()
    };

    let mut out = vec![0; 96];
    out[..4].copy_from_slice(&[0xed, 0xab, 0xee, 0xdb]);
    out.extend(header(0, 0));
    out.extend(header(tags.len() as u32, store.len() as u32));
    out.extend(index);
    out.extend(store);

    let mut payload = Vec::new();

    let mut entry = |name: &str, mode: u16, inode: u32, data: &[u8]| {
        let (size, len) = (data.len() as u32, name.len() as u32 + 1);
        payload.extend(b"070701");

        for field in [inode, mode.into(), 0, 0, 1, 0, size, 0, 0, 0, 0, len, 0] {
            payload.extend(format!("{field:08x}").as_bytes());
        }

        payload.extend([name.as_bytes(), b"\0"].concat());
        payload.resize(payload.len().next_multiple_of(4), 0);
        payload.extend(data);
        payload.resize(payload.len().next_multiple_of(4), 0);
    };

    for (path, mode, inode, data) in files {
        entry(&format!("./{path}"), *mode, *inode, data);
    }

    entry("TRAILER!!!", 0, 0, b"");

    match window {
        Some(size) => out.extend(xz_with_window(&payload, size)),
        None => out.extend(payload),
    }

    out
}

impl Env {
    /// Put a package somewhere, and get the arguments that install it.
    fn package_file(&self, name: &str, data: Vec<u8>) -> Vec<String> {
        let path = self.path(name);
        self.put(&path, data);
        let mut args = vec![String::from("install"), path.to_str().unwrap().to_owned()];

        if name.contains(".msi") {
            args.extend(["--platform", "windows"].map(String::from));
        } else if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            args.extend(["--platform", "x86_64-linux"].map(String::from));
        }

        args
    }

    async fn install_package(&self, name: &str, data: Vec<u8>) -> Output {
        let args = self.package_file(name, data);
        self.ok(&args.iter().map(String::as_str).collect::<Vec<_>>())
            .await
    }

    async fn rejects_package(&self, name: &str, data: Vec<u8>, expected: &str) -> Output {
        let args = self.package_file(name, data);
        let args = args.iter().map(String::as_str).collect::<Vec<_>>();
        let output = self.fails(&args, expected).await;
        assert!(self.bin().is_empty(), "{name}");
        assert_eq!(self.fs.list(self.unpacked("")), [] as [PathBuf; 0]);
        assert_eq!(self.ok(&["list"]).await.stdout, "", "{name}");
        output
    }
}

#[tokio::test]
async fn life_cycle_of_every_format() {
    for ((name, pack), program, suffix, data) in [
        (DEB, "usr/bin/tool", "", "usr/share/tool/data"),
        (RPM, "usr/bin/tool", "", "usr/share/tool/data"),
        (MSI, "bin/tool.exe", "", "share/tool/data"),
        (MSIX, "bin/tool.exe", ".0", "share/tool/data"),
        (BUNDLE, "bin/tool.exe", ".0", "share/tool/data"),
    ] {
        let env = Env::new().await;
        let [old, new] = ["1.2.3", "1.3.0"].map(|version| format!("{version}{suffix}"));
        let (old_data, new_data) = (format!("tool/{old}/{data}"), format!("tool/{new}/{data}"));

        // Some of them have the time that they were made in them.
        let package = pack("1.2.3");
        let output = env.install_package(name, package.clone()).await;
        let installed = format!("Installed tool {old} (tool)");
        assert!(output.stderr.contains(&installed), "{output:#?}");
        assert_eq!(env.read(env.package(&old_data)), b"1.2.3");
        env.ok(&["verify"]).await;

        // The same one, and then the same one over what is there.
        let output = env.install_package(name, package.clone()).await;
        assert!(output.stderr.contains("already installed"), "{output:#?}");
        let mut args = env.package_file(name, package);
        args.push(String::from("--force"));
        env.ok(&args.iter().map(String::as_str).collect::<Vec<_>>())
            .await;

        env.install_package(name, pack("1.3.0")).await;
        assert_eq!(env.read(env.package(&new_data)), b"1.3.0");
        assert_eq!(env.read(env.package(&old_data)), b"1.2.3");
        let used = env.package(&format!("tool/{new}/{program}"));
        assert!(env.read(used).ends_with(b"1.3.0"));
        env.ok(&["verify"]).await;

        env.put(env.package(&new_data), "changed");
        env.fails(&["verify"], "").await;
        env.put(env.package(&new_data), "1.3.0");

        env.ok(&["use", &format!("tool@{old}")]).await;
        env.ok(&["remove", "tool"]).await;
        assert!(env.bin().is_empty());
        assert_eq!(env.ok(&["list"]).await.stdout, "");
    }
}

#[tokio::test]
async fn from_a_url() {
    let env = Env::new().await;
    env.server.file("download", tool_deb("1.0"));
    let url = env.server.url("files/download");
    env.ok(&["install", &url, "--platform", "x86_64-linux"])
        .await;
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0/usr/bin/tool")]));
}

/// Some packages leave the owner of what is in their control archive blank.
#[tokio::test]
async fn deb_with_a_blank_owner() {
    let mut header = tar::Header::new_old();
    header.set_path("./control").unwrap();
    header.set_size(CONTROL.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(0);
    header.set_cksum();
    assert_eq!(header.as_old().uid, [0; 8]);
    assert_eq!(header.as_old().gid, [0; 8]);

    let mut control = header.as_bytes().to_vec();
    control.extend(CONTROL);
    control.resize(control.len().next_multiple_of(512) + 1024, 0);

    let data = tar(&[Item::Program("usr/bin/tool", linux_program("1.0"))]);
    let env = Env::new().await;
    let package = deb_members(control, "data.tar", data);
    env.install_package("tool.deb", package).await;
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0/usr/bin/tool")]));
}

#[tokio::test]
async fn identified_by_metadata() {
    let env = Env::new().await;

    for ((_, pack), file, expected) in [
        (
            DEB,
            "other_9.deb",
            [
                "name      tool (from the metadata of the package)",
                "version   1.2.3 (from the metadata of the package)",
                "platform  x86_64-linux",
            ],
        ),
        (
            RPM,
            "other.rpm",
            [
                "name      tool (from the metadata of the package)",
                "version   1.2.3 (from the metadata of the package)",
                "platform  x86_64-linux",
            ],
        ),
        (
            MSI,
            "my-app-9-x64.msi",
            [
                "name      my-app (from the name of the archive)",
                "version   1.2.3 (from the metadata of the package)",
                "platform  x86_64-windows",
            ],
        ),
        (
            MSIX,
            "installer.msix",
            [
                "name      tool (from the metadata of the package)",
                "version   1.2.3.0 (from the metadata of the package)",
                "platform  x86_64-windows",
            ],
        ),
        (
            BUNDLE,
            "installer.msixbundle",
            [
                "name      tool (from the metadata of the package)",
                "version   1.2.3.0 (from the metadata of the package)",
                "platform  x86_64-windows",
            ],
        ),
    ] {
        let path = env.path(file);
        env.put(&path, pack("1.2.3"));
        let path = path.to_str().unwrap();
        let output = env.ok(&["inspect", path]).await;

        for expected in expected {
            assert!(output.stdout.contains(expected), "{expected}: {output:#?}");
        }

        let output = env.ok(&["inspect", path, "--as", "mine@2"]).await;
        assert!(
            output.stdout.contains("mine (from as given)"),
            "{output:#?}"
        );
    }
}

#[tokio::test]
async fn windows_is_asked_about() {
    for (name, pack) in [MSI, MSIX, BUNDLE] {
        let env = Env::new().await;
        let path = env.path(name);
        env.put(&path, pack("1.0.0"));
        let args = ["install", path.to_str().unwrap()];

        env.fails_hinting(&args, "", &["use --platform windows"])
            .await;

        let output = env.answer(&args, &[(ASKS_WINDOWS, "n")]).await;
        assert!(!output.ok, "{output:#?}");
        assert!(output.stderr.contains("declined"), "{output:#?}");

        let output = env.answer(&args, &[(ASKS_WINDOWS, "y")]).await;
        assert!(output.ok, "{output:#?}");
        assert!(env.exists(env.path("bin/tool")));
    }
}

#[tokio::test]
async fn other_platforms_are_refused() {
    let env = Env::new().await;

    // Nothing in this tells what it is for.
    let script = Item::Script("usr/bin/tool", b"#!/bin/sh\n");
    let scripts = deb_of(&[script]);

    for (name, data) in [
        ("tool.deb", tool_deb("1.0")),
        ("tool.rpm", tool_rpm("1.0")),
        ("scripts.deb", scripts),
    ] {
        let path = env.path(name);
        env.put(&path, data);
        let path = path.to_str().unwrap();
        let args = ["install", path, "--platform", "aarch64-macos"];
        env.fails(&args, "this is a package for").await;
    }

    assert!(env.bin().is_empty());
}

#[tokio::test]
async fn hard_links_in_an_rpm() {
    let env = Env::new().await;
    let script = b"#!/bin/sh\n";

    // The contents come with the last one.
    let package = rpm_of(&[
        ("usr/bin/a", 0o100755, 5, b""),
        ("usr/bin/b", 0o100755, 5, b""),
        ("usr/bin/tool", 0o100755, 5, script),
        ("usr/share/doc", 0o100644, 6, b"doc"),
    ]);

    env.install_package("tool.rpm", package).await;

    assert_eq!(
        env.commands(),
        ["a", "b", "tool"],
        "every name of it is a program"
    );

    for name in ["a", "b", "tool"] {
        let path = env.package(&format!("tool/1.0/usr/bin/{name}"));
        assert_eq!(env.read(path), script);
    }

    env.ok(&["verify"]).await;
    env.ok(&["remove", "tool"]).await;
}

#[tokio::test]
async fn absolute_links() {
    let script: &[u8] = b"#!/bin/sh\n";

    let links = [
        ("usr/bin/tool", "/opt/tool/run"),
        ("usr/bin/through", "/opt/current/run"),
        ("opt/current", "/opt/tool"),
        ("usr/share/dir", "/usr/share"),
        // None of these are in the package.
        ("usr/bin/editor", "/etc/alternatives/editor"),
        ("usr/bin/up", "/../../etc/passwd"),
        ("usr/bin/loop", "/usr/bin/loop"),
        ("usr/share/root", "/"),
        ("usr/share/indirect", "/usr/bin/editor"),
    ];

    let mut items = vec![Item::Script("opt/tool/run", script)];
    items.extend(links.map(|(name, target)| Item::Link(name, target)));

    let mut files = vec![("opt/tool/run", 0o100755, 1, script)];
    files.extend(
        (2..)
            .zip(links)
            .map(|(i, (name, target))| (name, 0o120777, i, target.as_bytes())),
    );

    for (name, package) in [("tool.deb", deb_of(&items)), ("tool.rpm", rpm_of(&files))] {
        let env = Env::new().await;
        let output = env.install_package(name, package).await;

        for expected in [
            "left out links to what is not in the package",
            "usr/bin/editor to /etc/alternatives/editor",
            "and 1 more",
        ] {
            assert!(output.stderr.contains(expected), "{expected}: {output:#?}");
        }

        let link = |path: &str| {
            let path = env.unpacked(&format!("tool/1.0/{path}"));
            let target = env.fs.read_link(&path).ok();
            target.map(|target| target.to_str().unwrap().to_owned())
        };

        for (path, target) in [
            ("usr/bin/tool", Some("../../opt/tool/run")),
            ("usr/bin/through", Some("../../opt/current/run")),
            ("opt/current", Some("tool")),
            ("usr/share/dir", Some(".")),
            ("usr/bin/editor", None),
            ("usr/bin/up", None),
            ("usr/bin/loop", None),
            ("usr/share/root", None),
            ("usr/share/indirect", None),
        ] {
            assert_eq!(link(path).as_deref(), target, "{path}");
        }

        assert_eq!(env.commands(), ["through", "tool"]);
        let through = env.package("tool/1.0/usr/bin/through");
        assert_eq!(env.read(through), script);
        env.ok(&["verify"]).await;
        env.ok(&["remove", "tool"]).await;
    }
}

#[tokio::test]
async fn application_in_opt() {
    // What it is called in German is not UTF-8.
    let entry = b"[Desktop Entry]\nName=App\nName[de]=\xc4pp\nExec=\"/opt/My App/app\" %U\nIcon=app\nPath=/opt/My App\n[Desktop Action new]\nExec=\"/opt/My App/app\" --new\nIcon=/opt/My App/new.png\n";
    let script = b"#!/bin/sh\nexec '/opt/My App/app' --cli\n";

    for icon in [
        "usr/share/pixmaps/app.png",
        "usr/share/icons/hicolor/16x16/apps/app.png",
    ] {
        let items = || {
            [
                Item::Program("opt/My App/app", linux_program("1")),
                Item::Program("opt/My App/chrome-sandbox", linux_program("2")),
                Item::File("opt/My App/new.png", b"new"),
                Item::Script("usr/sbin/app-cli", script),
                Item::File("usr/share/applications/app.desktop", entry),
                Item::File(icon, b"icon"),
            ]
        };

        let env = Env::new().await;
        let output = env.install_package("tool.deb", deb_of(&items())).await;
        let expected =
            "usr/sbin/app-cli uses /opt/My App/app, which is not where that is installed";
        assert!(output.stderr.contains(expected), "{output:#?}");

        assert_eq!(env.commands(), ["app", "app-cli"]);
        let program = env.package("tool/1.0/opt/My App/app");
        assert!(env.read(program).ends_with(b"1"));

        let dir = env.unpacked("tool/1.0");
        let dir = dir.to_str().unwrap();
        let app = env.path("bin/app");
        let app = app.to_str().unwrap();

        let icon = if icon.contains("pixmaps") {
            format!("{dir}/{icon}")
        } else {
            assert!(env.exists(env.path("share/icons/hicolor/16x16/apps/app.png")));
            String::from("app")
        };

        assert_eq!(
            env.text("share/applications/app.desktop"),
            format!(
                "# stuva-package: tool\n[Desktop Entry]\nName=App\nName[de]=\u{fffd}pp\nExec={app} %U\nIcon={icon}\nPath={dir}/opt/My App\n[Desktop Action new]\nExec={app} --new\nIcon={dir}/opt/My App/new.png\n"
            )
        );

        env.ok(&["verify"]).await;
        env.ok(&["remove", "tool"]).await;
        assert!(env.bin().is_empty());
        assert!(!env.exists(env.path("share/applications/app.desktop")));
    }
}

#[tokio::test]
async fn nested_msi() {
    let mut builder = msi::Builder::new("App", msi::Architecture::X64);
    builder.version("1.0.0");

    for path in [
        "PFiles/Vendor/App/app.exe",
        "PFiles/Vendor/App/Uninstall.exe",
        "PFiles/Vendor/App/resources/elevate.exe",
    ] {
        builder.insert_file(path).contents(exe(path));
    }

    let shared = builder.insert_file("Common/Vendor/shared.dll");
    shared.contents(b"MZ".to_vec());

    let mut package = Vec::new();
    builder.write_to(&mut package).unwrap();

    let env = Env::new().await;
    let output = env.install_package("app.msi", package).await;
    assert!(
        output.stderr.contains("Uninstall.exe is only used"),
        "{output:#?}"
    );
    assert_eq!(env.commands(), ["app"]);
    let script = env.text("bin/app");
    assert!(
        script.contains("app/1.0.0/PFiles/Vendor/App/app.exe'"),
        "{script}"
    );
    env.ok(&["verify"]).await;
    env.ok(&["remove", "app"]).await;
}

#[tokio::test]
async fn msix_goes_by_its_manifest() {
    // The case is not always the same, and neither are the separators.
    let manifest = br#"<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"><Identity Name="tool" Version="1.0.0.0" Publisher="CN=a" ProcessorArchitecture="x64"/><Applications><Application Id="A" Executable="App\Tool.exe"/></Applications></Package>"#;

    let package = zip(&[
        Item::File("AppxManifest.xml", manifest),
        Item::Program("app/tool.exe", exe("1")),
        Item::Program("app/other.exe", exe("2")),
        Item::Program("svc/service.exe", exe("3")),
    ]);

    let env = Env::new().await;
    env.install_package("tool.msix", package).await;
    assert_eq!(env.commands(), ["tool"]);
    let script = env.text("bin/tool");
    assert!(script.contains("tool/1.0.0.0/app/tool.exe'"), "{script}");
}

/// Which machine the program that is installed is for.
fn machine(env: &Env, version: &str) -> u16 {
    let program = env.read(env.package(&format!("tool/{version}/bin/tool.exe")));
    u16::from_le_bytes([program[68], program[69]])
}

#[tokio::test]
async fn bundles_go_by_the_platform() {
    let both = tool_bundle("1.0.0");
    let only = |name: &'static str, attributes, arch| (name, attributes, msix_for(arch, "1.0.0"));
    let x86 = || only("x86.msix", X86, msix::Architecture::X86);
    let x64 = || only("x64.msix", X64, msix::Architecture::X64);
    let neutral = || only("neutral.msix", NEUTRAL, msix::Architecture::Neutral);

    for (platform, data, expected) in [
        ("x86_64-windows", &both, 0x8664),
        ("aarch64-windows", &both, 0xaa64),
        // Runs on what it is not made for, with the closest one first.
        ("x86_64-windows", &bundle(&[x86()]), 0x14c),
        ("aarch64-windows", &bundle(&[x86(), x64()]), 0x8664),
        ("x86_64-windows", &bundle(&[x86(), neutral()]), 0x8664),
        (
            "x86_64-windows",
            &bundle(&[neutral(), x86(), x64()]),
            0x8664,
        ),
        ("x86-windows", &bundle(&[x64(), x86()]), 0x14c),
    ] {
        let env = Env::new().await;
        let path = env.path("tool.msixbundle");
        env.put(&path, data);
        let path = path.to_str().unwrap();

        env.ok(&["install", path, "--platform", platform]).await;
        assert_eq!(machine(&env, "1.0.0.0"), expected, "{platform}");
        env.ok(&["verify"]).await;
    }
}

#[tokio::test]
async fn bundles_without_anything_that_fits() {
    let package = |arch| msix_for(arch, "1.0.0");
    let x64 = || package(msix::Architecture::X64);
    let arm64 = || package(msix::Architecture::Arm64);
    let odd = r#"Type="application" Architecture="x86a64""#;

    for (data, expected) in [
        (
            bundle(&[("b", odd, x64()), ("a", ARM64, arm64())]),
            "nothing in the bundle is for x86_64-windows, since what it has is for arm64, x86a64",
        ),
        (
            bundle(&[("a", r#"Type="resource""#, x64())]),
            "there is no application in the bundle",
        ),
        (
            bundle(&[("a", X64, x64()), ("b", X64, x64())]),
            "there are several packages for x64 in the bundle",
        ),
        (
            bundle(&[("a", X64, arm64())]),
            "a in the bundle is for arm64, while the bundle says that it is for x64",
        ),
        (
            bundle(&[("a", X64, b"not a package".to_vec())]),
            "failed to read msixbundle package",
        ),
    ] {
        let env = Env::new().await;
        let path = env.path("tool.msixbundle");
        env.put(&path, data);
        let args = ["install", path.to_str().unwrap()];
        let args = [&args[..], &["--platform", "x86_64-windows"]].concat();
        env.fails(&args, expected).await;
        assert!(env.bin().is_empty());
        assert_eq!(env.fs.list(env.unpacked("")), [] as [PathBuf; 0]);
    }
}

#[tokio::test]
async fn bundles_stay_with_the_platform() {
    let env = Env::new().await;
    let path = env.path("tool.msixbundle");
    env.put(&path, tool_bundle("1.0.0"));
    let args = ["install", path.to_str().unwrap()];
    let with = |more: &[&'static str]| [&args[..], more].concat();

    env.ok(&with(&["--platform", "aarch64-windows"])).await;
    let output = env.ok(&args).await;
    assert!(output.stderr.contains("already installed"), "{output:#?}");
    env.ok(&with(&["--force"])).await;
    assert_eq!(machine(&env, "1.0.0.0"), 0xaa64);

    let output = env.ok(&["info", "tool"]).await;
    let expected = "--as tool@1.0.0.0 --platform <PLATFORM> --force";
    assert!(output.stdout.contains(expected), "{output:#?}");

    // The other one has the same name and version, and is in the same file.
    let other = with(&["--platform", "x86_64-windows"]);
    let expected = "already installed from another package in the same bundle";
    env.fails(&other, expected).await;
    assert_eq!(machine(&env, "1.0.0.0"), 0xaa64);
    env.ok(&["verify"]).await;

    env.ok(&[&other[..], &["--force"]].concat()).await;
    assert_eq!(machine(&env, "1.0.0.0"), 0x8664);
    env.ok(&["verify"]).await;
    env.ok(&["remove", "tool"]).await;
}

#[tokio::test]
async fn bundles_from_releases() {
    let env = Env::new().await;
    let release = |version: &str| {
        let name = format!("Tool_{version}_x86_x64_arm64.msixbundle");
        let assets = vec![
            Asset::new("notes.txt", b"notes".to_vec()),
            Asset::new(&name, tool_bundle(version)),
        ];
        let tag = format!("v{version}");
        env.server.release("owner/tool", &tag, assets);
    };
    release("1.0.0");

    let args = ["install", "owner/tool"];
    env.fails_hinting(&args, "", &["use --platform windows"])
        .await;
    let output = env.answer(&args, &[(ASKS_WINDOWS, "y")]).await;
    assert!(output.ok, "{output:#?}");
    env.ok(&["remove", "tool"]).await;

    env.ok(&[&args[..], &["--platform", "aarch64-windows"]].concat())
        .await;
    assert_eq!(machine(&env, "1.0.0"), 0xaa64);

    release("1.1.0");
    env.ok(&["update"]).await;
    assert_eq!(machine(&env, "1.1.0"), 0xaa64);

    // Installs the same one, without saying what it is for.
    let output = env.ok(&["info", "tool@1.1.0"]).await;
    let expected = "stuva install owner/tool@v1.1.0 --as tool@1.1.0 --asset Tool_1.1.0_x86_x64_arm64.msixbundle --current";
    assert!(output.stdout.contains(expected), "{output:#?}");
    let mut args = expected.split(' ').skip(1).collect::<Vec<_>>();
    args.push("copy");
    env.ok(&args).await;
    let output = env.ok(&["info", "tool"]).await;
    assert!(output.stdout.contains("current (copy)"), "{output:#?}");
    assert_eq!(machine(&env, "1.1.0"), 0xaa64);
    env.ok(&["verify"]).await;
}

#[tokio::test]
async fn unsafe_packages() {
    let env = Env::new().await;
    let script = Item::Script("usr/bin/tool", b"#!/bin/sh\n");

    for (name, item) in [
        ("parent.deb", Item::Raw("../../../../../outside", b"x")),
        ("link.deb", Item::Link("usr/up", "../../outside")),
        ("within.deb", Item::Raw("usr/../../outside", b"x")),
    ] {
        let package = deb_of(&[Item::Script("usr/bin/tool", b"#!/bin/sh\n"), item]);
        env.rejects_package(name, package, "entries which can't be unpacked")
            .await;
    }

    // Nothing can be put where a link that is left out leads.
    let package = deb_of(&[
        script,
        Item::Link("x", "/etc"),
        Item::Raw("x/outside", b"x"),
    ]);
    env.rejects_package("through.deb", package, "entries which can't be unpacked")
        .await;

    let package = rpm_of(&[
        ("usr/bin/tool", 0o100755, 1, b"#!/bin/sh\n"),
        ("../../outside", 0o100644, 2, b"x"),
    ]);
    env.rejects_package("parent.rpm", package, "entries which can't be unpacked")
        .await;

    let manifest = r#"<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"><Identity Name="tool" Version="1.0.0.0" Publisher="CN=a"/></Package>"#;

    for path in ["../outside", "..\\outside", "%2e%2e/outside"] {
        let package = zip(&[
            Item::File("AppxManifest.xml", manifest.as_bytes()),
            Item::Raw(path, b"x"),
        ]);
        env.rejects_package("parent.msix", package, "entries which can't be unpacked")
            .await;
    }

    let outside = |path: &PathBuf| path.ends_with("outside");
    assert!(!env.fs.list("/").iter().any(outside));
}

#[tokio::test]
async fn truncated_packages_leave_nothing_behind() {
    for (name, pack) in [DEB, RPM, MSI, MSIX, BUNDLE] {
        let env = Env::new().await;
        let package = pack("1.0.0");

        for end in [20, 200, package.len() / 2, package.len() - 30] {
            env.rejects_package(name, package[..end].to_vec(), "").await;
        }

        env.install_package(name, package).await;
    }
}

/// The end of the last package could be taken for that of the bundle.
#[tokio::test]
async fn bundles_cut_off_after_a_package() {
    let env = Env::new().await;
    let package = tool_msix("1.0.0");
    let data = bundle(&[("a", X64, package.clone())]);
    let at = data.windows(package.len()).position(|w| w == package);
    let end = at.unwrap() + package.len();

    for end in [end, end + 10] {
        let expected = "the end of the zip archive is missing";
        env.rejects_package("tool.msix", data[..end].to_vec(), expected)
            .await;
    }
}

#[tokio::test]
async fn packages_with_a_large_window() {
    const SCRIPT: &[u8] = b"#!/bin/sh\n";
    type WithWindow = fn(u32) -> Vec<u8>;

    let deb = |window| {
        let data = tar(&[Item::Script("usr/bin/tool", SCRIPT)]);
        deb_with("data.tar.xz", xz_with_window(&data, window))
    };

    let rpm = |window| rpm_with(&[("usr/bin/tool", 0o100755, 1, SCRIPT)], Some(window));

    let packs: [(&str, WithWindow); 2] = [("tool.deb", deb), ("tool.rpm", rpm)];

    for (name, pack) in packs {
        let env = Env::new().await;
        env.rejects_package(name, pack(384 << 20), "memory limit reached")
            .await;
        env.install_package(name, pack(256 << 20)).await;
        let installed = env.package("tool/1.0/usr/bin/tool");
        assert_eq!(env.read(installed), SCRIPT, "{name}");
    }
}

#[tokio::test]
async fn msi_with_files_outside_of_it() {
    let env = Env::new().await;
    let mut package = tool_msi("1.0");

    // A cabinet in the package itself has a name which starts with this.
    let name = b"#files.cab";
    let at = package.windows(name.len()).position(|w| w == name).unwrap();
    package[at] = b'x';

    env.rejects_package("tool.msi", package, "in a file that comes with it")
        .await;
}

#[tokio::test]
async fn zips_with_and_without_a_manifest() {
    let env = Env::new().await;
    let program = exe("1");
    let item = || Item::Program("tool.exe", program.clone());

    // Only counts at the root.
    let nested = Item::File("doc/AppxManifest.xml", b"not a manifest");
    let path = env.path("tool-1.0.zip");
    env.put(&path, zip(&[item(), nested]));
    let output = env.ok(&["inspect", path.to_str().unwrap()]).await;
    assert!(
        output.stdout.contains("platform  not mentioned"),
        "{output:#?}"
    );
    assert!(output.stdout.contains("doc/"), "{output:#?}");

    // The name does not matter.
    let path = env.path("setup.zip");
    env.put(&path, tool_msix("1.0.0"));
    let output = env.ok(&["inspect", path.to_str().unwrap()]).await;
    assert!(output.stdout.contains("x86_64-windows"), "{output:#?}");
    assert!(!output.stdout.contains("AppxManifest"), "{output:#?}");
}

#[tokio::test]
async fn lookalikes_are_not_supported() {
    let env = Env::new().await;
    let member = format!("{:<16}{:<32}{:<10}`\nx", "lib.o/", "", 1);
    let library = [b"!<arch>\n", member.as_bytes()].concat();
    let mut document = tool_msi("1.0");

    // What tells an msi from a document is in the first entry of the directory.
    let sector = u32::from_le_bytes(document[48..52].try_into().unwrap());
    document[(sector as usize + 1) * 512 + 80] ^= 1;

    for (data, expected) in [
        (library, "an ar archive that is not a .deb"),
        (document, "a compound file that is not a .msi"),
    ] {
        env.rejects_package("a.deb", data, expected).await;
    }
}

const LINUX: [&str; 2] = ["--platform", "x86_64-linux"];

#[tokio::test]
async fn picked_from_a_release() {
    let env = Env::new().await;
    let assets = vec![
        Asset::new("tool-1.0.0-x64.msi", tool_msi("1.0.0")),
        Asset::new("tool_1.0.0-2_amd64.deb", tool_deb("1.0.0")),
        Asset::new("tool_1.0.0-2_arm64.deb", b"for something else".to_vec()),
    ];
    env.server.release("owner/tool", "v1.0.0", assets);

    let output = env
        .ok(&[&["install", "owner/tool"], &LINUX[..]].concat())
        .await;
    assert!(
        output.stderr.contains("Installed tool 1.0.0 (tool)"),
        "{output:#?}"
    );
    assert_eq!(env.cached(), ["tool_1.0.0-2_amd64.deb"]);
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0.0/usr/bin/tool")]));
}

#[tokio::test]
async fn archives_go_before_packages() {
    let env = Env::new().await;
    let archive = format!("tool-1.0.0-{}.tar.gz", target());
    let assets = vec![
        Asset::new("tool_1.0.0-2_amd64.deb", tool_deb("1.0.0")),
        Asset::new(&archive, tar_gz(&[Item::Program("tool", program("1"))])),
    ];
    env.server.release("owner/tool", "v1.0.0", assets);

    env.ok(&["install", "owner/tool"]).await;
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0.0/tool")]));
    env.ok(&["remove", "tool"]).await;

    let args = [&["install", "owner/tool", "--asset", ".deb"], &LINUX[..]].concat();
    env.ok(&args).await;
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0.0/usr/bin/tool")]));
}

#[tokio::test]
async fn windows_packages_in_a_release_are_asked_about() {
    let env = Env::new().await;
    let release = |version: &str| {
        let name = format!("tool-{version}-x64.msi");
        let assets = vec![Asset::new(&name, tool_msi(version))];
        env.server
            .release("owner/tool", &format!("v{version}"), assets);
    };
    release("1.0.0");

    let args = ["install", "owner/tool"];
    env.fails_hinting(&args, "", &["use --platform windows"])
        .await;

    let output = env.answer(&args, &[(ASKS_WINDOWS, "n")]).await;
    assert!(!output.ok, "{output:#?}");
    assert!(output.stderr.contains("declined"), "{output:#?}");
    assert_eq!(env.server.downloads(), 0);

    let output = env.answer(&args, &[(ASKS_WINDOWS, "y")]).await;
    assert!(output.ok, "{output:#?}");
    assert!(env.text("bin/tool").contains("tool/1.0.0/bin/tool.exe"));

    release("1.1.0");
    env.ok(&["update"]).await;
    assert!(env.text("bin/tool").contains("tool/1.1.0/bin/tool.exe"));

    env.ok(&["remove", "tool"]).await;
    env.ok(&[&args[..], &["--platform", "windows"]].concat())
        .await;
}

#[tokio::test]
async fn updates_stay_with_packages() {
    let env = Env::new().await;
    let release = |version: &str, revision: u32| {
        let archive = tar_gz(&[Item::Program("tool", linux_program(version))]);
        let assets = vec![
            Asset::new(&format!("tool-{version}-x86_64-linux.tar.gz"), archive),
            Asset::new(
                &format!("tool-{version}-{revision}.x86_64.rpm"),
                tool_rpm(version),
            ),
            Asset::new(
                &format!("tool_{version}-{revision}_amd64.deb"),
                tool_deb(version),
            ),
        ];
        env.server
            .release("owner/tool", &format!("v{version}"), assets);
    };

    release("1.0.0", 1);
    let args = [&["install", "owner/tool", "--asset", ".deb"], &LINUX[..]].concat();
    env.ok(&args).await;

    release("1.1.0", 3);
    let output = env.ok(&["update"]).await;
    assert!(
        output.stderr.contains("Downloaded tool_1.1.0-3_amd64.deb"),
        "{output:#?}"
    );
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.1.0/usr/bin/tool")]));
    env.ok(&["verify"]).await;
}

#[tokio::test]
async fn archives_are_not_updated_to_packages() {
    let env = Env::new().await;

    let archive = |version: &str| {
        let name = format!("tool-{version}-x86_64-linux.tar.gz");
        let program = Item::Program("tool", linux_program(version));
        Asset::new(&name, tar_gz(&[program]))
    };
    let package = || Asset::new("tool_1.1.0-1_amd64.deb", tool_deb("1.1.0"));

    env.server
        .release("owner/tool", "v1.0.0", vec![archive("1.0.0")]);
    env.ok(&[&["install", "owner/tool"], &LINUX[..]].concat())
        .await;
    let installed = pairs(&[("tool", "tool/1.0.0/tool")]);
    assert_eq!(env.bin(), installed);

    // The archive has not been uploaded yet.
    env.server.release("owner/tool", "v1.1.0", vec![package()]);
    let downloads = env.server.downloads();
    assert_eq!(env.ok(&["outdated"]).await.stdout, "");
    env.ok(&["update"]).await;
    assert_eq!(env.bin(), installed);
    assert_eq!(env.server.downloads(), downloads);

    env.server
        .release("owner/tool", "v1.1.0", vec![package(), archive("1.1.0")]);
    env.ok(&["update"]).await;
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.1.0/tool")]));
}

/// They name the file, since an archive in the same release goes first. On other
/// platforms neither would be picked, so there it is the URL that they have.
#[tokio::test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
async fn hints_pick_the_same_package() {
    let env = Env::new().await;
    let archive = tar_gz(&[Item::Program("tool", linux_program("1"))]);
    let assets = vec![
        Asset::new("tool-1.0-x86_64-linux.tar.gz", archive),
        Asset::new("tool_1.0-2_amd64.deb", tool_deb("1.0")),
        Asset::new("tool_1.0-2_armel.deb", tool_deb("1.0")),
    ];
    env.server.release("owner/tool", "v1.0", assets);
    let url = env.server.url("files/owner/tool/v1.0/tool_1.0-2_armel.deb");

    let args = [&["install", "owner/tool", "--asset", ".deb"], &LINUX[..]].concat();
    env.ok(&args).await;

    let output = env.ok(&["info", "tool"]).await;
    let expected =
        "stuva install owner/tool@v1.0 --as tool@1.0 --asset tool_1.0-2_amd64.deb --current";
    assert!(output.stdout.contains(expected), "{output:#?}");

    let command = expected.strip_prefix("stuva ").unwrap();
    let mut args = command.split(' ').collect::<Vec<_>>();
    args.push("copy");
    env.ok(&args).await;
    let output = env.ok(&["info", "tool"]).await;
    assert!(output.stdout.contains("current (copy)"), "{output:#?}");
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0/usr/bin/tool")]));
    env.ok(&["remove", "tool"]).await;

    // The name of this one is for something else than what is in it.
    env.ok(&[&["install", url.as_str()], &LINUX[..]].concat())
        .await;
    let output = env.ok(&["info", "tool"]).await;
    let expected = format!("stuva install {url} --as tool@1.0 --current");
    assert!(output.stdout.contains(&expected), "{output:#?}");
}

#[tokio::test]
async fn hints_install_the_same_package() {
    let env = Env::new().await;
    env.install_package("setup_9.deb", tool_deb("1.0")).await;
    let output = env.ok(&["info", "tool"]).await;
    let expected = "stuva install <PATH> --as tool@1.0 --current";
    assert!(output.stdout.contains(expected), "{output:#?}");
}
