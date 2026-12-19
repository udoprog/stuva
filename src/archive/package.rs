//! Packages made for a package manager. Only the files in them are read, and
//! nothing which they tell the system to run.

use std::io::{self, BufReader, Read, Seek};
use std::path::Path;

use kolli::rpm::FileFlags;
use kolli::{deb, msi, msix, rpm};
use roxmltree::Document;
use terrarium::{File, Filesystem};

use super::error::{Error, Kind};
use super::{Archive, Entry, EntryKind, MAX_PACKAGE_MEMORY, Selection};
use crate::identify::{is_any_arch, package_arch};
use crate::platform::{Arch, Host, Platform};

type Result<T> = core::result::Result<T, Error>;
type Input = BufReader<File>;

/// Set for a file of an msi which is next to it rather than in a cabinet.
const MSI_NONCOMPRESSED: u16 = 0x2000;

/// How much is read of the manifest of an msix.
const MAX_MANIFEST: u64 = 1024 * 1024;

/// What a package says about itself. None of it is to be trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metadata {
    pub format: Archive,
    pub name: String,
    pub version: Option<String>,
    /// What it is for, in the words of the format.
    pub architecture: String,
}

struct PackageEntry<'a> {
    name: String,
    kind: EntryKind,
    size: u64,
    mode: Option<u32>,
    contents: &'a mut dyn Read,
}

impl Entry for PackageEntry<'_> {
    fn name(&self) -> (&str, bool) {
        // Those which are not valid unicode are an error.
        (&self.name, true)
    }

    fn kind(&self) -> &EntryKind {
        &self.kind
    }

    fn size(&self) -> u64 {
        self.size
    }

    fn mode(&self) -> Option<u32> {
        self.mode
    }

    fn reader(&mut self) -> &mut dyn Read {
        self.contents
    }
}

fn open(fs: &dyn Filesystem, path: &Path) -> Result<Input> {
    Ok(BufReader::new(fs.open(path).map_err(Kind::Open)?))
}

fn open_deb(fs: &dyn Filesystem, path: &Path) -> Result<deb::Reader<Input>> {
    deb::Reader::with_memory_limit(open(fs, path)?, MAX_PACKAGE_MEMORY)
        .map_err(failed(Archive::Deb))
}

fn open_rpm(fs: &dyn Filesystem, path: &Path) -> Result<rpm::Reader<Input>> {
    rpm::Reader::with_memory_limit(open(fs, path)?, MAX_PACKAGE_MEMORY)
        .map_err(failed(Archive::Rpm))
}

fn open_msix(fs: &dyn Filesystem, path: &Path) -> Result<msix::Reader<Input>> {
    msix::Reader::new(open(fs, path)?).map_err(failed(Archive::Msix))
}

fn open_bundle(fs: &dyn Filesystem, path: &Path) -> Result<msix::BundleReader<Input>> {
    msix::BundleReader::new(open(fs, path)?).map_err(failed(Archive::MsixBundle))
}

/// Open a package in a bundle, which has to be for what it was picked by.
fn open_bundled(
    fs: &dyn Filesystem,
    path: &Path,
    index: usize,
) -> Result<msix::Reader<msix::Window<Input>>> {
    let bundle = open_bundle(fs, path)?;
    let listed = bundle.packages().get(index).cloned();

    let package = bundle
        .into_package(index)
        .map_err(failed(Archive::MsixBundle))?;

    if let Some(listed) = listed
        && !listed
            .architecture()
            .eq_ignore_ascii_case(package.architecture())
    {
        return Err(Kind::BundleDiffers {
            name: listed.file_name().to_owned(),
            listed: listed.architecture().to_owned(),
            architecture: package.architecture().to_owned(),
        }
        .into());
    }

    Ok(package)
}

/// Pick the package in a bundle to install for `host`.
///
/// Every one of them is for Windows. If that is not what `host` is, this is the
/// one which is used if the user agrees to that.
pub(super) fn pick(fs: &dyn Filesystem, path: &Path, host: &Host) -> Result<usize> {
    let bundle = open_bundle(fs, path)?;
    let host = host.with(Platform::WINDOWS);

    // The others are for a language or a scale, or only install the real one.
    let applications = bundle
        .packages()
        .iter()
        .enumerate()
        .filter(|(_, package)| {
            package.kind() == msix::PackageKind::Application && !package.is_stub()
        })
        .map(|(index, package)| (index, package.architecture()))
        .collect::<Vec<_>>();

    let mut fits = applications
        .iter()
        .filter_map(|&(index, text)| Some((distance(text, &host)?, index, text)))
        .collect::<Vec<_>>();

    fits.sort();

    match fits.as_slice() {
        [] if applications.is_empty() => Err(Kind::BundleEmpty.into()),
        [] => {
            let mut architectures = applications
                .iter()
                .map(|(_, text)| (*text).to_owned())
                .collect::<Vec<_>>();

            architectures.sort();
            architectures.dedup();
            Err(Kind::BundleUnfit(host, architectures).into())
        }
        [(a, ..), (b, _, text), ..] if a == b => {
            Err(Kind::BundleSeveral((*text).to_owned()).into())
        }
        [(_, index, _), ..] => Ok(*index),
    }
}

/// How far from ideal a package for an architecture is, or `None` if it does
/// not run on `host`.
fn distance(text: &str, host: &Host) -> Option<u8> {
    let Some(arch) = package_arch(text) else {
        return is_any_arch(text).then_some(1);
    };

    host.runs(arch).then_some(match arch {
        _ if arch == host.arch => 0,
        Arch::X86_64 => 2,
        _ => 3,
    })
}

fn failed(format: Archive) -> impl Fn(kolli::Error) -> Error {
    move |e| Kind::PackageRead(format, e).into()
}

pub(super) fn metadata(
    selection: Selection,
    fs: &dyn Filesystem,
    path: &Path,
) -> Result<Option<Metadata>> {
    let format = selection.archive;
    let failed = failed(format);

    let found = |name: &str, version: Option<&str>, architecture: &str| {
        Some(Metadata {
            format,
            name: name.to_owned(),
            version: version.map(str::to_owned),
            architecture: architecture.to_owned(),
        })
    };

    Ok(match format {
        Archive::Deb => {
            let r = open_deb(fs, path)?;
            found(r.name(), r.version().map(upstream), r.architecture())
        }
        Archive::Rpm => {
            let r = open_rpm(fs, path)?;
            found(r.name(), Some(r.version()), r.architecture())
        }
        Archive::Msi => {
            let r = msi::Reader::new(open(fs, path)?).map_err(failed)?;
            found(r.name(), Some(r.version()), r.architecture())
        }
        Archive::Msix => {
            let r = open_msix(fs, path)?;
            found(r.name(), Some(r.version()), r.architecture())
        }
        Archive::MsixBundle => match selection.package {
            Some(index) => {
                let r = open_bundled(fs, path, index)?;
                found(r.name(), Some(r.version()), r.architecture())
            }
            None => {
                let r = open_bundle(fs, path)?;
                found(r.name(), Some(r.version()), "neutral")
            }
        },
        Archive::Rar
        | Archive::Tar
        | Archive::TarGz
        | Archive::Zip
        | Archive::TarXz
        | Archive::TarZst => None,
    })
}

/// The version of the project that a deb is of, which is without the epoch and
/// the revision of the package.
fn upstream(version: &str) -> &str {
    let version = version.split_once(':').map_or(version, |(_, rest)| rest);
    version.rsplit_once('-').map_or(version, |(rest, _)| rest)
}

pub(super) fn read_deb(
    fs: &dyn Filesystem,
    path: &Path,
    reader: &mut dyn FnMut(&mut dyn Entry) -> Result<()>,
) -> Result<()> {
    let failed = failed(Archive::Deb);
    let mut package = open_deb(fs, path)?;
    let mut files = package.files().map_err(&failed)?;

    while let Some(mut file) = files.next_file().map_err(&failed)? {
        let kind = match file.kind() {
            deb::FileKind::File => EntryKind::File,
            deb::FileKind::Directory => EntryKind::Dir,
            deb::FileKind::Symlink { target } => EntryKind::Symlink(target.to_owned()),
            deb::FileKind::HardLink { target } => EntryKind::Hardlink(target.to_owned()),
            _ => EntryKind::Unsupported,
        };

        reader(&mut PackageEntry {
            name: file.path().to_owned(),
            kind,
            size: file.size(),
            mode: Some(file.mode()),
            contents: &mut file,
        })?;
    }

    Ok(())
}

pub(super) fn read_rpm(
    fs: &dyn Filesystem,
    path: &Path,
    reader: &mut dyn FnMut(&mut dyn Entry) -> Result<()>,
) -> Result<()> {
    let failed = failed(Archive::Rpm);
    let mut package = open_rpm(fs, path)?;
    let mut files = package.files().map_err(&failed)?;

    // These come before the file which they are another name for, while an
    // entry has to be for an earlier one.
    let mut links = Vec::new();

    while let Some(mut file) = files.next_file().map_err(&failed)? {
        // Only mentioned, since it is made by what is in the package.
        if file.flags().contains(FileFlags::GHOST) {
            continue;
        }

        let name = file.path().to_owned();
        let mode = Some(file.mode());

        let kind = match file.kind() {
            rpm::FileKind::File => EntryKind::File,
            rpm::FileKind::Directory => EntryKind::Dir,
            rpm::FileKind::Symlink { target } => EntryKind::Symlink(target.to_owned()),
            rpm::FileKind::HardLink { target } => {
                links.push((name, EntryKind::Hardlink(target.to_owned()), mode));
                continue;
            }
            _ => EntryKind::Unsupported,
        };

        reader(&mut PackageEntry {
            name,
            kind,
            size: file.size(),
            mode,
            contents: &mut file,
        })?;
    }

    for (name, kind, mode) in links {
        reader(&mut PackageEntry {
            name,
            kind,
            size: 0,
            mode,
            contents: &mut io::empty(),
        })?;
    }

    Ok(())
}

pub(super) fn read_msi(
    fs: &dyn Filesystem,
    path: &Path,
    reader: &mut dyn FnMut(&mut dyn Entry) -> Result<()>,
) -> Result<()> {
    let failed = failed(Archive::Msi);
    let mut package = msi::Reader::new(open(fs, path)?).map_err(&failed)?;
    let mut files = package.files().map_err(&failed)?;

    while let Some(mut file) = files.next_file().map_err(&failed)? {
        let inside = file.attributes() & MSI_NONCOMPRESSED == 0
            && file.cabinet().is_some_and(|name| name.starts_with('#'));

        if !inside {
            return Err(Kind::MsiOutside(file.path().to_owned()).into());
        }

        reader(&mut PackageEntry {
            name: file.path().replace('\\', "/"),
            kind: EntryKind::File,
            size: file.size(),
            mode: None,
            contents: &mut file,
        })?;
    }

    Ok(())
}

/// Read an msix, or the one in a bundle that `bundled` is the index of.
pub(super) fn read_msix(
    fs: &dyn Filesystem,
    path: &Path,
    bundled: Option<usize>,
    reader: &mut dyn FnMut(&mut dyn Entry) -> Result<()>,
) -> Result<()> {
    match bundled {
        Some(index) => read_payload(open_bundled(fs, path, index)?, reader),
        None => read_payload(open_msix(fs, path)?, reader),
    }
}

fn read_payload<R>(
    mut package: msix::Reader<R>,
    reader: &mut dyn FnMut(&mut dyn Entry) -> Result<()>,
) -> Result<()>
where
    R: Read + Seek,
{
    let failed = failed(Archive::Msix);
    let mut files = package.files().map_err(&failed)?;

    while let Some(mut file) = files.next_file().map_err(&failed)? {
        // The others describe the package, such as its signature.
        if file.kind() != msix::FileKind::Payload {
            continue;
        }

        reader(&mut PackageEntry {
            name: file.path().replace('\\', "/"),
            kind: EntryKind::File,
            size: file.size(),
            mode: None,
            contents: &mut file,
        })?;
    }

    Ok(())
}

/// The programs which the manifest of an msix has as its applications.
pub(super) fn applications(
    fs: &dyn Filesystem,
    path: &Path,
    bundled: Option<usize>,
) -> Result<Vec<String>> {
    match bundled {
        Some(index) => read_applications(open_bundled(fs, path, index)?),
        None => read_applications(open_msix(fs, path)?),
    }
}

fn read_applications<R>(mut package: msix::Reader<R>) -> Result<Vec<String>>
where
    R: Read + Seek,
{
    let failed = failed(Archive::Msix);
    let mut files = package.files().map_err(&failed)?;

    while let Some(file) = files.next_file().map_err(&failed)? {
        if file.kind() != msix::FileKind::Manifest {
            continue;
        }

        let mut text = String::new();

        // What is in it can be worked out from the files instead.
        return Ok(match file.take(MAX_MANIFEST).read_to_string(&mut text) {
            Ok(..) => listed(text.trim_start_matches('\u{feff}')),
            Err(..) => Vec::new(),
        });
    }

    Ok(Vec::new())
}

/// The programs in a manifest which are shown to the user or that can be run by
/// name, or all of them if there are none.
fn listed(manifest: &str) -> Vec<String> {
    let Ok(document) = Document::parse(manifest) else {
        return Vec::new();
    };

    let mut listed = Vec::new();
    let mut hidden = Vec::new();

    // The namespaces depend on the version of Windows that it is for.
    let applications = document
        .root_element()
        .children()
        .filter(|node| node.tag_name().name() == "Applications")
        .flat_map(|node| node.children())
        .filter(|node| node.tag_name().name() == "Application");

    for node in applications {
        let program = node.attribute("Executable");

        let is_hidden = node.children().any(|node| {
            node.tag_name().name() == "VisualElements"
                && node.attribute("AppListEntry") == Some("none")
        });

        if is_hidden {
            hidden.extend(program);
        } else {
            listed.extend(program);
        }

        // What an alias runs can be something else than the application.
        let aliases = node
            .children()
            .filter(|node| node.tag_name().name() == "Extensions")
            .flat_map(|node| node.children())
            .filter(|node| node.attribute("Category") == Some("windows.appExecutionAlias"))
            .filter_map(|node| node.attribute("Executable").or(program));

        listed.extend(aliases);
    }

    let listed = if listed.is_empty() { hidden } else { listed };
    listed.into_iter().map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use super::{listed, upstream};

    #[test]
    fn applications_in_a_manifest() {
        let manifest = |applications: &str| {
            format!(
                r#"<?xml version="1.0"?><Package xmlns="a" xmlns:uap="b"><Applications>{applications}</Applications></Package>"#
            )
        };

        let shown = r#"<Application Id="A" Executable="app\A.exe"><uap:VisualElements DisplayName="A"/></Application>"#;
        let hidden = r#"<Application Id="B" Executable="app\b.exe"><uap:VisualElements AppListEntry="none"/></Application>"#;
        let hosted = r#"<Application Id="C" StartPage="https://example.com"/>"#;

        let alias = r#"<Application Id="D" Executable="d.exe"><uap:VisualElements AppListEntry="none"/><Extensions><uap:Extension Category="windows.appExecutionAlias"><uap:AppExecutionAlias><uap:ExecutionAlias Alias="d.exe"/></uap:AppExecutionAlias></uap:Extension></Extensions></Application>"#;
        let other = alias.replace("<uap:Extension ", r#"<uap:Extension Executable="e.exe" "#);

        for (text, expected) in [
            (
                manifest(&[shown, hidden, alias].concat()),
                &["app\\A.exe", "d.exe"][..],
            ),
            (manifest(&[hidden, &other].concat()), &["e.exe"]),
            (manifest(&[shown, hidden, hosted].concat()), &["app\\A.exe"]),
            (manifest(hidden), &["app\\b.exe"]),
            (manifest(hosted), &[]),
            (String::from("<Package/>"), &[]),
            (String::from("not a manifest"), &[]),
        ] {
            assert_eq!(listed(&text), expected, "{text}");
        }
    }

    #[test]
    fn upstream_versions() {
        for (version, expected) in [
            ("1.2.3", "1.2.3"),
            ("1.2.3-1", "1.2.3"),
            ("1:1.2.3-1ubuntu2", "1.2.3"),
            ("2:1.0-rc1-3", "1.0-rc1"),
            ("1.2+dfsg~rc1-1", "1.2+dfsg~rc1"),
        ] {
            assert_eq!(upstream(version), expected);
        }
    }
}
