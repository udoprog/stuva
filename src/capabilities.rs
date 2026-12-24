//! What capabilities are called and what they let a program do.

use terrarium::Capabilities;

/// What each capability lets a program do.
const ABOUT: &[(&str, &str)] = &[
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

/// The capability with a name, with or without `cap_` first.
///
/// [`Capabilities::named`] also takes numbers, even of those that it has no name
/// for. Those are refused, since what is chosen is saved and explained by name.
pub fn named(text: &str) -> Option<Capabilities> {
    let found = Capabilities::named(text)?;
    let name = found.names().next()?;
    let short = name.strip_prefix("cap_").unwrap_or(name);

    text.trim()
        .to_ascii_lowercase()
        .ends_with(short)
        .then_some(found)
}

/// Parse the names of any number of them, which has to be at least one.
pub fn parse<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<Capabilities, String> {
    let mut out = Capabilities::NONE;

    for name in names {
        let found = named(name).ok_or_else(|| {
            format!("{name:?} is not a capability, see `man capabilities` for what there is")
        })?;

        out = out.union(found);
    }

    if out.is_empty() {
        return Err(String::from("expected the name of a capability"));
    }

    Ok(out)
}

/// Explain what each of them is for, on a line of its own.
pub fn explain(capabilities: Capabilities) -> Vec<String> {
    let names = capabilities.names().collect::<Vec<_>>();
    let width = names
        .iter()
        .map(|name| name.len())
        .max()
        .unwrap_or_default();

    names
        .into_iter()
        .map(
            |name| match ABOUT.iter().find(|(other, _)| *other == name) {
                Some((_, about)) => format!("{name:<width$}  {about}"),
                None => name.to_owned(),
            },
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use terrarium::Capabilities;

    use super::{ABOUT, explain, named, parse};

    #[test]
    fn explains_every_capability() {
        let known = (0..64)
            .filter_map(|number| Capabilities::named(&number.to_string())?.names().next())
            .collect::<Vec<_>>();
        let explained = ABOUT.iter().map(|(name, _)| *name).collect::<Vec<_>>();
        assert_eq!(explained, known);
    }

    #[test]
    fn lines_up_explanations() {
        let all = parse(["net_raw", "bpf"]).unwrap();

        assert_eq!(
            explain(all),
            [
                "cap_net_raw  see and send anything on the network, including the traffic of other programs",
                "cap_bpf      run code of some kinds in the kernel",
            ]
        );
    }

    #[test]
    fn only_takes_names() {
        let raw = Capabilities::named("cap_net_raw");
        assert!(raw.is_some());

        for name in ["net_raw", "cap_net_raw", "CAP_NET_RAW", " net_raw "] {
            assert_eq!(named(name), raw, "{name:?}");
        }

        for name in ["13", "cap_13", "50", "", "cap_", "raw"] {
            assert_eq!(named(name), None, "{name:?}");
            assert!(parse([name]).is_err(), "{name:?}");
        }

        assert!(parse([]).is_err());
    }
}
