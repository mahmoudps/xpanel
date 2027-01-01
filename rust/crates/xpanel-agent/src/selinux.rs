//! SELinux port labels: where SELinux enforces, a daemon binds only the ports its type owns.

use std::path::Path;

use xpanel_core::Result;

use crate::error::host_gated;
use crate::executor::{HostAction, LinuxHostExecutor};

const RESTORECON: &str = "/usr/sbin/restorecon";
pub const ENFORCE: &str = "/sys/fs/selinux/enforce";
const SEMANAGE: &str = "/usr/sbin/semanage";
pub const PORT_LIST: [&str; 3] = [SEMANAGE, "port", "-l"];

/// From the content of [`ENFORCE`]; a host without SELinux has no such file.
pub fn enforces(content: Option<&str>) -> bool {
    content.is_some_and(|v| v.trim() == "1")
}

/// The command that gives TCP `port` to `kind`, from the [`PORT_LIST`] answer: another type's label
/// is modified, not added. `None` when `kind` already owns the port.
pub fn label_argv(listing: &str, kind: &str, port: u16) -> Option<Vec<String>> {
    let port = port.to_string();
    let lists = |line: &str| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        fields.get(1) == Some(&"tcp")
            && fields[2..]
                .concat()
                .split(',')
                .any(|p| match p.split_once('-') {
                    Some((from, to)) => in_range(&port, from, to),
                    None => p == port,
                })
    };
    let owner = |l: &&str| l.split_whitespace().next() == Some(kind);
    if listing.lines().filter(owner).any(lists) {
        return None;
    }
    // A range such as `unreserved_port_t 1024-32767` does not stop a port of its own inside it.
    let single = |line: &str| {
        line.split_whitespace().nth(1) == Some("tcp")
            && line
                .split_whitespace()
                .skip(2)
                .any(|p| p.trim_end_matches(',') == port)
    };
    let mode = if listing.lines().any(single) {
        "-m"
    } else {
        "-a"
    };
    let argv = [SEMANAGE, "port", mode, "-t", kind, "-p", "tcp", &port];
    Some(argv.map(str::to_owned).to_vec())
}

const SEMODULE: &str = "/usr/sbin/semodule";
/// The module that lets Postfix ask the two services beside it in its queue folder. It is
/// loaded by the agent, since an update does not run the installer again.
const MAIL_SOCKETS: &str = "/etc/xpanel/xpanel_mail_sockets.cil";

fn mail_sockets() -> String {
    let mut out =
        "; Managed by xPanel: Postfix asks the agent and the footers' service.\n".to_owned();
    for program in ["postfix_smtp_t", "postfix_smtpd_t", "postfix_cleanup_t"] {
        out += &format!(
            "(allow {program} postfix_spool_t (dir (search getattr)))\n\
             (allow {program} postfix_spool_t (sock_file (write getattr)))\n\
             (allow {program} unconfined_service_t (unix_stream_socket (connectto)))\n\
             (allow {program} init_t (unix_stream_socket (connectto)))\n"
        );
    }
    // systemd makes the two sockets there.
    out += "(allow init_t postfix_spool_t (dir (search getattr open read write add_name remove_name)))\n\
            (allow init_t postfix_spool_t (sock_file (create getattr setattr unlink write)))\n";
    out
}

/// Loads [`MAIL_SOCKETS`] where SELinux labels files, once for each wording of it. Written only
/// after it is loaded, so a refusal is tried again.
pub(crate) async fn allow_mail_sockets(executor: &LinuxHostExecutor) -> Result<()> {
    let module = mail_sockets();
    let loaded = || std::fs::read_to_string(MAIL_SOCKETS).is_ok_and(|known| known == module);
    if !Path::new(SEMODULE).exists() || !Path::new(ENFORCE).exists() || loaded() {
        return Ok(());
    }
    let unwritten = |e: std::io::Error| {
        host_gated(format!(
            "the SELinux module of the mail sockets was not written: {e}"
        ))
    };
    // semodule names the module after its file.
    let fresh = MAIL_SOCKETS.replace("/etc/xpanel/", "/run/");
    std::fs::write(&fresh, &module).map_err(unwritten)?;
    let argv = [SEMODULE, "-i", &fresh].map(str::to_owned).to_vec();
    let load = HostAction::Exec {
        argv,
        run_as_user: None,
    };
    executor.run_action(&load).await?;
    std::fs::write(MAIL_SOCKETS, &module).map_err(unwritten)?;
    std::fs::remove_file(&fresh).map_err(unwritten)
}

/// Gives a restored home the types Apache and PHP may read
/// (docs/decisions/2026-11-07-el-account-home-contexts.md), where SELinux labels files.
pub(crate) async fn relabel_home(executor: &LinuxHostExecutor, user: &str, home: &str) {
    // The home may hold a folder of root, which the account cannot relabel: that alone ends the
    // command with an error after every other file has its type.
    let _ = relabel(executor, user, home).await;
}

/// As the account: a root walk of a tenant-writable tree could follow a swapped symlink out of it.
pub(crate) async fn relabel(executor: &LinuxHostExecutor, user: &str, path: &str) -> Result<()> {
    if !Path::new(RESTORECON).exists() || !Path::new(ENFORCE).exists() {
        return Ok(());
    }
    executor
        .run_action(&HostAction::Exec {
            argv: relabel_argv(path),
            run_as_user: Some(user.to_owned()),
        })
        .await
}

pub(crate) fn relabel_argv(path: &str) -> Vec<String> {
    [RESTORECON, "-RF", "--", path].map(str::to_owned).to_vec()
}

fn in_range(port: &str, from: &str, to: &str) -> bool {
    let n = |s: &str| s.parse::<u16>().ok();
    matches!((n(port), n(from), n(to)), (Some(p), Some(a), Some(b)) if (a..=b).contains(&p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_port_is_added_modified_or_already_owned() {
        let listing = "SELinux Port Type              Proto    Port Number\n\n\
            http_cache_port_t              tcp      8080, 3128, 10001-10010\n\
            http_cache_port_t              udp      3130\n\
            http_port_t                    tcp      80, 443, 2083\n\
            ssh_port_t                     tcp      22, 2222\n\
            unreserved_port_t              tcp      61001-65535, 1024-32767\n";
        let mode = |kind, port| label_argv(listing, kind, port).map(|a| a[2].clone());
        assert_eq!(mode("ssh_port_t", 2222), None);
        assert_eq!(mode("http_port_t", 2083), None);
        assert_eq!(mode("http_cache_port_t", 10005), None);
        assert_eq!(mode("http_port_t", 8080).as_deref(), Some("-m"));
        assert_eq!(mode("http_port_t", 3130).as_deref(), Some("-a"));
        assert_eq!(
            label_argv(listing, "http_port_t", 2097).unwrap(),
            [
                "/usr/sbin/semanage",
                "port",
                "-a",
                "-t",
                "http_port_t",
                "-p",
                "tcp",
                "2097"
            ]
        );
        assert!(enforces(Some("1")) && !enforces(Some("0\n")) && !enforces(None));
    }

    #[test]
    fn systemd_may_make_the_sockets_beside_postfix() {
        let module = mail_sockets();
        assert!(module.contains("(allow init_t postfix_spool_t (sock_file (create "));
        assert_eq!(module.matches('(').count(), module.matches(')').count());
    }
}
