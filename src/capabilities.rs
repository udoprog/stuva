//! Capabilities, which let a program do some of what only root can.
//!
//! They belong to the file of a program, and only root can give them to one.
//! Writing to the file takes them away, and so does replacing it.

use std::fmt;

/// Every capability by its number, with what it lets a program do.
const ALL: &[(&str, &str)] = &[
    ("cap_chown", "change who owns any file"),
    (
        "cap_dac_override",
        "read, write and run any file, whatever its permissions are",
    ),
    (
        "cap_dac_read_search",
        "read any file and look in any directory",
    ),
    (
        "cap_fowner",
        "change the permissions of files that belong to others",
    ),
    (
        "cap_fsetid",
        "keep files running as their owner or group after changing them",
    ),
    ("cap_kill", "stop or signal programs of any user"),
    (
        "cap_setgid",
        "become any group, which is as good as being root",
    ),
    (
        "cap_setuid",
        "become any user, which is as good as being root",
    ),
    (
        "cap_setpcap",
        "change which capabilities it can pass on to other programs",
    ),
    (
        "cap_linux_immutable",
        "change files that are marked as not possible to change",
    ),
    (
        "cap_net_bind_service",
        "listen on the ports below 1024, like web servers do",
    ),
    (
        "cap_net_broadcast",
        "send to and receive from everything on the local network at once",
    ),
    (
        "cap_net_admin",
        "change the settings of the network, such as interfaces, routes and the firewall",
    ),
    (
        "cap_net_raw",
        "see and send anything on the network, including the traffic of other programs",
    ),
    (
        "cap_ipc_lock",
        "keep any amount of memory from being swapped out",
    ),
    (
        "cap_ipc_owner",
        "use the memory that programs of other users share between them",
    ),
    (
        "cap_sys_module",
        "load code into the kernel, which is as good as being root",
    ),
    (
        "cap_sys_rawio",
        "use hardware and memory directly, which is as good as being root",
    ),
    (
        "cap_sys_chroot",
        "change what it sees as the root directory",
    ),
    (
        "cap_sys_ptrace",
        "look into and change any running program, which is as good as being root",
    ),
    ("cap_sys_pacct", "record every program that is run"),
    (
        "cap_sys_admin",
        "manage most of the system, which is as good as being root",
    ),
    ("cap_sys_boot", "restart the computer"),
    (
        "cap_sys_nice",
        "give itself and other programs a higher priority",
    ),
    ("cap_sys_resource", "go past the limits of what it can use"),
    ("cap_sys_time", "set the clock"),
    ("cap_sys_tty_config", "change the settings of any terminal"),
    ("cap_mknod", "create devices"),
    ("cap_lease", "be told before others open any file"),
    ("cap_audit_write", "add to the security log"),
    ("cap_audit_control", "change what is in the security log"),
    (
        "cap_setfcap",
        "give any capability to any program, which is as good as being root",
    ),
    (
        "cap_mac_override",
        "ignore the security policy of the system",
    ),
    ("cap_mac_admin", "change the security policy of the system"),
    ("cap_syslog", "read and clear the log of the kernel"),
    (
        "cap_wake_alarm",
        "wake the computer up when it is suspended",
    ),
    (
        "cap_block_suspend",
        "keep the computer from being suspended",
    ),
    ("cap_audit_read", "read the security log"),
    (
        "cap_perfmon",
        "measure what every program and the kernel is doing",
    ),
    ("cap_bpf", "run code of some kinds in the kernel"),
    (
        "cap_checkpoint_restore",
        "save and restore programs while they are running",
    ),
];

/// Any number of capabilities.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities(u64);

impl Capabilities {
    pub const NONE: Self = Self(0);

    /// Parse the name of a capability, with or without `cap_` first.
    pub fn named(text: &str) -> Option<Self> {
        let text = text.trim().to_ascii_lowercase();
        let short = text.strip_prefix("cap_").unwrap_or(&text);

        let number = ALL
            .iter()
            .position(|(name, _)| name.strip_prefix("cap_") == Some(short))?;

        Some(Self(1_u64.checked_shl(u32::try_from(number).ok()?)?))
    }

    /// Parse the names of any number of them, which has to be at least one.
    pub fn parse<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<Self, String> {
        let mut out = Self::NONE;

        for name in names {
            let found = Self::named(name).ok_or_else(|| {
                format!("{name:?} is not a capability, see `man capabilities` for what there is")
            })?;

            out = out.and(found);
        }

        if out.is_empty() {
            return Err(String::from("expected the name of a capability"));
        }

        Ok(out)
    }

    /// Those that a program has once it is started, going by what is stored
    /// along with its file. That is the `vfs_cap_data` of the kernel.
    pub fn from_file(data: &[u8]) -> Self {
        /// Whether a program starts out with using them, rather than having to
        /// ask for it.
        const EFFECTIVE: u32 = 1;

        let (words, _) = data.as_chunks();
        let mut words = words.iter().copied().map(u32::from_le_bytes);

        let Some(header) = words.next() else {
            return Self::NONE;
        };

        // The others are either from before there were this many, or only for
        // what is in a container.
        if header >> 24 != 2 || header & EFFECTIVE == 0 {
            return Self::NONE;
        }

        // What it can inherit comes after each half of what it is given.
        let low = words.next().unwrap_or_default();
        let high = words.nth(1).unwrap_or_default();
        Self(u64::from(high) << 32 | u64::from(low))
    }

    pub fn is_empty(self) -> bool {
        self == Self::NONE
    }

    /// Those that are in either of them.
    pub fn and(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether everything in `other` is in here.
    pub fn has(self, other: Self) -> bool {
        self.and(other) == self
    }

    fn iter(self) -> impl Iterator<Item = &'static (&'static str, &'static str)> {
        let all = ALL.iter().enumerate();

        all.filter(move |(number, _)| self.0 >> number & 1 == 1)
            .map(|(_, capability)| capability)
    }

    pub fn names(self) -> impl Iterator<Item = &'static str> {
        self.iter().map(|(name, _)| *name)
    }

    /// The names the way that they are written in commands.
    pub fn argument(self) -> String {
        self.names().collect::<Vec<_>>().join(",")
    }

    /// Explain what each of them is for, on a line of its own.
    pub fn explain(self) -> Vec<String> {
        let width = self.names().map(str::len).max().unwrap_or_default();

        self.iter()
            .map(|(name, about)| format!("{name:<width$}  {about}"))
            .collect()
    }
}

impl fmt::Display for Capabilities {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_empty() {
            return f.write_str("none");
        }

        f.write_str(&self.names().collect::<Vec<_>>().join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::{ALL, Capabilities};

    #[test]
    fn names() {
        let both = Capabilities::parse(["CAP_NET_RAW", " net_admin"]).unwrap();
        assert_eq!(both.to_string(), "cap_net_admin, cap_net_raw");
        assert_eq!(both.argument(), "cap_net_admin,cap_net_raw");
        assert_eq!(Capabilities::NONE.to_string(), "none");

        let raw = Capabilities::named("cap_net_raw").unwrap();
        assert!(both.has(raw) && !raw.has(both) && raw.has(Capabilities::NONE));

        for names in [&["net"][..], &[""], &[], &["cap_net_raw", "cap_cap_bpf"]] {
            assert!(Capabilities::parse(names.iter().copied()).is_err());
        }
    }

    /// The numbers are those of the kernel.
    #[test]
    fn numbers() {
        assert_eq!(ALL.len(), 41);

        for (name, number) in [
            ("cap_chown", 0),
            ("cap_net_admin", 12),
            ("cap_net_raw", 13),
            ("cap_sys_admin", 21),
            ("cap_setfcap", 31),
            ("cap_syslog", 34),
            ("cap_checkpoint_restore", 40),
        ] {
            assert_eq!(Capabilities::named(name), Some(Capabilities(1 << number)));
        }
    }

    #[test]
    fn explains() {
        let both = Capabilities::parse(["cap_net_raw", "cap_net_admin"]).unwrap();
        let lines = both.explain();
        assert!(lines[0].starts_with("cap_net_admin  change the settings of the network"));
        assert!(lines[1].starts_with("cap_net_raw    see and send anything"));
    }

    #[test]
    fn files() {
        let data = |header: u32, words: [u32; 4]| {
            let words = [header].into_iter().chain(words);
            words.flat_map(u32::to_le_bytes).collect::<Vec<_>>()
        };

        let both = Capabilities::parse(["cap_net_raw", "cap_bpf"]).unwrap();
        let words = [1 << 13, 0xffff, 1 << 7, 0xffff];
        assert_eq!(Capabilities::from_file(&data(0x0200_0001, words)), both);

        for other in [data(0x0200_0000, words), data(0x0300_0001, words), vec![1]] {
            assert_eq!(Capabilities::from_file(&other), Capabilities::NONE);
        }
    }
}
