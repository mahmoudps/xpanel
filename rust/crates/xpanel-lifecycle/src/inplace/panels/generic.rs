//! A server with no panel: the web server's sites, Linux users, databases and certificates as
//! they are. It owns nothing, so nothing of it is retired.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::{list_dir, passwd, read_text, valid_user};
use crate::error::Result;
use crate::inplace::model::{Host, Panel, PanelFacts};

pub const FACTS: PanelFacts = PanelFacts {
    panel: Panel::Generic,
    markers: &[],
    version_file: None,
    monitor_units: &[],
    units: &[],
    packages: &[],
    package_sources: &[],
    paths: &[],
    system_users: &[],
    databases: &[],
    mail_roots: &[],
    backups: &[],
    logs: &[],
    webmail: &[],
    unmount: None,
    settings: &[],
    cron_marks: &[],
    measured: None,
};

/// The folders whose files nginx and Apache read their sites from.
const SITE_DIRS: [&str; 5] = [
    "/etc/nginx/sites-enabled",
    "/etc/nginx/conf.d",
    "/etc/apache2/sites-enabled",
    "/etc/httpd/conf.d",
    "/etc/httpd/sites-enabled",
];

/// The document roots the web servers' sites name (`root` of nginx, `DocumentRoot` of Apache).
pub(super) fn document_roots(host: &dyn Host) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for dir in SITE_DIRS {
        for (file, is_dir) in list_dir(host, dir)? {
            if is_dir {
                continue;
            }
            let Some(text) = read_text(host, &format!("{dir}/{file}")) else {
                continue;
            };
            for line in text.lines() {
                let mut words = line.split_whitespace();
                let key = words.next().unwrap_or("");
                if !(key == "root" || key.eq_ignore_ascii_case("DocumentRoot")) {
                    continue;
                }
                let value = words
                    .next()
                    .unwrap_or("")
                    .trim_end_matches(';')
                    .trim_matches('"');
                let path = PathBuf::from(value);
                if super::safe_path(&path) && !out.contains(&path) {
                    out.push(path);
                }
            }
        }
    }
    Ok(out)
}

/// Every Linux user of uid 1000 or more whose home holds a site the web server serves, or who
/// owns the folder of one.
pub(super) fn accounts(host: &dyn Host) -> Result<Vec<String>> {
    let roots = document_roots(host)?;
    let owners: Vec<u32> = roots
        .iter()
        .filter_map(|r| std::fs::metadata(host.path(r)).ok())
        .map(|m| m.uid())
        .collect();
    Ok(passwd(host)
        .into_iter()
        .filter(|(name, e)| {
            (1000..65534).contains(&e.uid)
                && valid_user(name)
                && (owners.contains(&e.uid)
                    || (e.home != Path::new("/") && roots.iter().any(|r| r.starts_with(&e.home))))
        })
        .map(|(name, _)| name)
        .collect())
}
