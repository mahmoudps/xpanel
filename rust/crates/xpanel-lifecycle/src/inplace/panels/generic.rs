//! A server with no panel: the web server's sites, Linux users, databases and certificates as
//! they are. It owns nothing, so nothing of it is retired.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::{PasswdEntry, list_dir, passwd, read_text, valid_user};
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

/// The folders each web server reads its sites from, for one that does not say it itself.
const NGINX_DIRS: [&str; 2] = ["/etc/nginx/sites-enabled", "/etc/nginx/conf.d"];
const APACHE_DIRS: [&str; 3] = [
    "/etc/apache2/sites-enabled",
    "/etc/httpd/conf.d",
    "/etc/httpd/sites-enabled",
];

/// The configuration the web servers run with: what `nginx -T` prints and each file Apache names
/// as one it reads, so a file that is switched off is none of it. A web server whose own test
/// fails is read from its folders.
fn running(host: &dyn Host) -> Result<Vec<String>> {
    let said = |argv: &[&str]| {
        let out = host.run(argv, None).ok().filter(|out| out.ok())?;
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let mut out = match said(&["nginx", "-T"]) {
        Some(text) => vec![text],
        None => site_files(host, &NGINX_DIRS)?,
    };
    let apache = ["apache2ctl", "httpd"]
        .into_iter()
        .find_map(|program| said(&[program, "-t", "-D", "DUMP_INCLUDES"]));
    match apache {
        // `    (61) /etc/httpd/conf.d/site.conf`
        Some(files) => out.extend(
            files
                .lines()
                .filter_map(|l| l.trim().split_once(") "))
                .filter_map(|(_, file)| read_text(host, file)),
        ),
        None => out.extend(site_files(host, &APACHE_DIRS)?),
    }
    Ok(out)
}

fn site_files(host: &dyn Host, dirs: &[&str]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for dir in dirs {
        for (file, is_dir) in list_dir(host, dir)? {
            if is_dir {
                continue;
            }
            out.extend(read_text(host, &format!("{dir}/{file}")));
        }
    }
    Ok(out)
}

/// The document roots the web servers' sites name (`root` of nginx, `DocumentRoot` of Apache).
pub(super) fn document_roots(host: &dyn Host) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let texts = running(host)?;
    let lines = texts.iter().flat_map(|t| t.lines());
    for part in lines
        .map(|l| l.split('#').next().unwrap_or(l))
        .flat_map(|l| l.split([';', '{', '}']))
    {
        let mut words = part.split_whitespace();
        let key = words.next().unwrap_or("");
        if !(key == "root" || key.eq_ignore_ascii_case("DocumentRoot")) {
            continue;
        }
        let path = PathBuf::from(words.next().unwrap_or("").trim_matches('"'));
        if super::safe_path(&path) && !out.contains(&path) {
            out.push(path);
        }
    }
    Ok(out)
}

/// The Linux user of uid 1000 or more in whose home the site in `root` lies, its owner before
/// another, or else its owner: the rule by which the reader gives the site to an account.
fn user_of<'a>(
    host: &dyn Host,
    users: &'a BTreeMap<String, PasswdEntry>,
    root: &Path,
) -> Option<&'a String> {
    let owner = std::fs::metadata(host.path(root)).ok().map(|m| m.uid());
    let holds = |home: &Path| home != Path::new("/") && root.starts_with(home);
    users
        .iter()
        .filter(|(name, e)| (1000..65534).contains(&e.uid) && valid_user(name))
        .filter(|(_, e)| holds(&e.home) || owner == Some(e.uid))
        .min_by_key(|(_, e)| {
            let home = e.home.as_os_str().len();
            (!holds(&e.home), owner != Some(e.uid), home)
        })
        .map(|(name, _)| name)
}

/// Every user who gets a site the web server serves.
pub(super) fn accounts(host: &dyn Host) -> Result<Vec<String>> {
    let users = passwd(host);
    let roots = document_roots(host)?;
    let found: BTreeSet<&String> = roots
        .iter()
        .filter_map(|r| user_of(host, &users, r))
        .collect();
    Ok(found.into_iter().cloned().collect())
}

/// The folders of sites that no user gets, which no account takes over.
pub(super) fn left(host: &dyn Host) -> Result<Vec<PathBuf>> {
    let users = passwd(host);
    let mut roots = document_roots(host)?;
    // The page a web server shows before it has a site lies below /usr.
    roots.retain(|r| {
        !r.starts_with("/usr")
            && std::fs::metadata(host.path(r)).is_ok()
            && user_of(host, &users, r).is_none()
    });
    Ok(roots)
}
