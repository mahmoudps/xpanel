//! The systemd-run of Enterprise Linux 8 (systemd 239) stops at an option or a property it does
//! not know, where a unit file with the same line only logs a warning. The panel writes one command
//! for every system; here it loses what 239 cannot take, right before it runs.

use std::borrow::Cow;
use std::sync::OnceLock;

pub(crate) const SYSTEMD_RUN: &str = "/usr/bin/systemd-run";

/// Properties the systemd-run of 239 refuses. The limits of slices, users, capabilities,
/// `NoNewPrivileges` and the file system protection stay.
const UNKNOWN: [&str; 9] = [
    "LockPersonality",
    "OnSuccess",
    "ProtectClock",
    "ProtectHostname",
    "ProtectKernelLogs",
    "ProtectProc",
    "RestrictSUIDSGID",
    "SocketBindAllow",
    "SocketBindDeny",
];

/// Whether this host has the systemd of Enterprise Linux 8.
pub(crate) fn is_old() -> bool {
    static OLD: OnceLock<bool> = OnceLock::new();
    *OLD.get_or_init(|| {
        std::fs::read_to_string("/etc/os-release")
            .is_ok_and(|t| t.lines().any(|l| l == "PLATFORM_ID=\"platform:el8\""))
    })
}

/// `argv` as this host's systemd-run takes it, also where a shell starts that one, as in a pipe
/// of its own; any other command is unchanged.
pub(crate) fn host_argv(argv: &[String]) -> Cow<'_, [String]> {
    match argv.iter().position(|a| a == SYSTEMD_RUN) {
        Some(at) if is_old() => Cow::Owned(for_old_from(argv, at)),
        _ => Cow::Borrowed(argv),
    }
}

fn for_old_from(argv: &[String], at: usize) -> Vec<String> {
    [argv[..at].to_vec(), for_old(&argv[at..])].concat()
}

/// The same for a command line without the program's name.
pub(crate) fn host_options(argv: &[String]) -> Cow<'_, [String]> {
    if is_old() {
        Cow::Owned(for_old(argv))
    } else {
        Cow::Borrowed(argv)
    }
}

fn for_old(argv: &[String]) -> Vec<String> {
    let end = argv.iter().position(|a| a == "--").unwrap_or(argv.len());
    let known = |p: &str| {
        !p.split_once('=')
            .is_some_and(|(name, _)| UNKNOWN.contains(&name))
    };
    let mut out = Vec::with_capacity(argv.len());
    let mut options = argv[..end].iter();
    while let Some(a) = options.next() {
        if a == "--property" {
            if let Some(p) = options.next().filter(|p| known(p)) {
                out.extend([a.clone(), p.clone()]);
            }
        } else if let Some(cwd) = a.strip_prefix("--working-directory=") {
            out.push(format!("--property=WorkingDirectory={cwd}"));
        } else if a.strip_prefix("--property=").is_none_or(known) {
            out.push(a.clone());
        }
    }
    out.extend_from_slice(&argv[end..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_that_a_shell_starts_is_translated_and_the_words_before_it_are_not() {
        let argv = |s: &str| s.split(' ').map(str::to_owned).collect::<Vec<_>>();
        let before = "/usr/bin/bash -c x bash 3 mariadb-dump -- --property=ProtectClock=yes";
        let given = argv(&format!(
            "{before} {SYSTEMD_RUN} --working-directory=/home/a --property=ProtectClock=yes -- /bin/x --working-directory=/y"
        ));
        let at = given.iter().position(|a| a == SYSTEMD_RUN).unwrap();
        assert_eq!(
            for_old_from(&given, at),
            argv(&format!(
                "{before} {SYSTEMD_RUN} --property=WorkingDirectory=/home/a -- /bin/x --working-directory=/y"
            ))
        );
    }

    #[test]
    fn an_old_systemd_run_gets_only_what_it_knows() {
        let argv = |s: &[&str]| s.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            for_old(&argv(&[
                SYSTEMD_RUN,
                "--unit=x.service",
                "--working-directory=/home/alice/a b",
                "--property",
                "ProtectProc=invisible",
                "--property",
                "NoNewPrivileges=yes",
                "--property=SocketBindDeny=any",
                "--property=User=1001",
                "--",
                "/bin/sh",
                "--property=ProtectProc=invisible",
                "--working-directory=/x",
            ])),
            argv(&[
                SYSTEMD_RUN,
                "--unit=x.service",
                "--property=WorkingDirectory=/home/alice/a b",
                "--property",
                "NoNewPrivileges=yes",
                "--property=User=1001",
                "--",
                "/bin/sh",
                "--property=ProtectProc=invisible",
                "--working-directory=/x",
            ])
        );
    }
}
