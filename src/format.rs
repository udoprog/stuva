//! Telling what a file is from its leading bytes, since neither names nor
//! permissions in archives can be relied on for it.

use crate::platform::{Arch, Host, Os};

/// How much of the start of a file is needed to tell what it is.
pub const HEAD: usize = 4096;

/// The same for desktop entries, where what they run can come after any number
/// of translations.
const DESKTOP_HEAD: usize = 256 * 1024;

/// How much of the start of the file with the given name is needed.
pub fn head_size(name: &str) -> u64 {
    let size = if name.ends_with(".desktop") {
        DESKTOP_HEAD
    } else {
        HEAD
    };

    size as u64
}

/// What a file is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Format {
    /// A native binary which can be run.
    Program(Os, Arch),
    /// A shared library, an object file or anything else that is native code
    /// but not a program.
    Library,
    /// A script starting with `#!`.
    Script,
    /// A manual page.
    Man,
    /// A compressed file, which might be a manual page.
    Gzip,
    Other,
}

impl Format {
    /// Determine the format of a file from its name and the first [`HEAD`]
    /// bytes of it.
    pub fn detect(name: &str, head: &[u8]) -> Self {
        match head {
            [0x7f, b'E', b'L', b'F', ..] => elf(name, head).unwrap_or(Self::Other),
            [0xcf | 0xce, 0xfa, 0xed, 0xfe, ..] => macho(head).unwrap_or(Self::Other),
            [0xca, 0xfe, 0xba, 0xbe, ..] => macho_universal(name, head).unwrap_or(Self::Other),
            [b'M', b'Z', ..] => match name.rsplit_once('.') {
                Some((_, ext)) if ext.eq_ignore_ascii_case("exe") => {
                    Self::Program(Os::Windows, pe_arch(head).unwrap_or(Arch::Other("unknown")))
                }
                _ => Self::Library,
            },
            [b'#', b'!', ..] => Self::Script,
            [0x1f, 0x8b, ..] => Self::Gzip,
            _ if is_man(head) => Self::Man,
            _ => Self::Other,
        }
    }

    /// Whether this is a native program that runs on `host`.
    pub fn runs_on(&self, host: &Host) -> bool {
        matches!(self, Self::Program(os, arch) if *os == host.os && host.runs(*arch))
    }
}

/// Test if a program for Windows has a window, rather than being something to
/// run in a terminal.
pub fn is_graphical(head: &[u8]) -> bool {
    const IMAGE_SUBSYSTEM_WINDOWS_GUI: u16 = 2;

    let r = Reader { head, big: false };

    head.starts_with(b"MZ")
        && pe_header(&r)
            .and_then(|at| r.u16(at.checked_add(24 + 68)?))
            .is_some_and(|subsystem| subsystem == IMAGE_SUBSYSTEM_WINDOWS_GUI)
}

/// Test if a name is that of a shared library, like `libfoo.so.1.2`.
fn is_library_name(name: &str) -> bool {
    name.split('.')
        .skip(1)
        .any(|part| matches!(part, "so" | "dylib" | "node" | "a" | "o" | "pyd" | "bundle"))
}

fn elf(name: &str, head: &[u8]) -> Option<Format> {
    const ET_EXEC: u16 = 2;
    const ET_DYN: u16 = 3;
    const PT_INTERP: u32 = 3;

    let wide = *head.get(4)? == 2;

    let r = Reader {
        head,
        big: *head.get(5)? == 2,
    };

    // Only Linux and generic binaries are produced for Linux, where the latter
    // is what almost all of them are.
    let os = match head.get(7)? {
        0 | 3 => Os::Linux,
        9 => Os::Other("freebsd"),
        _ => Os::Other("unknown"),
    };

    let arch = match r.u16(18)? {
        62 => Arch::X86_64,
        3 => Arch::X86,
        183 => Arch::Aarch64,
        40 => Arch::Other("arm"),
        243 => Arch::Other("riscv"),
        21 => Arch::Other("powerpc64"),
        22 => Arch::Other("s390x"),
        258 => Arch::Other("loongarch64"),
        8 => Arch::Other("mips"),
        _ => Arch::Other("unknown"),
    };

    let program = match r.u16(16)? {
        ET_EXEC => true,
        ET_DYN => {
            // Position independent programs and shared libraries are the same
            // type of file. A program either names its interpreter or is
            // static, in which case it has an entry point.
            let (entry, offset, size, count) = if wide {
                (r.u64(24)?, r.u64(32)?, r.u16(54)?, r.u16(56)?)
            } else {
                (
                    u64::from(r.u32(24)?),
                    u64::from(r.u32(28)?),
                    r.u16(42)?,
                    r.u16(44)?,
                )
            };

            let interpreted = (0..u64::from(count)).any(|i| {
                offset
                    .checked_add(i * u64::from(size))
                    .and_then(|at| r.u32(usize::try_from(at).ok()?))
                    == Some(PT_INTERP)
            });

            interpreted || (entry != 0 && !is_library_name(name))
        }
        _ => false,
    };

    Some(if program {
        Format::Program(os, arch)
    } else {
        Format::Library
    })
}

/// Where the header of a program for Windows is, past the one for DOS.
fn pe_header(r: &Reader<'_>) -> Option<usize> {
    let at = usize::try_from(r.u32(0x3c)?).ok()?;
    (r.array(at)? == *b"PE\0\0").then_some(at)
}

/// The architecture of a program for Windows.
fn pe_arch(head: &[u8]) -> Option<Arch> {
    let r = Reader { head, big: false };
    let at = pe_header(&r)?;

    Some(match r.u16(at.checked_add(4)?)? {
        0x8664 => Arch::X86_64,
        // Also what programs for .NET which run on anything have.
        0x014c => Arch::X86,
        0xaa64 => Arch::Aarch64,
        _ => return None,
    })
}

fn macho_arch(cpu: u32) -> Arch {
    match cpu {
        0x0100_0007 => Arch::X86_64,
        0x0100_000c => Arch::Aarch64,
        7 => Arch::X86,
        _ => Arch::Other("unknown"),
    }
}

fn macho(head: &[u8]) -> Option<Format> {
    const MH_EXECUTE: u32 = 2;

    let r = Reader { head, big: false };

    Some(if r.u32(12)? == MH_EXECUTE {
        Format::Program(Os::Macos, macho_arch(r.u32(4)?))
    } else {
        Format::Library
    })
}

fn macho_universal(name: &str, head: &[u8]) -> Option<Format> {
    let r = Reader { head, big: true };

    // Java classes start with the same bytes, followed by a version which is
    // larger than any number of architectures.
    let count = r.u32(4)?;

    if !(1..=16).contains(&count) {
        return None;
    }

    Some(if is_library_name(name) {
        Format::Library
    } else if count == 1 {
        Format::Program(Os::Macos, macho_arch(r.u32(8)?))
    } else {
        Format::Program(Os::Macos, Arch::Universal)
    })
}

/// Test for the macros which start a manual page, past any leading comments.
fn is_man(head: &[u8]) -> bool {
    let mut lines = head.split(|&b| b == b'\n').take(64).peekable();

    if !lines
        .peek()
        .is_some_and(|line| line.starts_with(b".") || line.starts_with(b"'\\\""))
    {
        return false;
    }

    lines.any(|line| line.starts_with(b".TH ") || line.starts_with(b".Dd "))
}

/// Reads numbers out of the head of a file.
struct Reader<'a> {
    head: &'a [u8],
    big: bool,
}

impl Reader<'_> {
    fn array<const N: usize>(&self, at: usize) -> Option<[u8; N]> {
        self.head.get(at..at.checked_add(N)?)?.try_into().ok()
    }

    fn u16(&self, at: usize) -> Option<u16> {
        let b = self.array(at)?;
        Some(if self.big {
            u16::from_be_bytes(b)
        } else {
            u16::from_le_bytes(b)
        })
    }

    fn u32(&self, at: usize) -> Option<u32> {
        let b = self.array(at)?;
        Some(if self.big {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        })
    }

    fn u64(&self, at: usize) -> Option<u64> {
        let b = self.array(at)?;
        Some(if self.big {
            u64::from_be_bytes(b)
        } else {
            u64::from_le_bytes(b)
        })
    }
}

#[cfg(test)]
pub mod tests {
    use super::{Format, is_graphical};
    use crate::platform::{Arch, Host, Os};

    /// A minimal ELF header of a static program.
    pub fn elf_program(machine: u16) -> Vec<u8> {
        let mut out = vec![0; 64];
        out[..8].copy_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1, 1, 0]);
        out[16] = 2;
        out[18..20].copy_from_slice(&machine.to_le_bytes());
        out
    }

    /// A minimal header of a program for Windows.
    pub fn pe_program(machine: u16, subsystem: u16) -> Vec<u8> {
        let mut out = vec![0; 192];
        out[..2].copy_from_slice(b"MZ");
        out[0x3c] = 64;
        out[64..68].copy_from_slice(b"PE\0\0");
        out[68..70].copy_from_slice(&machine.to_le_bytes());
        out[156..158].copy_from_slice(&subsystem.to_le_bytes());
        out
    }

    #[test]
    fn detects_the_running_binary() {
        let exe = std::env::current_exe().unwrap();
        let head = std::fs::read(exe).unwrap();
        let format = Format::detect("stuva", &head[..super::HEAD]);
        assert!(
            format.runs_on(&Host::current(&terrarium::Real::new().into())),
            "{format:?}"
        );
    }

    #[test]
    fn elf_kinds() {
        let x86_64 = elf_program(62);
        assert_eq!(
            Format::detect("a", &x86_64),
            Format::Program(Os::Linux, Arch::X86_64)
        );

        // A dynamic object without an interpreter or an entry point.
        let mut library = x86_64.clone();
        library[16] = 3;
        assert_eq!(Format::detect("a", &library), Format::Library);

        // An entry point makes it a static program, unless it is named as a
        // library, since linkers have been known to set it for those.
        library[24] = 1;
        assert_eq!(
            Format::detect("a", &library),
            Format::Program(Os::Linux, Arch::X86_64)
        );
        assert_eq!(Format::detect("libfoo.so.1.2", &library), Format::Library);

        // Cut short.
        assert_eq!(Format::detect("a", &x86_64[..10]), Format::Other);
    }

    #[test]
    fn windows() {
        for (machine, arch) in [
            (0x8664, Arch::X86_64),
            (0x014c, Arch::X86),
            (0xaa64, Arch::Aarch64),
            (0x0200, Arch::Other("unknown")),
        ] {
            assert_eq!(
                Format::detect("a.EXE", &pe_program(machine, 3)),
                Format::Program(Os::Windows, arch)
            );
        }

        assert_eq!(
            Format::detect("a.dll", &pe_program(0x8664, 3)),
            Format::Library
        );

        assert!(is_graphical(&pe_program(0x8664, 2)));
        assert!(!is_graphical(&pe_program(0x8664, 3)));
        assert!(!is_graphical(&pe_program(0x8664, 2)[..100]));
        assert!(!is_graphical(&elf_program(62)));

        // Cut short, and with a header which is nowhere to be found.
        for head in [&b"MZ"[..], &[b"MZ".as_slice(), &[0xff; 64]].concat()] {
            assert_eq!(
                Format::detect("a.exe", head),
                Format::Program(Os::Windows, Arch::Other("unknown"))
            );
        }
    }

    #[test]
    fn others() {
        assert_eq!(Format::detect("a", b"#!/bin/sh\n"), Format::Script);
        assert_eq!(
            Format::detect("a.1", b".\\\" comment\n.TH A 1\n"),
            Format::Man
        );
        assert_eq!(
            Format::detect("a.1", b"1.0 notes\n.TH A 1\n"),
            Format::Other
        );
        assert_eq!(
            Format::detect("A.class", &[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 65]),
            Format::Other
        );
        assert_eq!(
            Format::detect("a", &[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 2]),
            Format::Program(Os::Macos, Arch::Universal)
        );
        assert_eq!(Format::detect("a", b""), Format::Other);
    }
}
