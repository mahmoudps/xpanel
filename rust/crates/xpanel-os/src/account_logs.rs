//! The logs of each account: every log the host writes for one hosting account lives under
//! `/var/log/xpanel/accounts/<username>/`, one folder per part, so removing the account's folder
//! removes every log of it. Only this module spells these paths.
//!
//! Server-wide logs stay in `/var/log/xpanel/nginx` and `/var/log/xpanel/apache`; Apache and
//! OpenLiteSpeed write no log per account. The account's raw access archives live in its own
//! `~/logs`, outside this tree.

use std::path::{Path, PathBuf};

use xpanel_core::Result;

use crate::types::HostAction;
use crate::validate::{assert_domain_name, assert_php_version, validate_username};

/// The root of every account's logs.
pub const ACCOUNTS_ROOT: &str = "/var/log/xpanel/accounts";

/// The error logs of every site of every account, for logrotate. Site access logs are rotated by
/// the agent once the bandwidth meter counted them.
pub const NGINX_SITE_ERROR_LOGS: &str = "/var/log/xpanel/accounts/*/nginx/*.error.log";

/// One part of an account's log folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// Access and error logs of the account's sites, written by nginx.
    Nginx,
    /// Error logs of the account's PHP-FPM masters, written as the account.
    PhpFpm,
    /// Counted site access logs, compressed, waiting for their copy into `~/logs` (root only).
    Held,
}

impl Part {
    fn folder(self) -> &'static str {
        match self {
            Part::Nginx => "nginx",
            Part::PhpFpm => "php-fpm",
            Part::Held => "held",
        }
    }
}

/// `/var/log/xpanel/accounts/<user>`.
pub fn account_dir(user: &str) -> String {
    format!("{ACCOUNTS_ROOT}/{user}")
}

/// The folder of one part of the account's logs.
pub fn part_dir(user: &str, part: Part) -> String {
    format!("{ACCOUNTS_ROOT}/{user}/{}", part.folder())
}

/// The folder of one part of the account's logs under `root`, a copy of the tree in tests.
pub fn part_dir_in(root: &Path, user: &str, part: Part) -> PathBuf {
    root.join(user).join(part.folder())
}

fn site_log(user: &str, domain: &str, kind: &str) -> Result<String> {
    let user = validate_username(user)?;
    let domain = assert_domain_name(domain, "domain")?;
    Ok(format!(
        "{}/{domain}.{kind}.log",
        part_dir(&user, Part::Nginx)
    ))
}

/// The access log of the account's site `domain` (its main name), in `xpanel_metrics` lines.
pub fn nginx_access_log(user: &str, domain: &str) -> Result<String> {
    site_log(user, domain, "access")
}

/// The error log of the account's site `domain` (its main name).
pub fn nginx_error_log(user: &str, domain: &str) -> Result<String> {
    site_log(user, domain, "error")
}

/// The error log of the account's PHP-FPM master of one version.
pub fn fpm_error_log(user: &str, version: &str) -> Result<String> {
    let user = validate_username(user)?;
    let version = assert_php_version(version)?;
    Ok(format!(
        "{}/{version}.error.log",
        part_dir(&user, Part::PhpFpm)
    ))
}

/// Every log of the account's PHP-FPM masters, for logrotate.
pub fn fpm_logs(user: &str) -> String {
    format!("{}/*.log", part_dir(user, Part::PhpFpm))
}

fn dirs(user: &str, part: Part, mode: u32, owner: &str, group: &str) -> Vec<HostAction> {
    [
        (ACCOUNTS_ROOT.to_string(), 0o711, "root", "root"),
        (account_dir(user), 0o711, "root", "root"),
        (part_dir(user, part), mode, owner, group),
    ]
    .into_iter()
    .map(|(path, mode, owner, group)| HostAction::EnsureDir {
        path,
        mode,
        owner: owner.to_string(),
        group: group.to_string(),
    })
    .collect()
}

/// The folders of the account's site logs. The nginx master opens them as root; its workers,
/// which reopen them after a rotation, search the folder through `nginx_group`. The account
/// cannot list or change them.
pub fn nginx_dirs(user: &str, nginx_group: &str) -> Vec<HostAction> {
    dirs(user, Part::Nginx, 0o750, "root", nginx_group)
}

/// The folders of the account's PHP-FPM logs: the masters run as the account and write here.
pub fn fpm_dirs(user: &str) -> Vec<HostAction> {
    dirs(user, Part::PhpFpm, 0o750, user, user)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ensured(actions: Vec<HostAction>) -> Vec<(String, u32, String, String)> {
        actions
            .into_iter()
            .map(|a| match a {
                HostAction::EnsureDir {
                    path,
                    mode,
                    owner,
                    group,
                } => (path, mode, owner, group),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn every_log_sits_in_its_part_of_the_account_folder() {
        assert_eq!(
            nginx_access_log("alice", "a.test").unwrap(),
            "/var/log/xpanel/accounts/alice/nginx/a.test.access.log"
        );
        assert_eq!(
            nginx_error_log("alice", "a.test").unwrap(),
            "/var/log/xpanel/accounts/alice/nginx/a.test.error.log"
        );
        assert_eq!(
            fpm_error_log("alice", "8.3").unwrap(),
            "/var/log/xpanel/accounts/alice/php-fpm/8.3.error.log"
        );
        assert_eq!(
            fpm_logs("alice"),
            "/var/log/xpanel/accounts/alice/php-fpm/*.log"
        );
        assert_eq!(
            part_dir("alice", Part::Held),
            "/var/log/xpanel/accounts/alice/held"
        );
        assert_eq!(
            part_dir_in(Path::new("/t"), "alice", Part::Nginx),
            PathBuf::from("/t/alice/nginx")
        );
        assert!(NGINX_SITE_ERROR_LOGS.starts_with(ACCOUNTS_ROOT));
        for (user, domain) in [("../x", "a.test"), ("alice", "../a.test"), ("alice", "")] {
            assert!(nginx_access_log(user, domain).is_err(), "{user} {domain}");
        }
        assert!(fpm_error_log("alice", "../8.3").is_err());
    }

    #[test]
    fn the_account_never_writes_where_root_reads_with_privilege() {
        let nginx = ensured(nginx_dirs("alice", "www-data"));
        let fpm = ensured(fpm_dirs("alice"));
        for (path, mode, owner, group) in [&nginx[0], &nginx[1], &fpm[0], &fpm[1]] {
            assert_eq!(
                (*mode, owner.as_str(), group.as_str()),
                (0o711, "root", "root"),
                "{path}"
            );
        }
        assert_eq!(nginx[1].0, "/var/log/xpanel/accounts/alice");
        assert_eq!(
            nginx[2],
            (
                "/var/log/xpanel/accounts/alice/nginx".to_string(),
                0o750,
                "root".to_string(),
                "www-data".to_string()
            )
        );
        assert_eq!(
            fpm[2],
            (
                "/var/log/xpanel/accounts/alice/php-fpm".to_string(),
                0o750,
                "alice".to_string(),
                "alice".to_string()
            )
        );
    }
}
