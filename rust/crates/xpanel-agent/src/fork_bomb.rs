//! Shell Fork Bomb Protection: process limits for the accounts that have a shell. PAM applies
//! them to SSH logins, systemd to the panel's own terminal sessions, and the account slice keeps
//! its own cap on every process of the account.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Value, json};
use xpanel_core::{Account, AccountStatus, Result, ShellAccess};

use crate::dns_host::HostRun;
use crate::reconciler::RenderedConfigFile;
use crate::state_store::read_json_if_exists;

pub const STATE_KEY: &str = "fork-bomb";
pub const LIMITS_FILE: &str = "/etc/security/limits.d/90-xpanel-fork-bomb.conf";
/// pam_limits(8) units: KB, except `nofile` and `nproc`.
const LIMITS: [(&str, u64); 5] = [
    ("core", 200_000),
    ("data", 200_000),
    ("nofile", 100),
    ("stack", 8_192),
    ("nproc", 35),
];
/// The PAM files a login reads: sshd's own, and the session file it includes on EL and Debian.
const PAM_FILES: [&str; 3] = [
    "/etc/pam.d/sshd",
    "/etc/pam.d/password-auth",
    "/etc/pam.d/common-session",
];
const SSHD_CONFIG: &str = "/etc/ssh/sshd_config";

pub fn enabled(root: &Path) -> Result<bool> {
    let rel = xpanel_state::paths::server_file(&format!("security-tools/{STATE_KEY}.json"));
    Ok(read_json_if_exists::<Value>(&root.join(rel))?
        .is_some_and(|saved| saved["enabled"] == json!(true)))
}

/// The accounts that can open a shell, sorted by name.
pub fn shell_accounts(accounts: &[Account]) -> Vec<&Account> {
    let mut out: Vec<&Account> = accounts
        .iter()
        .filter(|a| a.status != AccountStatus::Terminating && a.shell != ShellAccess::None)
        .collect();
    out.sort_by(|a, b| a.username.cmp(&b.username));
    out
}

pub fn render(accounts: &[&Account]) -> RenderedConfigFile {
    let mut content = "# Managed by xPanel: Shell Fork Bomb Protection\n".to_owned();
    for a in accounts {
        for (item, value) in LIMITS {
            content.push_str(&format!("{} - {item} {value}\n", a.username));
        }
    }
    RenderedConfigFile {
        path: LIMITS_FILE.into(),
        content,
        mode: 0o644,
        owner: "root".into(),
        group: "root".into(),
    }
}

/// The same limits for a session systemd starts itself, without PAM: systemd takes bytes.
pub fn systemd_properties() -> Vec<String> {
    LIMITS
        .iter()
        .map(|(item, value)| {
            let value = if matches!(*item, "nofile" | "nproc") {
                *value
            } else {
                value * 1024
            };
            format!("--property=Limit{}={value}", item.to_uppercase())
        })
        .collect()
}

/// The accounts a limits file holds to the whole set.
fn limited_users(text: &str) -> Vec<String> {
    let mut found: BTreeMap<String, usize> = BTreeMap::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if let [user, "-", item, value] = fields[..]
            && LIMITS
                .iter()
                .any(|(i, v)| *i == item && v.to_string() == value)
        {
            *found.entry(user.to_owned()).or_default() += 1;
        }
    }
    found
        .into_iter()
        .filter(|(_, n)| *n == LIMITS.len())
        .map(|(user, _)| user)
        .collect()
}

/// `TasksMax` of each unit in a `systemctl show --property=Id,TasksMax` answer.
fn tasks_max(shown: &str) -> BTreeMap<&str, &str> {
    shown
        .split("\n\n")
        .filter_map(|unit| {
            let field = |key: &str| unit.lines().find_map(|l| l.strip_prefix(key));
            Some((field("Id=")?, field("TasksMax=")?))
        })
        .collect()
}

/// What the host enforces now: the limits file, whether a login reads it, and the process cap
/// systemd holds each account slice to.
pub async fn observe(host: &impl HostRun, enabled: bool, accounts: &[Account]) -> Value {
    let expected = shell_accounts(accounts);
    let limited = limited_users(&host.read(LIMITS_FILE).await.unwrap_or_default());

    let mut pam: Option<bool> = None;
    for file in PAM_FILES {
        if let Some(text) = host.read(file).await {
            let loads = text.lines().any(|l| {
                let l = l.trim_start().trim_start_matches('-');
                l.starts_with("session") && l.contains("pam_limits.so")
            });
            pam = Some(pam == Some(true) || loads);
        }
    }
    let skips_pam = host.read(SSHD_CONFIG).await.is_some_and(|text| {
        text.lines().any(|l| {
            let mut words = l.split_whitespace();
            words
                .next()
                .is_some_and(|w| w.eq_ignore_ascii_case("UsePAM"))
                && words.next().is_some_and(|w| w.eq_ignore_ascii_case("no"))
        })
    });
    if skips_pam {
        pam = Some(false);
    }

    let slices: Vec<String> = expected
        .iter()
        .map(|a| format!("xpanel-{}.slice", a.uid))
        .collect();
    let mut caps = BTreeMap::new();
    for chunk in slices.chunks(200) {
        let mut argv = vec![
            "/usr/bin/systemctl".to_owned(),
            "show".to_owned(),
            "--property=Id,TasksMax".to_owned(),
        ];
        argv.extend(chunk.iter().cloned());
        let shown = host.run(argv).await;
        if shown.ok {
            caps.extend(
                tasks_max(&shown.stdout)
                    .into_iter()
                    .map(|(id, max)| (id.to_owned(), max.to_owned())),
            );
        }
    }
    let capped = |a: &&&Account| {
        caps.get(&format!("xpanel-{}.slice", a.uid))
            .is_some_and(|max| max.parse::<u64>().is_ok_and(|n| n > 0))
    };

    let names: Vec<&str> = expected.iter().map(|a| a.username.as_str()).collect();
    let application = if !enabled {
        if limited.is_empty() { "off" } else { "drift" }
    } else if limited != names {
        "drift"
    } else if pam != Some(true) {
        "pam_missing"
    } else {
        "applied"
    };
    json!({
        "application": application,
        "expectedUsers": names.len(),
        "limitedUsers": limited.len(),
        "pam": pam,
        "slices": if caps.is_empty() && !slices.is_empty() {
            Value::Null
        } else {
            json!({ "capped": expected.iter().filter(capped).count(), "total": slices.len() })
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::CommandResult;

    struct Host(Vec<(&'static str, String)>);

    impl HostRun for Host {
        async fn run(&self, argv: Vec<String>) -> CommandResult {
            assert_eq!(argv[0], "/usr/bin/systemctl");
            CommandResult {
                ok: true,
                code: 0,
                stdout: "Id=xpanel-1001.slice\nTasksMax=200\n\nId=xpanel-1002.slice\nTasksMax=infinity\n"
                    .into(),
                stderr: String::new(),
            }
        }
        async fn read(&self, path: &str) -> Option<String> {
            self.0
                .iter()
                .find(|(p, _)| *p == path)
                .map(|(_, text)| text.clone())
        }
    }

    fn account(user: &str, uid: u32, shell: &str) -> Account {
        serde_json::from_value(json!({
            "id": user, "username": user, "uid": uid, "gid": uid, "home": format!("/home/{user}"),
            "primaryDomain": format!("{user}.test"), "planId": "p", "ownerId": null, "status": "active",
            "suspendReason": null, "contactEmail": "a@a.test", "ipv4": "192.0.2.1",
            "shell": shell, "createdAt": "2026-12-01T00:00:00Z"
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn the_report_follows_the_file_pam_and_the_slices() {
        let accounts = [
            account("bob", 1002, "jailed"),
            account("alice", 1001, "jailed"),
            account("mail", 1003, "none"),
        ];
        let file = render(&shell_accounts(&accounts));
        assert!(file.content.contains("alice - nproc 35\n"));
        assert!(!file.content.contains("mail"));
        let pam = (
            "/etc/pam.d/common-session",
            "session required pam_limits.so\n".to_owned(),
        );
        let limits = (LIMITS_FILE, file.content.clone());

        let on = observe(&Host(vec![limits.clone(), pam.clone()]), true, &accounts).await;
        assert_eq!(on["application"], "applied");
        assert_eq!(on["limitedUsers"], 2);
        assert_eq!(on["slices"], json!({ "capped": 1, "total": 2 }));

        let off = observe(&Host(vec![pam.clone()]), false, &accounts).await;
        assert_eq!(off["application"], "off");
        let missing = observe(&Host(vec![pam.clone()]), true, &accounts).await;
        assert_eq!(missing["application"], "drift");
        let no_pam = observe(&Host(vec![limits.clone()]), true, &accounts).await;
        assert_eq!(no_pam["application"], "pam_missing");
        let sshd = (SSHD_CONFIG, "UsePAM no\n".to_owned());
        let skipped = observe(&Host(vec![limits, pam, sshd]), true, &accounts).await;
        assert_eq!(skipped["application"], "pam_missing");
    }

    #[test]
    fn terminal_sessions_carry_the_same_limits_in_bytes() {
        let props = systemd_properties();
        assert!(props.contains(&"--property=LimitNPROC=35".to_owned()));
        assert!(props.contains(&"--property=LimitCORE=204800000".to_owned()));
    }
}
