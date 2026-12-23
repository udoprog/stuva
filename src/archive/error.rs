use core::fmt;

use std::io;
use std::path::Path;

use super::Archive;
use crate::platform::Host;

/// An error raised when reading an archive.
#[derive(Debug)]
pub struct Error {
    kind: Kind,
    path: Option<Box<Path>>,
}

impl Error {
    /// Attach the archive path, unless the error already names one.
    #[inline]
    pub(super) fn with_path(mut self, path: &Path) -> Self {
        if self.path.is_none() {
            self.path = Some(path.into());
        }

        self
    }
}

impl core::error::Error for Error {
    #[inline]
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match &self.kind {
            Kind::Open(e) | Kind::TarRead(_, e) | Kind::ZipLink(e) => Some(e),
            Kind::ZipOpen(e) | Kind::ZipByIndex(e, _) => Some(e),
            Kind::PackageRead(_, e) => Some(e),
            Kind::Unsupported(..)
            | Kind::MsiOutside(..)
            | Kind::ZipCutOff
            | Kind::TarCutOff
            | Kind::BundleEmpty
            | Kind::BundleUnfit(..)
            | Kind::BundleSeveral(..)
            | Kind::BundleDiffers { .. }
            | Kind::Stopped => None,
        }
    }
}

impl fmt::Display for Error {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(path) = &self.path {
            write!(f, "{}: ", path.display())?;
        }

        self.kind.fmt(f)
    }
}

impl From<Kind> for Error {
    #[inline]
    fn from(kind: Kind) -> Self {
        Self { kind, path: None }
    }
}

#[derive(Debug)]
pub(super) enum Kind {
    Open(io::Error),
    Unsupported(&'static str),
    TarRead(Archive, io::Error),
    ZipOpen(zip::result::ZipError),
    ZipByIndex(zip::result::ZipError, usize),
    ZipLink(io::Error),
    ZipCutOff,
    TarCutOff,
    PackageRead(Archive, kolli::Error),
    MsiOutside(String),
    BundleEmpty,
    /// Along with the architectures that there are.
    BundleUnfit(Host, Vec<String>),
    /// Along with the architecture that they are for.
    BundleSeveral(String),
    BundleDiffers {
        name: String,
        listed: String,
        architecture: String,
    },
    Stopped,
}

impl fmt::Display for Kind {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kind::Open(..) => write!(f, "failed to open archive"),
            Kind::Unsupported(found) => {
                write!(
                    f,
                    "expected a .tar, .tar.gz, .zip, .tar.xz, .tar.zst or .rar archive, or a .deb, .rpm, .msi, .msix or .msixbundle package, but this is {found}"
                )
            }
            Kind::TarRead(format, _) => write!(f, "failed to read {format} archive"),
            Kind::ZipOpen(..) => write!(f, "failed to read zip archive"),
            Kind::ZipByIndex(_, index) => {
                write!(f, "failed to access file at index {index} in zip archive")
            }
            Kind::ZipLink(..) => write!(f, "failed to read symbolic link in zip archive"),
            Kind::ZipCutOff => write!(f, "the end of the zip archive is missing"),
            Kind::TarCutOff => write!(f, "the end of the tar archive is missing"),
            Kind::PackageRead(format, _) => write!(f, "failed to read {format} package"),
            Kind::MsiOutside(name) => {
                write!(
                    f,
                    "{name} is not in the package but in a file that comes with it, which stuva can't read"
                )
            }
            Kind::BundleEmpty => write!(f, "there is no application in the bundle"),
            Kind::BundleUnfit(host, architectures) => {
                write!(
                    f,
                    "nothing in the bundle is for {host}, since what it has is for {}",
                    architectures.join(", ")
                )
            }
            Kind::BundleSeveral(architecture) => {
                write!(
                    f,
                    "there are several packages for {architecture} in the bundle, which stuva can't choose between"
                )
            }
            Kind::BundleDiffers {
                name,
                listed,
                architecture,
            } => {
                write!(
                    f,
                    "{name} in the bundle is for {architecture}, while the bundle says that it is for {listed}"
                )
            }
            Kind::Stopped => write!(f, "reading the archive was stopped"),
        }
    }
}
