//! The private view of an account's SSH login shell. Service, cron, terminal and application units
//! get theirs from systemd, always; a login shell starts under sshd, so an unprivileged shell
//! cannot build one. jailshell enters this root script through one sudo rule, and the script drops
//! every privilege before it starts the shell again
//! (`docs/decisions/2026-11-07-ssh-firewall-isolation.md`).

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::validation::validate_username;
use xpanel_core::{Account, AccountStatus, ErrorCode, Result, ShellAccess};
use xpanel_os::web_backend::SITE_SENDMAIL;

use crate::dns_host::HostRun;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::ConfigTestSpec;
use crate::reconciler::RenderedConfigFile;
use crate::state_store::read_json_if_exists;

pub const STATE_KEY: &str = "isolation-policy";
pub const JAIL_SHELL: &str = "/opt/xpanel/bin/jailshell";
const ENTER: &str = "/usr/local/sbin/xpanel-jail-enter";
const SUDOERS: &str = "/etc/sudoers.d/xpanel-shell-jail";

/// A sudo and the checker of its rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sudo {
    run: &'static str,
    check: &'static str,
}

const SUDO: Sudo = Sudo {
    run: "/usr/bin/sudo",
    check: "/usr/sbin/visudo",
};
/// Ubuntu 26.04 makes `sudo` a rewrite that lacks `closefrom` and most settings of this rule, and
/// keeps the original under these names.
const SUDO_WS: Sudo = Sudo {
    run: "/usr/bin/sudo.ws",
    check: "/usr/sbin/visudo.ws",
};

/// The sudo this rule is written for: the original where a server names it apart.
pub fn sudo(exists: impl Fn(&str) -> bool) -> Sudo {
    if exists(SUDO_WS.run) && exists(SUDO_WS.check) {
        SUDO_WS
    } else {
        SUDO
    }
}
/// The SFTP server of OpenSSH on Debian and Ubuntu, and on Enterprise Linux.
const SFTP_SERVERS: [&str; 2] = [
    "/usr/lib/openssh/sftp-server",
    "/usr/libexec/openssh/sftp-server",
];
/// World-readable paths that describe the host or other accounts. `/opt/xpanel/bin` stays: it
/// holds the shell.
const HIDDEN_PATHS: [&str; 5] = [
    "/etc/xpanel",
    "/var/lib/xpanel",
    "/var/log",
    "/var/mail",
    "/var/spool",
];
const MAX_EXCEPTIONS: usize = 200;
const SENDMAIL: &str = "/usr/sbin/sendmail";
const POSTFIX: &str = "/usr/sbin/postfix";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Exception {
    pub username: String,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Policy {
    pub private_tmp: bool,
    pub hidden_homes: bool,
    pub system_view: bool,
    #[serde(default)]
    pub exceptions: Vec<Exception>,
}

impl Policy {
    fn active(&self) -> bool {
        self.private_tmp || self.hidden_homes || self.system_view
    }

    fn exempts(&self, username: &str) -> bool {
        self.exceptions.iter().any(|e| e.username == username)
    }
}

pub fn read(root: &Path) -> Result<Policy> {
    let rel = xpanel_state::paths::server_file(&format!("security-tools/{STATE_KEY}.json"));
    Ok(read_json_if_exists(&root.join(rel))?.unwrap_or_default())
}

/// A whole policy: the three switches, and the accounts whose login shell keeps the host's view,
/// each with an optional note.
pub fn parse(value: &Value) -> Result<Policy> {
    let refused = |why: &str| {
        xpanel_err_detail(
            ErrorCode::Validation,
            why,
            &[("stateChanged", json!(false))],
        )
    };
    let mut policy: Policy = serde_json::from_value(value.clone()).map_err(|_| {
        refused("policy must hold privateTmp, hiddenHomes and systemView, and exceptions of { username, reason }")
    })?;
    if policy.exceptions.len() > MAX_EXCEPTIONS {
        return Err(refused("too many exceptions"));
    }
    let mut seen = BTreeSet::new();
    for e in &mut policy.exceptions {
        e.username = validate_username(&e.username)?;
        e.reason = e.reason.trim().to_owned();
        if e.reason.len() > 200 || e.reason.chars().any(char::is_control) {
            return Err(refused(
                "a note on an exception is one line of at most 200 characters",
            ));
        }
        if !seen.insert(e.username.clone()) {
            return Err(refused("an account can be listed once"));
        }
    }
    Ok(policy)
}

fn tmpfs(path: &str, mode: &str, size: &str) -> String {
    format!("mount -t tmpfs -o mode={mode},size={size},nosuid,nodev tmpfs {path}")
}

/// Back to the account with no way up: every capability dropped and no new privileges.
const DROP: &str = "setpriv --reuid=\"$uid\" --regid=\"$gid\" --init-groups --inh-caps=-all --bounding-set=-all --no-new-privs -- /usr/bin/env -i HOME=\"$home\" USER=\"$user\" LOGNAME=\"$user\" TERM=\"${TERM:-dumb}\" XPANEL_JAIL_ARGV=3";

fn inside_namespace(policy: &Policy, bases: &[String]) -> Vec<String> {
    let mut l = vec![
        "set -eu".to_owned(),
        "uid=$1 gid=$2 user=$3 home=$4".to_owned(),
    ];
    if policy.hidden_homes {
        l.push("keep=$(mktemp -d /run/xpanel-jail.XXXXXX)".into());
        l.push("mount --bind \"$home\" \"$keep\"".into());
        l.extend(
            bases
                .iter()
                .map(|b| format!("[ ! -d {b} ] || {}", tmpfs(b, "0755", "1m"))),
        );
        l.push("mkdir -p \"$home\"".into());
        l.push("mount --move \"$keep\" \"$home\"".into());
        l.push("rmdir \"$keep\"".into());
    }
    if policy.private_tmp {
        l.push(tmpfs("/tmp", "1777", "256m"));
        l.push(tmpfs("/var/tmp", "1777", "64m"));
    }
    if policy.system_view {
        l.push("mount -t proc -o hidepid=2,nosuid,nodev,noexec proc /proc".into());
        l.extend(
            HIDDEN_PATHS
                .iter()
                .map(|p| format!("[ ! -d {p} ] || {}", tmpfs(p, "0755", "1m"))),
        );
        l.push("view=$(mktemp -d /run/xpanel-jail.XXXXXX)".into());
        l.push(tmpfs("\"$view\"", "0755", "1m"));
        for db in ["passwd", "group"] {
            l.push(format!("getent {db} root \"$user\" > \"$view/{db}\""));
        }
        // jailshell runs sudo under umask 0027: without this the account cannot read its own name.
        l.push("chmod 0644 \"$view/passwd\" \"$view/group\"".into());
        for db in ["passwd", "group"] {
            l.push(format!("mount --bind \"$view/{db}\" /etc/{db}"));
        }
        l.push("umount -l \"$view\"".into());
        l.push("rmdir \"$view\"".into());
    }
    // The shell may gain no privileges, which Postfix's sendmail needs.
    l.push(format!(
        "[ ! -x {SITE_SENDMAIL} ] || [ ! -x {POSTFIX} ] || mount --bind {SITE_SENDMAIL} {SENDMAIL} || :"
    ));
    l.push(format!("exec {DROP} {JAIL_SHELL}"));
    l
}

fn enter_script(policy: &Policy, bases: &[String]) -> String {
    let mut l: Vec<String> = [
        "#!/bin/sh",
        "# Generated by xPanel: the view of an account login shell. Runs as root through one sudo rule.",
        "set -eu",
        "PATH=/usr/sbin:/usr/bin:/sbin:/bin",
        "uid=${SUDO_UID:-}",
        "case \"$uid\" in ''|*[!0-9]*) echo \"xPanel shell jail: not started through sudo\" >&2; exit 1 ;; esac",
        "if [ \"$uid\" -lt 20000 ] || [ \"$uid\" -gt 60000 ]; then",
        "  echo \"xPanel shell jail: account UID must be in 20000..60000\" >&2",
        "  exit 1",
        "fi",
        "entry=$(getent passwd \"$uid\")",
        "user=$(printf '%s' \"$entry\" | cut -d: -f1)",
        "gid=$(printf '%s' \"$entry\" | cut -d: -f4)",
        "home=$(printf '%s' \"$entry\" | cut -d: -f6)",
        "case \"$home\" in /home/*|/home[0-9]*/*) ;; *) echo \"xPanel shell jail: invalid home\" >&2; exit 1 ;; esac",
    ]
    .map(str::to_owned)
    .to_vec();
    if !policy.exceptions.is_empty() {
        let names: Vec<&str> = policy
            .exceptions
            .iter()
            .map(|e| e.username.as_str())
            .collect();
        l.push(format!("case \"$user\" in {})", names.join("|")));
        l.push(format!("  exec {DROP} {JAIL_SHELL} ;;"));
        l.push("esac".into());
    }
    let own = if policy.system_view {
        // Linux before 5.8 has one proc for each PID namespace and refuses it twice on /proc.
        // There the login gets a namespace of its own, whose programs end with it.
        l.push("own=; unshare --mount --propagation private -- mount -t proc proc /proc 2>/dev/null || own='--pid --kill-child'".into());
        "$own "
    } else {
        ""
    };
    l.push(format!(
        "exec unshare --mount {own}--propagation private -- /bin/sh -c '"
    ));
    l.extend(inside_namespace(policy, bases));
    l.push("' xpanel-jail \"$uid\" \"$gid\" \"$user\" \"$home\"".into());
    l.join("\n") + "\n"
}

/// The rule refuses every argument, so root reads nothing the account chose: `SUDO_UID` picks the
/// account, and descriptor 3 (`closefrom=4`) carries a command past the privilege drop.
fn sudoers() -> String {
    format!(
        "# Generated by xPanel. An account enters the view of its login shell through this one command.\n\
         Defaults!{ENTER} !requiretty, !use_pty, !pam_session, !pam_setcred, !syslog, closefrom=4\n\
         ALL ALL=(root) NOPASSWD: {ENTER} \"\"\n"
    )
}

/// The login shell of every account. It enters the jail only while a switch is on; a caller that
/// already has a sandbox (the browser terminal, or the jail on its way back) cannot use sudo.
fn jailshell(jailed: bool, sudo: Sudo) -> String {
    let sudo = sudo.run;
    let [debian, rhel] = SFTP_SERVERS;
    let enter = if jailed {
        format!(
            "if [ \"${{XPANEL_JAIL_ARGV:-}}\" = 3 ] && [ -e /proc/self/fd/3 ]; then\n  \
               exec /bin/bash --norc --noprofile -c 'unset XPANEL_JAIL_ARGV; mapfile -d \"\" -t argv <&3; exec 3<&-; exec \"$0\" \"${{argv[@]}}\"' {JAIL_SHELL}\n\
             fi\n\
             unset XPANEL_JAIL_ARGV\n\
             if ! grep -q '^NoNewPrivs:[[:space:]]*1' /proc/self/status; then\n  \
               [ \"$#\" -gt 0 ] || exec {sudo} -n {ENTER}\n  \
               exec 4<&0\n  \
               printf '%s\\0' \"$@\" | {{ exec 3<&0 0<&4 4<&-; exec {sudo} -n {ENTER}; }}\n  \
               exit 0\n\
             fi\n"
        )
    } else {
        String::new()
    };
    format!(
        "#!/bin/sh\n\
         # Generated by xPanel: isolated jailed shell wrapper for account logins.\n\
         set -eu\n\
         umask 0027\n\
         if [ \"$(id -u)\" -lt 20000 ] || [ \"$(id -u)\" -gt 60000 ]; then\n  \
           echo \"xPanel jailshell: account UID must be in 20000..60000\" >&2\n  \
           exit 1\n\
         fi\n\
         case \"${{HOME:-}}\" in\n  \
           /home/*|/home[0-9]*/*) ;;\n  \
           *) echo \"xPanel jailshell: invalid HOME\" >&2; exit 1 ;;\n\
         esac\n\
         if [ -L \"$HOME\" ]; then\n  \
           echo \"xPanel jailshell: account root is a symlink; refusing login\" >&2\n  \
           exit 1\n\
         fi\n\
         {enter}\
         export TMPDIR=\"$HOME/tmp\"\n\
         export TMP=\"$HOME/tmp\"\n\
         export TEMP=\"$HOME/tmp\"\n\
         export PATH=\"/usr/local/bin:/usr/bin:/bin\"\n\
         cd \"$HOME\"\n\
         # sshd starts SFTP by its path, which the restricted shell refuses.\n\
         if [ \"$#\" -eq 2 ] && [ \"$1\" = -c ]; then\n  \
           case \"$2\" in\n    \
             {debian}|\"{debian} \"*|{rhel}|\"{rhel} \"*) set -f; exec $2 ;;\n  \
           esac\n\
         fi\n\
         exec /bin/bash --norc --noprofile --restricted \"$@\"\n"
    )
}

/// The folders that hold account homes; `/home` always is one.
pub fn home_bases<'a>(accounts: impl Iterator<Item = &'a Account>) -> BTreeSet<String> {
    accounts
        .filter_map(|a| Path::new(&a.home).parent()?.to_str())
        .filter(|p| p.starts_with('/'))
        .chain(["/home"])
        .map(str::to_owned)
        .collect()
}

/// The login shell, and while a switch is on the entry script and its sudo rule.
pub fn render(
    policy: &Policy,
    home_bases: &BTreeSet<String>,
    sudo: Sudo,
) -> Result<(Vec<RenderedConfigFile>, Vec<ConfigTestSpec>)> {
    let file = |path: &str, content: String, mode: u32| RenderedConfigFile {
        path: path.into(),
        content,
        mode,
        owner: "root".into(),
        group: "root".into(),
    };
    let mut files = vec![file(JAIL_SHELL, jailshell(policy.active(), sudo), 0o755)];
    if !policy.active() {
        return Ok((files, Vec::new()));
    }
    let bases: Vec<String> = home_bases.iter().cloned().collect();
    if let Some(base) = bases.iter().find(|b| {
        b.strip_prefix("/home")
            .is_none_or(|n| n.len() > 2 || !n.bytes().all(|c| c.is_ascii_digit()))
    }) {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("a shell jail hides only /home folders, not {base}"),
        ));
    }
    files.push(file(ENTER, enter_script(policy, &bases), 0o750));
    files.push(file(SUDOERS, sudoers(), 0o440));
    Ok((
        files,
        vec![ConfigTestSpec {
            name: "sudoers".into(),
            argv: vec![sudo.check.into(), "-cf".into(), SUDOERS.into()],
            inputs: Vec::new(),
        }],
    ))
}

/// The jail needs sudo: without it every account login would fail.
pub fn require_host(policy: &Policy, exists: impl Fn(&str) -> bool) -> Result<()> {
    let sudo = sudo(&exists);
    if policy.active() && !(exists(sudo.run) && exists(sudo.check)) {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "login shells enter their own view through sudo, and this server has no sudo",
            &[
                ("reason", json!("sudo_not_installed")),
                ("stateChanged", json!(false)),
            ],
        ));
    }
    Ok(())
}

/// `applied` only while the files on the host are the ones this policy renders.
pub fn application(
    policy: &Policy,
    home_bases: &BTreeSet<String>,
    sudo: Sudo,
    read: impl Fn(&str) -> Option<String>,
) -> &'static str {
    let Ok((files, _)) = render(policy, home_bases, sudo) else {
        return "drift";
    };
    let current = files
        .iter()
        .all(|f| read(&f.path).as_deref() == Some(f.content.as_str()));
    match (current, policy.active()) {
        (true, true) => "applied",
        (true, false) if read(ENTER).is_none() && read(SUDOERS).is_none() => "off",
        _ => "drift",
    }
}

async fn as_account(host: &impl HostRun, account: &Account, command: &str) -> Option<String> {
    let argv = [
        "/usr/sbin/runuser",
        "-u",
        &account.username,
        "--",
        "/usr/bin/env",
        "-i",
        &format!("HOME={}", account.home),
        JAIL_SHELL,
        "-c",
        command,
    ]
    .map(str::to_owned)
    .to_vec();
    let out = host.run(argv).await;
    out.ok.then_some(out.stdout)
}

/// What a login of the account sees, read through its own login shell.
pub async fn verify(
    host: &impl HostRun,
    policy: &Policy,
    account: &Account,
    others: &[Account],
) -> Vec<Value> {
    let user = account.username.as_str();
    if account.shell != ShellAccess::Jailed || account.status != AccountStatus::Active {
        return vec![check(
            "login-shell",
            "unavailable",
            "an SSH login",
            "this account has no login shell",
        )];
    }
    if as_account(host, account, "id -un").await.is_none() {
        return vec![check(
            "login-shell",
            "drift",
            "answers as the account",
            "the login shell did not start",
        )];
    }
    let held = |on: bool| on && !policy.exempts(user);
    let mut checks = Vec::new();

    // A denied listing shows nothing, as an empty one does.
    let homes = as_account(host, account, "ls -A /home")
        .await
        .unwrap_or_default();
    let foreign = homes
        .split_whitespace()
        .filter(|name| *name != user)
        .count();
    let hidden = held(policy.hidden_homes);
    checks.push(check(
        "login-home-list",
        if hidden && foreign > 0 { "drift" } else { "ok" },
        if hidden {
            "no other account"
        } else {
            "not restricted"
        },
        &match foreign {
            0 => "no other account".to_owned(),
            n => format!("{n} other"),
        },
    ));

    if let Some(other) = others
        .iter()
        .find(|o| o.username != user && o.status == AccountStatus::Active)
    {
        // Denied whatever the switches say: the mode of the other home already refuses it.
        let readable = as_account(host, account, &format!("ls -A {}", other.home))
            .await
            .is_some();
        checks.push(check(
            "login-other-home",
            if readable { "drift" } else { "ok" },
            "denied",
            if readable { "readable" } else { "denied" },
        ));
    }

    if held(policy.private_tmp) {
        let tmp = as_account(host, account, "ls -A /tmp").await;
        let empty = tmp.is_some_and(|t| t.trim().is_empty());
        checks.push(check(
            "login-private-tmp",
            if empty { "ok" } else { "drift" },
            "empty",
            if empty { "empty" } else { "shared" },
        ));
    }
    if held(policy.system_view) {
        let entries = as_account(host, account, "cat /etc/passwd")
            .await
            .unwrap_or_default()
            .lines()
            .count();
        checks.push(check(
            "login-system-view",
            if (1..=2).contains(&entries) {
                "ok"
            } else {
                "drift"
            },
            "root and the account only",
            &format!("{entries} users"),
        ));
    }
    checks
}

fn check(id: &str, state: &str, expected: &str, observed: &str) -> Value {
    json!({ "id": id, "state": state, "expected": expected, "observed": observed })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::CommandResult;
    use std::process::{Command, Stdio};

    fn bases() -> BTreeSet<String> {
        BTreeSet::from(["/home".to_owned(), "/home2".to_owned()])
    }

    fn policy(private_tmp: bool, hidden_homes: bool, system_view: bool) -> Policy {
        Policy {
            private_tmp,
            hidden_homes,
            system_view,
            exceptions: vec![],
        }
    }

    fn content(files: &[RenderedConfigFile], path: &str) -> String {
        files
            .iter()
            .find(|f| f.path == path)
            .map(|f| f.content.clone())
            .unwrap_or_default()
    }

    fn parses(text: &str) -> bool {
        let dir = crate::test_dir::TestDir::new("xpanel-jail");
        let file = dir.join("s.sh");
        std::fs::write(&file, text).unwrap();
        Command::new("/bin/sh")
            .arg("-n")
            .arg(&file)
            .status()
            .unwrap()
            .success()
    }

    #[test]
    fn no_switch_means_no_rule_and_an_unchanged_login_shell() {
        let (files, tests) = render(&Policy::default(), &bases(), SUDO).unwrap();
        assert_eq!(files.len(), 1);
        assert!(tests.is_empty());
        assert!(!files[0].content.contains("sudo"));
        assert!(parses(&files[0].content));
    }

    #[test]
    fn the_jail_is_one_argument_free_rule_and_drops_every_privilege() {
        let (files, tests) = render(&policy(true, true, true), &bases(), SUDO).unwrap();
        assert_eq!(tests[0].argv, [SUDO.check, "-cf", SUDOERS]);
        let rule = content(&files, SUDOERS);
        assert!(rule.ends_with("NOPASSWD: /usr/local/sbin/xpanel-jail-enter \"\"\n"));
        let script = content(&files, ENTER);
        assert!(parses(&script), "{script}");
        assert!(script.contains("--bounding-set=-all --no-new-privs"));
        assert!(script.contains("[ \"$uid\" -lt 20000 ]"));
        assert!(!script.contains("\"$@\""));
        // The namespaced body is one single-quoted argument: a quote inside would end it.
        let body = script
            .split_once("/bin/sh -c '")
            .and_then(|(_, rest)| rest.rsplit_once("' xpanel-jail"))
            .unwrap()
            .0;
        assert!(!body.contains('\''));
        for part in [
            "tmpfs /tmp",
            "tmpfs /home2",
            "hidepid=2",
            "tmpfs /etc/xpanel",
            "chmod 0644 \"$view/passwd\" \"$view/group\"",
            "[ ! -x /usr/sbin/postfix ] || mount --bind /opt/xpanel/current/rust/bin/xpanel-sendmail /usr/sbin/sendmail || :",
        ] {
            assert!(body.contains(part), "{part}");
        }
        let shell = content(&files, JAIL_SHELL);
        assert!(parses(&shell), "{shell}");
        assert!(shell.contains("exec /usr/bin/sudo -n /usr/local/sbin/xpanel-jail-enter\n"));
    }

    #[test]
    fn a_server_that_names_the_original_sudo_apart_uses_it_with_its_own_checker() {
        let on = policy(true, true, true);
        let host = |paths: &'static [&'static str]| move |p: &str| paths.contains(&p);
        let both = host(&[SUDO.run, SUDO.check, SUDO_WS.run, SUDO_WS.check]);
        let picked = sudo(both);
        assert_eq!(picked, SUDO_WS);
        assert!(require_host(&on, both).is_ok());
        let (files, tests) = render(&on, &bases(), picked).unwrap();
        assert_eq!(tests[0].argv, [SUDO_WS.check, "-cf", SUDOERS]);
        let shell = content(&files, JAIL_SHELL);
        assert_eq!(shell.matches("exec /usr/bin/sudo.ws -n ").count(), 2);
        assert!(!shell.contains("/usr/bin/sudo "));
        // Half a pair is not one: a rule is never checked by another program than the one that runs.
        for part in [SUDO_WS.run, SUDO_WS.check] {
            let half = |p: &str| [SUDO.run, SUDO.check, part].contains(&p);
            assert_eq!(sudo(half), SUDO);
            assert!(require_host(&on, half).is_ok());
        }
    }

    /// sshd runs the subsystem as `<login shell> -c <path and options>`; the shell itself runs here,
    /// with the test's own user, home and server in place of an account's.
    #[test]
    fn sftp_starts_from_the_login_shell_and_nothing_else_gets_a_path() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::test_dir::TestDir::new("xpanel-jail");
        let program = |name: &str, text: &str| {
            let path = dir.join(name);
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path.to_string_lossy().into_owned()
        };
        let server = program(
            "sftp-server",
            "#!/bin/sh\necho \"sftp $# $PWD $(umask)\"; cat\n",
        );
        let home = dir.to_string_lossy().into_owned();
        for jailed in [false, true] {
            for path in SFTP_SERVERS {
                let text = jailshell(jailed, SUDO)
                    .replace("-lt 20000", "-lt 0")
                    .replace("-gt 60000", "-lt 0")
                    // A login on its way back from the entry script, or a caller with a sandbox.
                    .replace("if ! grep -q", "if false && grep -q")
                    .replace("/home/*", &format!("{home}*"))
                    .replace(path, &server);
                let shell = program("jailshell", &text);
                let run = |command: &str| {
                    let out = Command::new("/bin/sh")
                        .args([&shell, "-c", command])
                        .env_clear()
                        .env("HOME", &home)
                        .stdin(std::fs::File::open(dir.join("in")).unwrap())
                        .output()
                        .unwrap();
                    String::from_utf8_lossy(&out.stdout).into_owned()
                };
                std::fs::write(dir.join("in"), "bytes").unwrap();
                assert_eq!(run(&server), format!("sftp 0 {home} 0027\nbytes"));
                let logged = run(&format!("{server} -l INFO"));
                assert_eq!(logged, format!("sftp 2 {home} 0027\nbytes"));
                assert_eq!(run("echo $((40 + 2))"), "42\n");
                for refused in [
                    "/bin/echo out",
                    &format!("{server}x"),
                    &format!("true; {server}"),
                ] {
                    assert_eq!(run(refused), "", "{refused}");
                }
            }
        }
    }

    /// Linux before 5.8 has one proc for each PID namespace and refuses it twice on `/proc`.
    #[test]
    fn a_kernel_that_refuses_a_second_proc_gives_the_login_a_pid_namespace() {
        let script = content(
            &render(&policy(false, false, true), &bases(), SUDO)
                .unwrap()
                .0,
            ENTER,
        );
        assert!(parses(&script), "{script}");
        let line = |start: &str| script.lines().position(|l| l.starts_with(start));
        let probe = line("own=; unshare --mount --propagation private -- mount -t proc proc /proc");
        let enter = line("exec unshare --mount $own --propagation private -- /bin/sh -c '");
        assert!(probe.is_some() && probe < enter, "{script}");
        assert!(script.contains(" || own='--pid --kill-child'\n"));
        let script = content(
            &render(&policy(true, true, false), &bases(), SUDO)
                .unwrap()
                .0,
            ENTER,
        );
        assert!(script.contains("exec unshare --mount --propagation private -- "));
        assert!(!script.contains("$own") && !script.contains("--pid"));
    }

    #[test]
    fn each_switch_mounts_only_its_own_part_and_an_exception_keeps_the_host_view() {
        let mut only_tmp = policy(true, false, false);
        let script = content(&render(&only_tmp, &bases(), SUDO).unwrap().0, ENTER);
        assert!(script.contains("tmpfs /tmp") && !script.contains("mount --move"));
        assert!(!script.contains("hidepid"));
        only_tmp.exceptions.push(Exception {
            username: "alice".into(),
            reason: "deploy".into(),
        });
        let script = content(&render(&only_tmp, &bases(), SUDO).unwrap().0, ENTER);
        assert!(script.contains("case \"$user\" in alice)"));
        assert!(
            render(&only_tmp, &BTreeSet::from(["/srv".to_owned()]), SUDO).is_err(),
            "only /home folders are hidden"
        );
    }

    #[test]
    fn a_command_crosses_on_descriptor_three_byte_for_byte() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::test_dir::TestDir::new("xpanel-jail");
        let shell = dir.join("shell");
        std::fs::write(
            &shell,
            "#!/bin/bash\nfor item in \"$@\"; do printf '[%s]' \"$item\"; done\nprintf '%s' \"${XPANEL_JAIL_ARGV:-unset}\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        let argv = dir.join("argv");
        std::fs::write(&argv, b"-c\0a b; c\n\0\0").unwrap();
        let text = jailshell(true, SUDO);
        let line = text.lines().find(|l| l.contains("mapfile")).unwrap();
        let body = line
            .split_once("-c '")
            .unwrap()
            .1
            .split_once("' /opt")
            .unwrap()
            .0;
        let out = Command::new("/bin/bash")
            .args([
                "--norc",
                "--noprofile",
                "-c",
                "exec 3<\"$1\"; exec /bin/bash --norc --noprofile -c \"$2\" \"$3\"",
                "run",
            ])
            .arg(&argv)
            .arg(body)
            .arg(&shell)
            .env("XPANEL_JAIL_ARGV", "3")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "[-c][a b; c\n][]unset"
        );
    }

    #[test]
    fn a_policy_names_every_switch_and_an_exception_needs_no_reason() {
        let ok = parse(&json!({
            "privateTmp": true, "hiddenHomes": false, "systemView": false,
            "exceptions": [{ "username": "alice", "reason": " deploy " }]
        }))
        .unwrap();
        assert_eq!(ok.exceptions[0].reason, "deploy");
        let plain = json!({ "privateTmp": true, "hiddenHomes": true, "systemView": true, "exceptions": [{ "username": "alice" }] });
        assert_eq!(parse(&plain).unwrap().exceptions[0].reason, "");
        for bad in [
            json!({ "privateTmp": true }),
            json!({ "privateTmp": true, "hiddenHomes": true, "systemView": true, "exceptions": [{ "username": "alice", "reason": "a\nb" }] }),
            json!({ "privateTmp": true, "hiddenHomes": true, "systemView": true, "exceptions": [{ "username": "a b", "reason": "x" }] }),
            json!({ "privateTmp": true, "hiddenHomes": true, "systemView": true, "extra": 1 }),
        ] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_applied_state_is_the_files_on_the_host() {
        let on = policy(true, true, false);
        let (files, _) = render(&on, &bases(), SUDO).unwrap();
        let disk = |path: &str| {
            files
                .iter()
                .find(|f| f.path == path)
                .map(|f| f.content.clone())
        };
        assert_eq!(application(&on, &bases(), SUDO, disk), "applied");
        assert_eq!(application(&on, &bases(), SUDO, |_| None), "drift");
        let off = Policy::default();
        assert_eq!(application(&off, &bases(), SUDO, disk), "drift");
        let plain = jailshell(false, SUDO);
        assert_eq!(
            application(&off, &bases(), SUDO, |p| (p == JAIL_SHELL)
                .then(|| plain.clone())),
            "off"
        );
        assert!(require_host(&on, |_| false).is_err());
        assert!(require_host(&off, |_| false).is_ok());
    }

    /// A host whose login shell answers these commands; every other one is refused.
    struct Login(Vec<(&'static str, &'static str)>);

    impl HostRun for Login {
        async fn run(&self, argv: Vec<String>) -> CommandResult {
            assert_eq!(argv[..4], ["/usr/sbin/runuser", "-u", "alice", "--"]);
            let found = self
                .0
                .iter()
                .find(|(cmd, _)| Some(*cmd) == argv.last().map(String::as_str));
            CommandResult {
                ok: found.is_some(),
                code: i32::from(found.is_none()),
                stdout: found.map(|(_, out)| (*out).to_owned()).unwrap_or_default(),
                stderr: String::new(),
            }
        }
        async fn read(&self, _path: &str) -> Option<String> {
            None
        }
    }

    #[tokio::test]
    async fn the_proof_is_what_the_login_shell_answers() {
        let account = |user: &str| -> Account {
            serde_json::from_value(json!({
                "id": user, "username": user, "uid": 20001, "gid": 20001, "home": format!("/home/{user}"),
                "primaryDomain": format!("{user}.test"), "planId": "p", "ownerId": null, "status": "active",
                "suspendReason": null, "contactEmail": "a@a.test", "ipv4": "192.0.2.1",
                "shell": "jailed", "createdAt": "2026-12-01T00:00:00Z"
            }))
            .unwrap()
        };
        let (alice, all) = (account("alice"), [account("alice"), account("bob")]);
        let states = |checks: Vec<Value>| -> Vec<String> {
            checks
                .iter()
                .map(|c| c["state"].as_str().unwrap().to_owned())
                .collect()
        };
        let jailed = Login(vec![
            ("id -un", "alice\n"),
            ("ls -A /home", "alice\n"),
            ("ls -A /tmp", ""),
            (
                "cat /etc/passwd",
                "root:x:0:0::/root:/bin/bash\nalice:x:20001:20001::/home/alice:/x\n",
            ),
        ]);
        let on = policy(true, true, true);
        assert_eq!(states(verify(&jailed, &on, &alice, &all).await), ["ok"; 4]);
        let open = Login(vec![
            ("id -un", "alice\n"),
            ("ls -A /home", "alice\nbob\n"),
            ("ls -A /home/bob", "secret\n"),
            ("ls -A /tmp", "shared\n"),
            ("cat /etc/passwd", "a\nb\nc\n"),
        ]);
        assert_eq!(states(verify(&open, &on, &alice, &all).await), ["drift"; 4]);
        let dead = verify(&Login(vec![]), &on, &alice, &all).await;
        assert_eq!(dead[0]["observed"], "the login shell did not start");
    }
}
