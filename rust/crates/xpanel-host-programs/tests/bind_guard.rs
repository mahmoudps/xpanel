//! The bind guard binary on the running kernel: it executes its program confined to the
//! listed TCP ports, or unconfined with a stderr notice when the kernel cannot do it.

use std::net::{TcpListener, UdpSocket};
use std::os::unix::net::UnixListener;
use std::process::Command;

const GUARD: &str = env!("CARGO_BIN_EXE_xpanel-bind-guard");
const PROBE: &str = "XPANEL_BIND_GUARD_PROBE";

fn abi() -> i64 {
    let out = Command::new(GUARD).arg("--abi").output().unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

fn two_free_ports() -> (u16, u16) {
    let a = TcpListener::bind("127.0.0.1:0").unwrap();
    let b = TcpListener::bind("127.0.0.1:0").unwrap();
    (
        a.local_addr().unwrap().port(),
        b.local_addr().unwrap().port(),
    )
}

/// Runs only inside the guard (the tests below start this binary as its program): binds the
/// allowed TCP port if any, is refused the other one with EACCES, and still binds UDP and Unix
/// sockets, which the guard leaves alone.
#[test]
fn probe_inside_guard() {
    let Ok(spec) = std::env::var(PROBE) else {
        return;
    };
    let (allowed, denied) = spec.split_once(',').unwrap();
    if !allowed.is_empty() {
        TcpListener::bind(format!("127.0.0.1:{allowed}")).expect("the allowed port binds");
    }
    let err =
        TcpListener::bind(format!("127.0.0.1:{denied}")).expect_err("the other port is refused");
    assert_eq!(err.raw_os_error(), Some(libc::EACCES), "{err}");
    UdpSocket::bind("127.0.0.1:0").expect("UDP is not restricted");
    let dir = std::env::temp_dir().join(format!("xpanel-bind-guard-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let unix = UnixListener::bind(dir.join("probe.sock"));
    std::fs::remove_dir_all(&dir).unwrap();
    unix.expect("Unix sockets are not restricted");
}

fn run_probe(allowed: Option<u16>, denied: u16) -> std::process::Output {
    let mut cmd = Command::new(GUARD);
    if let Some(port) = allowed {
        cmd.args(["--allow-tcp", &port.to_string()]);
    }
    cmd.arg("--")
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "probe_inside_guard", "--test-threads=1"])
        .env(
            PROBE,
            format!(
                "{},{denied}",
                allowed.map(|p| p.to_string()).unwrap_or_default()
            ),
        )
        .output()
        .unwrap()
}

fn assert_probe_passed(out: &std::process::Output) {
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn supported() -> bool {
    let abi = abi();
    if abi < 4 {
        xpanel_core::testing::skip(&format!(
            "this kernel reports Landlock ABI {abi}; TCP bind control needs ABI 4 (Linux 6.7 or later with landlock in the LSM list)"
        ));
    }
    abi >= 4
}

#[test]
fn guard_allows_only_the_listed_tcp_port() {
    if !supported() {
        return;
    }
    let (allowed, denied) = two_free_ports();
    assert_probe_passed(&run_probe(Some(allowed), denied));
}

#[test]
fn guard_with_no_port_refuses_every_tcp_bind() {
    if !supported() {
        return;
    }
    let (_, denied) = two_free_ports();
    assert_probe_passed(&run_probe(None, denied));
}

#[test]
fn guard_refuses_bad_usage_and_reports_a_missing_program() {
    let out = Command::new(GUARD)
        .args(["--allow-tcp", "0", "--", "/bin/true"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let out = Command::new(GUARD)
        .args(["--", "/nonexistent/xpanel-program"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(127));
}

#[test]
fn a_linker_variable_reaches_the_program_and_not_the_guard() {
    use xpanel_os::systemd::guarded_name;
    assert_eq!(guarded_name("NODE_ENV"), "NODE_ENV");
    let out = Command::new(GUARD)
        .args(["--", "/usr/bin/env"])
        .env(guarded_name("LD_BIND_NOW"), "1")
        .output()
        .unwrap();
    let env = String::from_utf8(out.stdout).unwrap();
    assert!(env.lines().any(|l| l == "LD_BIND_NOW=1"), "{env}");
    assert!(!env.contains(&guarded_name("LD_BIND_NOW")), "{env}");
}
