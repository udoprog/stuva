//! Operating systems, architectures and the many ways archives spell them.

use core::fmt;

use std::path::Path;

use terrarium::Filesystem;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Linux,
    Macos,
    /// Programs for it are run through Wine.
    Windows,
    /// Something stuva does not run on.
    Other(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arch {
    X86_64,
    X86,
    Aarch64,
    /// A binary for all the architectures of its operating system.
    Universal,
    /// Something stuva does not run on.
    Other(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Libc {
    Gnu,
    Musl,
}

/// The platform something is built for, as far as it is known.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Platform {
    pub os: Option<Os>,
    pub arch: Option<Arch>,
    pub libc: Option<Libc>,
}

/// The platform to install things for, which is the one that stuva runs on
/// unless something else is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Host {
    pub os: Os,
    pub arch: Arch,
    pub libc: Libc,
}

impl Host {
    /// The platform this binary is running on.
    pub fn current(fs: &Filesystem) -> Self {
        let os = if cfg!(target_os = "macos") {
            Os::Macos
        } else if cfg!(target_os = "linux") {
            Os::Linux
        } else {
            Os::Other(std::env::consts::OS)
        };

        let arch = if cfg!(target_arch = "x86_64") {
            Arch::X86_64
        } else if cfg!(target_arch = "aarch64") {
            Arch::Aarch64
        } else if cfg!(target_arch = "x86") {
            Arch::X86
        } else {
            Arch::Other(std::env::consts::ARCH)
        };

        // What the system uses, rather than what stuva itself is built for:
        // a static stuva runs on systems of either kind.
        let musl = cfg!(target_os = "linux")
            && crate::fs::read_dir(fs, Path::new("/lib")).is_ok_and(|dir| {
                dir.iter()
                    .filter_map(|entry| entry.path.file_name())
                    .any(|name| name.as_encoded_bytes().starts_with(b"ld-musl-"))
            });

        let libc = if musl { Libc::Musl } else { Libc::Gnu };
        Self { os, arch, libc }
    }

    /// The platform to install things for if `platform` is asked for, with what
    /// it leaves out being the same as here where that makes sense.
    pub fn with(&self, platform: Platform) -> Self {
        let os = platform.os.unwrap_or(self.os);

        let arch = platform.arch.unwrap_or(match (self.os, os) {
            // Wine only runs programs for x86 on macOS, whatever it runs on.
            (Os::Macos, Os::Windows) => Arch::X86_64,
            _ => self.arch,
        });

        let libc = platform
            .libc
            .unwrap_or(if os == self.os { self.libc } else { Libc::Gnu });

        Self { os, arch, libc }
    }

    /// Test if binaries for the given architecture run here.
    pub fn runs(&self, arch: Arch) -> bool {
        self.arch == arch
            || arch == Arch::Universal
            || matches!(
                (self.os, self.arch, arch),
                (Os::Linux | Os::Windows, Arch::X86_64, Arch::X86)
                    | (Os::Windows, Arch::Aarch64, Arch::X86_64 | Arch::X86)
            )
    }
}

/// What a word in the name of an archive says about its platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Word {
    Os(Os),
    Arch(Arch),
    Libc(Libc),
    Both(Os, Arch),
    /// Part of how platforms are written, without telling them apart.
    Filler,
}

impl Word {
    /// Parse a single word, ignoring ASCII case.
    pub fn parse(word: &str) -> Option<Self> {
        let word = word.to_ascii_lowercase();

        Some(match word.as_str() {
            "linux" => Self::Os(Os::Linux),
            "linux64" => Self::Both(Os::Linux, Arch::X86_64),
            "linux32" => Self::Both(Os::Linux, Arch::X86),
            "darwin" | "macos" | "osx" | "mac" | "apple" => Self::Os(Os::Macos),
            "macos64" | "osx64" | "darwin64" => Self::Both(Os::Macos, Arch::X86_64),
            "windows" | "win" | "msvc" | "gnullvm" | "mingw" | "mingw64" => Self::Os(Os::Windows),
            "win64" | "windows64" => Self::Both(Os::Windows, Arch::X86_64),
            "win32" | "windows32" => Self::Both(Os::Windows, Arch::X86),
            "freebsd" => Self::Os(Os::Other("freebsd")),
            "netbsd" => Self::Os(Os::Other("netbsd")),
            "openbsd" => Self::Os(Os::Other("openbsd")),
            "dragonfly" => Self::Os(Os::Other("dragonfly")),
            "android" | "androideabi" => Self::Os(Os::Other("android")),
            "illumos" => Self::Os(Os::Other("illumos")),
            "solaris" | "sunos" => Self::Os(Os::Other("solaris")),
            "x86_64" | "x86-64" | "amd64" | "x64" | "64bit" => Self::Arch(Arch::X86_64),
            "x86" | "i386" | "i486" | "i586" | "i686" | "386" | "ia32" | "32bit" => {
                Self::Arch(Arch::X86)
            }
            "aarch64" | "arm64" => Self::Arch(Arch::Aarch64),
            "universal" | "universal2" => Self::Arch(Arch::Universal),
            "arm" | "armhf" | "armv5" | "armv5te" | "armv6" | "armv6l" | "armv6hf" | "armv7"
            | "armv7a" | "armv7l" | "armv7hf" | "armv7hl" | "armv6hl" | "armel" | "gnueabi"
            | "gnueabihf" | "musleabi" | "musleabihf" => Self::Arch(Arch::Other("arm")),
            "riscv64" | "riscv64gc" => Self::Arch(Arch::Other("riscv64")),
            "ppc64" | "powerpc64" => Self::Arch(Arch::Other("powerpc64")),
            "ppc64le" | "powerpc64le" | "ppc64el" => Self::Arch(Arch::Other("powerpc64le")),
            "s390x" => Self::Arch(Arch::Other("s390x")),
            "loong64" | "loongarch64" => Self::Arch(Arch::Other("loongarch64")),
            "mips" | "mipsel" | "mips64" | "mips64el" | "mipsle" | "mips64le" => {
                Self::Arch(Arch::Other("mips"))
            }
            "gnu" | "glibc" => Self::Libc(Libc::Gnu),
            "musl" => Self::Libc(Libc::Musl),
            "unknown" | "pc" => Self::Filler,
            _ => return None,
        })
    }
}

impl Platform {
    /// Windows on any architecture.
    pub const WINDOWS: Self = Self {
        os: Some(Os::Windows),
        arch: None,
        libc: None,
    };

    /// What several words say. An architecture on its own goes before what comes
    /// with an operating system: `win32-arm64` is not for x86.
    pub fn from_words(words: impl IntoIterator<Item = Word>) -> Self {
        let mut platform = Self::default();
        let mut implied = None;

        for word in words {
            match word {
                Word::Both(os, arch) => {
                    platform.add(Word::Os(os));
                    implied = implied.or(Some(arch));
                }
                word => platform.add(word),
            }
        }

        platform.arch = platform.arch.or(implied);
        platform
    }

    /// Add what a word says. The last word wins, except that more specific
    /// architectures and operating systems are kept: `linux-android` is
    /// Android and `arm-unknown-linux-gnueabihf` is arm.
    fn add(&mut self, word: Word) {
        let (os, arch, libc) = match word {
            Word::Os(os) => (Some(os), None, None),
            Word::Arch(arch) => (None, Some(arch), None),
            Word::Libc(libc) => (None, None, Some(libc)),
            Word::Both(os, arch) => (Some(os), Some(arch), None),
            Word::Filler => (None, None, None),
        };

        if !matches!(self.os, Some(Os::Windows | Os::Other(..))) {
            self.os = os.or(self.os);
        }

        self.arch = self.arch.or(arch);
        self.libc = libc.or(self.libc);
    }

    /// Whether nothing is known about the platform.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl fmt::Display for Os {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Linux => "linux",
            Self::Macos => "macos",
            Self::Windows => "windows",
            Self::Other(name) => name,
        })
    }
}

impl fmt::Display for Arch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::X86_64 => "x86_64",
            Self::X86 => "x86",
            Self::Aarch64 => "aarch64",
            Self::Universal => "universal",
            Self::Other(name) => name,
        })
    }
}

impl fmt::Display for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.arch, self.os)
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.arch, self.os) {
            (Some(arch), Some(os)) => write!(f, "{arch}-{os}")?,
            (Some(arch), None) => write!(f, "{arch}")?,
            (None, Some(os)) => write!(f, "{os}")?,
            (None, None) => write!(f, "unknown")?,
        }

        match self.libc {
            Some(Libc::Gnu) => write!(f, "-gnu"),
            Some(Libc::Musl) => write!(f, "-musl"),
            None => Ok(()),
        }
    }
}
