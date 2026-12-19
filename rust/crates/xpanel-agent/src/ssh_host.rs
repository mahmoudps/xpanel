//! The SSH page's host side: the facts a sign-in policy is checked against before it is saved,
//! the proof that a new port answers, and starting or stopping the daemon. Every command is a
//! fixed argv; a request carries only a port, a policy or a verb.

use std::collections::BTreeSet;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::io::AsyncReadExt;
use xpanel_core::{ErrorCode, Result};
use xpanel_os::SupportedOs;

use crate::error::xpanel_err_detail;
use crate::executor::LinuxHostExecutor;

const SYSTEMCTL: &str = "/usr/bin/systemctl";
const SEMANAGE: &str = "/usr/sbin/semanage";
const SSHD: &str = "/usr/sbin/sshd";
const SSH_UNITS: [&str; 3] = ["ssh.service", "sshd.service", "ssh.socket"];
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// How long a started or stopped daemon is given before its port is asked.
const SETTLE: Duration = Duration::from_secs(1);
pub const SSH_PORT_LIST: [&str; 3] = [SEMANAGE, "port", "-l"];
pub const LOCKOUT_REASONS: [&str; 3] = [
    "root_has_no_key",
    "root_has_no_password",
    "no_other_administrator",
];

fn invalid(msg: &str) -> xpanel_core::XpanelError {
    xpanel_err_detail(
        ErrorCode::Validation,
        msg,
        &[("stateChanged", Value::Bool(false))],
    )
}

fn port_of(value: &Value) -> Result<u16> {
    value
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p >= 1)
        .ok_or_else(|| invalid("an SSH port from 1 to 65535 is required"))
}

/// The body has exactly these keys, so a misspelt field is refused rather than ignored.
fn exact<'a>(body: &'a Value, keys: &[&str]) -> Result<&'a Map<String, Value>> {
    body.as_object()
        .filter(|o| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)))
        .ok_or_else(|| invalid("unsupported SSH request field"))
}

/// `/proc/net/tcp{,6}`: the local address is hex `addr:port`, state `0A` is LISTEN.
pub fn listening_ports(tables: &[&str]) -> BTreeSet<u16> {
    tables
        .iter()
        .flat_map(|t| t.lines().skip(1))
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            (fields.get(3) == Some(&"0A"))
                .then(|| fields.get(1)?.rsplit(':').next())
                .flatten()
                .and_then(|p| u16::from_str_radix(p, 16).ok())
        })
        .collect()
}

/// sudo and wheel members other than root whose login shell lets them in.
pub fn other_administrators(group: &str, passwd: &str) -> usize {
    let login_shell = |name: &str| {
        passwd
            .lines()
            .map(|l| l.split(':').collect::<Vec<_>>())
            .find(|f| f.len() == 7 && f[0] == name)
            .is_some_and(|f| {
                let shell = f[6];
                !shell.is_empty()
                    && !shell.ends_with("/nologin")
                    && !shell.ends_with("/false")
                    && !shell.ends_with("/jailshell")
            })
    };
    group
        .lines()
        .map(|l| l.split(':').collect::<Vec<_>>())
        .filter(|f| f.len() == 4 && matches!(f[0], "sudo" | "wheel"))
        .flat_map(|f| {
            f[3].split(',')
                .filter(|n| !n.is_empty())
                .collect::<Vec<_>>()
        })
        .filter(|n| *n != "root")
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|n| login_shell(n))
        .count()
}

/// A usable crypt(3) hash starts with `$`; `!` and `*` mark a locked or empty password. Only
/// this verdict leaves the function.
pub fn root_password_usable(shadow: &str) -> bool {
    shadow
        .lines()
        .find_map(|l| l.strip_prefix("root:"))
        .and_then(|rest| rest.split(':').next())
        .is_some_and(|hash| hash.starts_with('$'))
}

/// Ways back into the host. A fact that could not be read is `None` and never counts as a way in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccessFacts {
    pub root_keys: Option<usize>,
    pub root_password: Option<bool>,
    pub other_administrators: Option<usize>,
}

/// Why a policy would leave nobody able to sign in over SSH, or `None` when a way in stays open.
pub fn lockout_reason(
    password_auth: bool,
    pubkey_auth: bool,
    root_login: &str,
    facts: AccessFacts,
) -> Option<&'static str> {
    let root_by_key = pubkey_auth && matches!(root_login, "yes" | "prohibit-password");
    let root_by_password = password_auth && root_login == "yes";
    if (root_by_key && facts.root_keys.unwrap_or(0) > 0)
        || (root_by_password && facts.root_password == Some(true))
        || facts.other_administrators.unwrap_or(0) > 0
    {
        return None;
    }
    Some(if root_by_key {
        LOCKOUT_REASONS[0]
    } else if root_by_password {
        LOCKOUT_REASONS[1]
    } else {
        LOCKOUT_REASONS[2]
    })
}

pub fn service_argv(verb: &str, unit: &str) -> Result<Vec<String>> {
    if !matches!(verb, "start" | "stop") || !SSH_UNITS.contains(&unit) {
        return Err(invalid("unsupported SSH service action"));
    }
    Ok([SYSTEMCTL, verb, "--", unit].map(str::to_owned).to_vec())
}

pub fn port_label_argv(modify: bool, port: u16) -> Vec<String> {
    let mode = if modify { "-m" } else { "-a" };
    [SEMANAGE, "port", mode, "-t", "ssh_port_t", "-p", "tcp"]
        .map(str::to_owned)
        .into_iter()
        .chain([port.to_string()])
        .collect()
}

/// From `semanage port -l`: whether `ssh_port_t` already owns the TCP port, and whether any type
/// defines it (then the label is modified, not added).
pub fn selinux_port_label(listing: &str, port: u16) -> (bool, bool) {
    let port = port.to_string();
    let lists = |line: &str| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        fields.get(1) == Some(&"tcp") && fields[2..].concat().split(',').any(|p| p == port)
    };
    let owned = listing
        .lines()
        .any(|l| l.starts_with("ssh_port_t") && lists(l));
    let defined = listing.lines().any(lists);
    (owned, defined)
}

async fn answer_at(addr: SocketAddr) -> &'static str {
    let attempt = async {
        match tokio::net::TcpStream::connect(addr).await {
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => "refused",
            Err(_) => "silent",
            Ok(mut stream) => {
                let mut banner = [0u8; 8];
                match stream.read_exact(&mut banner).await {
                    Ok(_) if &banner == b"SSH-2.0-" => "banner",
                    _ => "silent",
                }
            }
        }
    };
    tokio::time::timeout(PROBE_TIMEOUT, attempt)
        .await
        .unwrap_or("silent")
}

/// Asks the daemon itself on loopback: a port answers with an SSH banner, refuses, or stays silent.
pub async fn probe(port: u16) -> &'static str {
    let v4 = answer_at(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await;
    if v4 == "banner" || answer_at(SocketAddr::from((Ipv6Addr::LOCALHOST, port))).await == "banner"
    {
        return "banner";
    }
    v4
}

fn selinux_enforcing() -> bool {
    std::fs::read_to_string("/sys/fs/selinux/enforce").is_ok_and(|v| v.trim() == "1")
}

/// The access facts a policy is checked against, whether the new port is free, and its SELinux
/// label where SELinux enforces. Body: `{port: number|null, passwordAuth, pubkeyAuth, rootLogin}`.
pub async fn prepare(
    executor: &LinuxHostExecutor,
    state_root: &Path,
    body: &Value,
) -> Result<Value> {
    let o = exact(body, &["port", "passwordAuth", "pubkeyAuth", "rootLogin"])?;
    let port = match &o["port"] {
        Value::Null => None,
        v => Some(port_of(v)?),
    };
    let (Some(password_auth), Some(pubkey_auth), Some(root_login)) = (
        o["passwordAuth"].as_bool(),
        o["pubkeyAuth"].as_bool(),
        o["rootLogin"].as_str(),
    ) else {
        return Err(invalid(
            "the SSH policy needs passwordAuth, pubkeyAuth and rootLogin",
        ));
    };
    let read = |p: &str| std::fs::read_to_string(p).ok();
    let keys = crate::root_ssh_keys::observe(&crate::root_ssh_keys::RootKeyPaths::for_state_root(
        state_root,
    ));
    let facts = AccessFacts {
        root_keys: (keys["state"] != "unavailable")
            .then(|| keys["items"].as_array().map(Vec::len))
            .flatten(),
        root_password: read("/etc/shadow").map(|s| root_password_usable(&s)),
        other_administrators: read("/etc/group")
            .zip(read("/etc/passwd"))
            .map(|(g, p)| other_administrators(&g, &p)),
    };
    let mut port_label = "not_needed";
    if let Some(port) = port
        && selinux_enforcing()
    {
        let listed = executor
            .run_command(&SSH_PORT_LIST.map(str::to_owned))
            .await?;
        if !listed.ok {
            return Err(xpanel_err_detail(
                ErrorCode::PreconditionFailed,
                "the SELinux port labels could not be read",
                &[
                    ("reason", json!("selinux_port_unread")),
                    ("stateChanged", json!(false)),
                ],
            ));
        }
        let (owned, defined) = selinux_port_label(&listed.stdout, port);
        if !owned
            && !executor
                .run_command(&port_label_argv(defined, port))
                .await?
                .ok
        {
            return Err(xpanel_err_detail(
                ErrorCode::PreconditionFailed,
                "SELinux refused the new SSH port",
                &[
                    ("reason", json!("selinux_port_refused")),
                    ("stateChanged", json!(false)),
                ],
            ));
        }
        port_label = "labeled";
    }
    let port_in_use = match (port, read("/proc/net/tcp")) {
        (Some(p), Some(tcp)) => {
            let tcp6 = read("/proc/net/tcp6").unwrap_or_default();
            Some(listening_ports(&[&tcp, &tcp6]).contains(&p))
        }
        _ => None,
    };
    Ok(json!({
        "access": {
            "rootKeys": facts.root_keys,
            "rootPassword": facts.root_password,
            "otherAdministrators": facts.other_administrators,
        },
        "portInUse": port_in_use,
        "portLabel": port_label,
        "lockout": lockout_reason(password_auth, pubkey_auth, root_login, facts),
    }))
}

/// Body `{port}`; answers `{answer: banner|refused|silent}`.
pub async fn probe_route(body: &Value) -> Result<Value> {
    let o = exact(body, &["port"])?;
    Ok(json!({ "answer": probe(port_of(&o["port"])?).await }))
}

/// Starts or stops sshd (and its socket where the OS activates it through one), then reports
/// what the unit and its port show. The unit stays enabled, so a stopped daemon returns at boot.
pub async fn service(
    executor: &LinuxHostExecutor,
    os: &SupportedOs,
    body: &Value,
) -> Result<Value> {
    let o = exact(body, &["action"])?;
    let verb = o["action"]
        .as_str()
        .filter(|a| matches!(*a, "start" | "stop"))
        .ok_or_else(|| invalid("action must be start or stop"))?;
    let profile = xpanel_os::profiles::profile_for_supported_os(os)?;
    let unit = crate::host_ops::ssh_unit();
    for target in profile.ssh_socket_unit.as_deref().into_iter().chain([unit]) {
        if !executor.run_command(&service_argv(verb, target)?).await?.ok {
            return Err(xpanel_err_detail(
                ErrorCode::ServiceUnavailable,
                format!("systemctl {verb} {target} failed"),
                &[
                    ("stateChanged", json!(true)),
                    ("verificationRequired", json!(true)),
                ],
            ));
        }
    }
    tokio::time::sleep(SETTLE).await;
    let shown = executor
        .run_command(&[SYSTEMCTL, "show", unit, "--property=ActiveState"].map(str::to_owned))
        .await?;
    let active = shown
        .ok
        .then(|| {
            shown
                .stdout
                .lines()
                .find_map(|l| l.strip_prefix("ActiveState="))
                .filter(|v| {
                    !v.is_empty()
                        && v.len() <= 32
                        && v.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
                })
                .map(str::to_owned)
        })
        .flatten();
    let effective = executor
        .run_command(&[SSHD, "-T", "-f", profile.paths.sshd_config.as_str()].map(str::to_owned))
        .await?;
    let port = effective
        .stdout
        .lines()
        .find_map(|l| l.strip_prefix("port "))
        .and_then(|p| p.trim().parse::<u16>().ok())
        .unwrap_or(22);
    let answer = probe(port).await;
    let verified = if verb == "stop" {
        active.as_deref() != Some("active") && answer == "refused"
    } else {
        answer == "banner"
    };
    Ok(json!({ "action": verb, "active": active, "answer": answer, "verified": verified }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listening_ports_reads_only_listen_sockets_of_both_tables() {
        let tcp = "  sl  local_address rem_address   st\n   0: 00000000:0016 00000000:0000 0A 0\n   1: 0100007F:1F90 0100007F:9C40 01 0\n";
        let tcp6 = "  sl  local_address rem_address   st\n   0: 00000000000000000000000000000000:08AE 00000000000000000000000000000000:0000 0A 0\n";
        assert_eq!(listening_ports(&[tcp, tcp6]), BTreeSet::from([22, 2222]));
        assert!(listening_ports(&["header only\n"]).is_empty());
    }

    #[test]
    fn access_facts_count_only_real_ways_in() {
        let group = "root:x:0:\nsudo:x:27:alice,root,bob,nobody\nwheel:x:10:alice\n";
        let passwd = "root:x:0:0::/root:/bin/bash\nalice:x:1000:1000::/home/alice:/bin/bash\nbob:x:1001:1001::/home/bob:/usr/sbin/nologin\nnobody:x:65534:65534::/:/opt/xpanel/bin/jailshell\n";
        assert_eq!(other_administrators(group, passwd), 1);
        assert_eq!(other_administrators("sudo:x:27:\n", passwd), 0);
        assert!(root_password_usable(
            "root:$6$salt$hash:19000:0:99999:7:::\n"
        ));
        assert!(!root_password_usable(
            "root:!:19000::::::\nalice:$6$x:1::::::\n"
        ));
        assert!(!root_password_usable("root:*:19000::::::\n"));
    }

    #[test]
    fn lockout_reason_refuses_a_policy_with_no_way_in() {
        let none = AccessFacts {
            root_keys: Some(0),
            root_password: Some(false),
            other_administrators: Some(0),
        };
        let unread = AccessFacts {
            root_keys: None,
            root_password: None,
            other_administrators: None,
        };
        assert_eq!(
            lockout_reason(false, true, "prohibit-password", none),
            Some("root_has_no_key")
        );
        assert_eq!(
            lockout_reason(false, true, "prohibit-password", unread),
            Some("root_has_no_key")
        );
        assert_eq!(
            lockout_reason(true, false, "yes", none),
            Some("root_has_no_password")
        );
        assert_eq!(
            lockout_reason(true, true, "no", none),
            Some("no_other_administrator")
        );
        let keyed = AccessFacts {
            root_keys: Some(1),
            ..none
        };
        assert_eq!(
            lockout_reason(false, true, "prohibit-password", keyed),
            None
        );
        // A root key does not help when root may not sign in with one.
        assert_eq!(
            lockout_reason(true, true, "no", keyed),
            Some("no_other_administrator")
        );
        let password = AccessFacts {
            root_password: Some(true),
            ..none
        };
        assert_eq!(lockout_reason(true, false, "yes", password), None);
        assert_eq!(
            lockout_reason(true, false, "prohibit-password", password),
            Some("no_other_administrator")
        );
        let admin = AccessFacts {
            other_administrators: Some(1),
            ..none
        };
        assert_eq!(lockout_reason(false, true, "no", admin), None);
    }

    #[test]
    fn service_and_label_argv_are_fixed() {
        assert_eq!(
            service_argv("stop", "ssh.socket").unwrap(),
            ["/usr/bin/systemctl", "stop", "--", "ssh.socket"]
        );
        assert_eq!(
            service_argv("start", "sshd.service").unwrap(),
            ["/usr/bin/systemctl", "start", "--", "sshd.service"]
        );
        assert!(service_argv("restart", "ssh.service").is_err());
        assert!(service_argv("stop", "nginx.service").is_err());
        assert_eq!(
            port_label_argv(false, 2222),
            [
                "/usr/sbin/semanage",
                "port",
                "-a",
                "-t",
                "ssh_port_t",
                "-p",
                "tcp",
                "2222"
            ]
        );
        assert_eq!(port_label_argv(true, 8080)[2], "-m");
        let listing = "ssh_port_t                     tcp      22, 2222\nhttp_cache_port_t              tcp      8080, 3128\nhttp_cache_port_t              udp      3130\n";
        assert_eq!(selinux_port_label(listing, 2222), (true, true));
        assert_eq!(selinux_port_label(listing, 8080), (false, true));
        assert_eq!(selinux_port_label(listing, 3130), (false, false));
        assert_eq!(selinux_port_label(listing, 4022), (false, false));
    }

    #[tokio::test]
    async fn probe_tells_a_banner_from_a_closed_port() {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((mut s, _)) = listener.accept().await {
                let _ =
                    tokio::io::AsyncWriteExt::write_all(&mut s, b"SSH-2.0-OpenSSH_9.6\r\n").await;
            }
        });
        assert_eq!(probe(port).await, "banner");
        // A port bound without listening stays reserved, so no parallel test can take it, and a
        // connection to it is refused.
        let closed = tokio::net::TcpSocket::new_v4().unwrap();
        closed
            .bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .unwrap();
        let reserved = closed.local_addr().unwrap();
        assert_eq!(answer_at(reserved).await, "refused");
        assert!(probe_route(&json!({ "port": 0 })).await.is_err());
        assert!(probe_route(&json!({ "port": 22, "x": 1 })).await.is_err());
    }
}
