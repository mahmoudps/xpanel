//! The generated configuration of each account: every file a generation renders for one
//! account lives under `/etc/xpanel/accounts/<username>/`, one folder per service, and each
//! service loads the whole tree through one include file of its own. Only this module spells
//! these paths.
//!
//! The tree is root-owned: an account can never write its own configuration. Mail files stay
//! in the Postfix and Dovecot folders (their SELinux types keep PHP pools out), systemd units
//! stay in `/etc/systemd/system`, and OpenLiteSpeed requires its vhost files under its own
//! `conf/vhosts`.

use std::path::{Path, PathBuf};

use crate::types::HostAction;

/// The root of every account's generated configuration.
pub const ACCOUNTS_ROOT: &str = "/etc/xpanel/accounts";

/// The server blocks of every account, in the order of `include`: one glob.
pub const NGINX_INCLUDE: &str = "/etc/xpanel/accounts/*/nginx/*.conf";

/// Every account's virtual hosts: exact names first, then wildcard names, deepest first, so
/// a request matches the most specific host.
pub const APACHE_INCLUDES: [&str; 2] = [
    "/etc/xpanel/accounts/*/apache/site-*.conf",
    "/etc/xpanel/accounts/*/apache/wild-*.conf",
];

/// One service's folder of an account's tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Nginx,
    Apache,
    PhpFpm,
    Cron,
    Runtime,
}

impl Part {
    fn folder(self) -> &'static str {
        match self {
            Part::Nginx => "nginx",
            Part::Apache => "apache",
            Part::PhpFpm => "php-fpm",
            Part::Cron => "cron",
            Part::Runtime => "runtime",
        }
    }

    /// Mode and group of the folder. Nginx and Apache read their files as root; a PHP-FPM
    /// master and a cron job run as the account and read its group-readable files; runtime files
    /// are read by systemd only.
    fn access(self, user: &str) -> (u32, String) {
        match self {
            Part::Nginx | Part::Apache => (0o755, "root".to_string()),
            Part::PhpFpm | Part::Cron => (0o750, user.to_string()),
            Part::Runtime => (0o700, "root".to_string()),
        }
    }

    fn parse(folder: &str) -> Option<Self> {
        [
            Part::Nginx,
            Part::Apache,
            Part::PhpFpm,
            Part::Cron,
            Part::Runtime,
        ]
        .into_iter()
        .find(|p| p.folder() == folder)
    }
}

/// `/etc/xpanel/accounts/<user>`.
pub fn account_dir(user: &str) -> String {
    format!("{ACCOUNTS_ROOT}/{user}")
}

/// The folder of one service in the account's tree.
pub fn part_dir(user: &str, part: Part) -> String {
    format!("{ACCOUNTS_ROOT}/{user}/{}", part.folder())
}

/// The account's Nginx server blocks of its sites.
pub fn nginx_site(user: &str) -> String {
    format!("{}/site.conf", part_dir(user, Part::Nginx))
}

/// The account's Nginx server blocks of Web Disk and calendars and contacts.
pub fn nginx_dav(user: &str) -> String {
    format!("{}/dav.conf", part_dir(user, Part::Nginx))
}

/// The master configuration of the account's PHP-FPM instance of one version.
pub fn fpm_config(user: &str, version: &str) -> String {
    format!("{}/{version}.conf", part_dir(user, Part::PhpFpm))
}

/// The pool of the account's PHP-FPM instance of one version.
pub fn fpm_pool(user: &str, version: &str) -> String {
    format!("{}/{version}.pool.conf", part_dir(user, Part::PhpFpm))
}

/// The command of one cron job, readable by its account only.
pub fn cron_command(user: &str, id: &str) -> String {
    format!("{}/{id}.command", part_dir(user, Part::Cron))
}

/// A runtime file of the account: a Web Disk or calendar configuration, or an environment file.
pub fn runtime_file(user: &str, name: &str) -> String {
    format!("{}/{name}", part_dir(user, Part::Runtime))
}

/// The folders a part's files need, root-owned: the tree root, the account and the part.
pub fn dirs(user: &str, part: Part) -> Vec<HostAction> {
    let (mode, group) = part.access(user);
    [
        (ACCOUNTS_ROOT.to_string(), 0o711, "root".to_string()),
        (account_dir(user), 0o711, "root".to_string()),
        (part_dir(user, part), mode, group),
    ]
    .into_iter()
    .map(|(path, mode, group)| HostAction::EnsureDir {
        path,
        mode,
        owner: "root".to_string(),
        group,
    })
    .collect()
}

/// The files in the tree at `root` that nginx and Apache read through their include patterns,
/// whoever put them there.
pub fn included_files(root: &Path) -> Vec<String> {
    let entries = |dir: PathBuf| std::fs::read_dir(dir).into_iter().flatten().flatten();
    let mut out: Vec<String> = entries(root.to_owned())
        .flat_map(|user| [Part::Nginx, Part::Apache].map(|part| user.path().join(part.folder())))
        .flat_map(entries)
        .filter_map(|file| file.path().into_os_string().into_string().ok())
        .filter(|path| path.ends_with(".conf"))
        .collect();
    out.sort();
    out
}

/// The account and the part a path of the tree belongs to.
pub fn owner_of(path: &str) -> Option<(&str, Part)> {
    let rest = path.strip_prefix(ACCOUNTS_ROOT)?.strip_prefix('/')?;
    let mut segments = rest.splitn(3, '/');
    let user = segments.next().filter(|u| !u.is_empty())?;
    let part = Part::parse(segments.next()?)?;
    segments.next()?;
    Some((user, part))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_path_sits_in_its_part_of_the_account_tree() {
        assert_eq!(
            nginx_site("alice"),
            "/etc/xpanel/accounts/alice/nginx/site.conf"
        );
        assert_eq!(
            nginx_dav("alice"),
            "/etc/xpanel/accounts/alice/nginx/dav.conf"
        );
        assert_eq!(
            fpm_config("alice", "8.3"),
            "/etc/xpanel/accounts/alice/php-fpm/8.3.conf"
        );
        assert_eq!(
            fpm_pool("alice", "8.3"),
            "/etc/xpanel/accounts/alice/php-fpm/8.3.pool.conf"
        );
        assert_eq!(
            runtime_file("alice", "caldav.conf"),
            "/etc/xpanel/accounts/alice/runtime/caldav.conf"
        );
        for (path, part) in [
            (nginx_site("alice"), Part::Nginx),
            (fpm_pool("alice", "8.3"), Part::PhpFpm),
            (runtime_file("alice", "x.env"), Part::Runtime),
            (
                format!("{}/site-a.test.conf", part_dir("alice", Part::Apache)),
                Part::Apache,
            ),
        ] {
            assert_eq!(owner_of(&path), Some(("alice", part)), "{path}");
        }
        for outside in [
            "/etc/xpanel/accounts/alice",
            "/etc/xpanel/accounts/alice/nginx",
            "/etc/xpanel/accounts/alice/other/x.conf",
            "/etc/nginx/conf.d/xpanel-accounts.conf",
        ] {
            assert_eq!(owner_of(outside), None, "{outside}");
        }
    }

    #[test]
    fn the_files_a_web_server_includes_are_found_whoever_put_them_there() {
        let root = std::env::temp_dir().join(format!("xpanel-included-{}", std::process::id()));
        for (dir, file) in [
            ("alice/nginx", "dav.conf"),
            ("alice/apache", "site-a.test.conf"),
            ("alice/nginx", "dav.conf.bak"),
            ("alice/runtime", "caldav.conf"),
            ("gone/nginx", "site.conf"),
        ] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join(file), "").unwrap();
        }
        let found = included_files(&root);
        std::fs::remove_dir_all(&root).unwrap();
        let path = |p: &str| root.join(p).to_str().unwrap().to_owned();
        assert_eq!(
            found,
            [
                path("alice/apache/site-a.test.conf"),
                path("alice/nginx/dav.conf"),
                path("gone/nginx/site.conf"),
            ]
        );
        assert!(included_files(&root).is_empty());
    }

    #[test]
    fn the_tree_is_root_owned_and_only_the_pool_folder_opens_to_the_account() {
        let modes = |part| {
            dirs("alice", part)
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
                .collect::<Vec<_>>()
        };
        let fpm = modes(Part::PhpFpm);
        assert_eq!(fpm[0].1, 0o711);
        assert_eq!(fpm[1].1, 0o711);
        assert_eq!(
            fpm[2],
            (
                "/etc/xpanel/accounts/alice/php-fpm".to_string(),
                0o750,
                "root".to_string(),
                "alice".to_string()
            )
        );
        assert_eq!(modes(Part::Runtime)[2].1, 0o700);
        for part in [Part::Nginx, Part::Apache, Part::PhpFpm, Part::Runtime] {
            assert!(modes(part).iter().all(|d| d.2 == "root"));
        }
    }
}
