//! `xpanel-bind-guard [--allow-tcp <port>]... -- <program> [args...]` confines TCP bind of the
//! program and everything it starts to the listed ports with Landlock (kernel ABI 4 or later),
//! sets `no_new_privs`, then executes the program. It needs no BPF, so it holds where systemd's
//! `SocketBindDeny=` is silently ignored (systemd built without BPF support).
//!
//! On a kernel without Landlock network control it still runs the program and says so on
//! stderr; systemd's `SocketBind*` is then the only control. `xpanel-bind-guard --abi` prints
//! the kernel's Landlock ABI (0 when Landlock is unavailable).

use std::ffi::OsString;
use std::io;
use std::os::unix::process::CommandExt;
use std::process::Command;

use xpanel_os::systemd::LATE_VARIABLE;

/// The first Landlock ABI that controls TCP bind.
pub const NET_ABI: i64 = 4;

const CREATE_RULESET_VERSION: u32 = 1;
const RULE_NET_PORT: libc::c_int = 2;
const ACCESS_NET_BIND_TCP: u64 = 1;

#[repr(C)]
struct RulesetAttr {
    handled_access_fs: u64,
    handled_access_net: u64,
}

#[repr(C)]
struct NetPortAttr {
    allowed_access: u64,
    port: u64,
}

/// The parsed command line.
#[derive(Debug, PartialEq, Eq)]
pub enum Invocation {
    Abi,
    Run {
        ports: Vec<u16>,
        program: OsString,
        args: Vec<OsString>,
    },
}

pub fn parse_args(args: impl IntoIterator<Item = OsString>) -> Option<Invocation> {
    let mut args = args.into_iter();
    let mut ports = Vec::new();
    loop {
        let arg = args.next()?;
        match arg.to_str()? {
            "--abi" if ports.is_empty() => return args.next().is_none().then_some(Invocation::Abi),
            "--allow-tcp" => {
                let port = args.next()?.to_str()?.parse::<u16>().ok()?;
                if port == 0 {
                    return None;
                }
                ports.push(port);
            }
            "--" => break,
            _ => return None,
        }
    }
    let program = args.next()?;
    Some(Invocation::Run {
        ports,
        program,
        args: args.collect(),
    })
}

/// The running kernel's Landlock ABI; 0 when Landlock is not built in or not enabled.
pub fn landlock_abi() -> i64 {
    // SAFETY: a null attribute with size 0 and the version flag only queries the ABI.
    let abi = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<RulesetAttr>(),
            0usize,
            CREATE_RULESET_VERSION,
        )
    };
    abi.max(0)
}

fn check(ret: libc::c_long) -> io::Result<libc::c_long> {
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

/// Restricts TCP bind of the calling thread, and of every program it executes, to `ports`.
pub fn restrict_tcp_bind(ports: &[u16]) -> io::Result<()> {
    let attr = RulesetAttr {
        handled_access_fs: 0,
        handled_access_net: ACCESS_NET_BIND_TCP,
    };
    // SAFETY: `attr` is a valid ruleset attribute of the size passed.
    let fd = check(unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &raw const attr,
            size_of::<RulesetAttr>(),
            0u32,
        )
    })? as libc::c_int;
    let result = (|| {
        for &port in ports {
            let rule = NetPortAttr {
                allowed_access: ACCESS_NET_BIND_TCP,
                port: u64::from(port),
            };
            // SAFETY: `fd` is the ruleset just created and `rule` a valid port rule.
            check(unsafe {
                libc::syscall(
                    libc::SYS_landlock_add_rule,
                    fd,
                    RULE_NET_PORT,
                    &raw const rule,
                    0u32,
                )
            })?;
        }
        // SAFETY: prctl with constant arguments.
        check(unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) }.into())?;
        // SAFETY: `fd` is a valid ruleset descriptor.
        check(unsafe { libc::syscall(libc::SYS_landlock_restrict_self, fd, 0u32) })?;
        Ok(())
    })();
    // SAFETY: `fd` is owned here and closed once.
    unsafe { libc::close(fd) };
    result
}

pub fn cli_main() -> i32 {
    let Some(invocation) = parse_args(std::env::args_os().skip(1)) else {
        eprintln!(
            "usage: xpanel-bind-guard [--allow-tcp <port>]... -- <program> [args...] | --abi"
        );
        return 2;
    };
    let (ports, program, args) = match invocation {
        Invocation::Abi => {
            println!("{}", landlock_abi());
            return 0;
        }
        Invocation::Run {
            ports,
            program,
            args,
        } => (ports, program, args),
    };
    let abi = landlock_abi();
    if abi < NET_ABI {
        eprintln!(
            "xpanel-bind-guard: the TCP bind guard is unavailable (kernel Landlock ABI {abi}, needs {NET_ABI}); running without it"
        );
    } else if let Err(e) = restrict_tcp_bind(&ports) {
        // The kernel supports the guard, so a failure here is never run past.
        eprintln!("xpanel-bind-guard: cannot restrict TCP bind: {e}");
        return 1;
    }
    let mut command = Command::new(&program);
    for (name, value) in std::env::vars_os() {
        if let Some(own) = name.to_str().and_then(|n| n.strip_prefix(LATE_VARIABLE))
            && own.starts_with("LD_")
        {
            command.env(own, value).env_remove(&name);
        }
    }
    let e = command.args(args).exec();
    eprintln!(
        "xpanel-bind-guard: cannot execute {}: {e}",
        program.to_string_lossy()
    );
    if e.kind() == io::ErrorKind::NotFound {
        127
    } else {
        126
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Option<Invocation> {
        parse_args(args.iter().map(OsString::from))
    }

    #[test]
    fn arguments_list_ports_then_the_program() {
        assert_eq!(
            parse(&[
                "--allow-tcp",
                "20001",
                "--",
                "/usr/bin/node",
                "--allow-tcp",
                "x"
            ]),
            Some(Invocation::Run {
                ports: vec![20001],
                program: "/usr/bin/node".into(),
                args: vec!["--allow-tcp".into(), "x".into()],
            })
        );
        assert_eq!(
            parse(&["--", "/bin/sh"]),
            Some(Invocation::Run {
                ports: vec![],
                program: "/bin/sh".into(),
                args: vec![],
            })
        );
        assert_eq!(parse(&["--abi"]), Some(Invocation::Abi));
    }

    #[test]
    fn malformed_arguments_run_nothing() {
        for bad in [
            &[][..],
            &["--"],
            &["/bin/sh"],
            &["--allow-tcp", "0", "--", "/bin/sh"],
            &["--allow-tcp", "65536", "--", "/bin/sh"],
            &["--allow-tcp", "--", "/bin/sh"],
            &["--allow-udp", "53", "--", "/bin/sh"],
            &["--abi", "--", "/bin/sh"],
        ] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
    }
}
