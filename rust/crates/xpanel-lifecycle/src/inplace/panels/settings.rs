//! The server settings xPanel takes from the old panel while it serves: the host name, the
//! nameservers and the administrator's email its administrator set, and the largest upload its
//! web servers or their PHP allowed. Nothing is filled in: a value not read is a refusal.

use std::path::Path;

use xpanel_core::validation::MAX_UPLOAD_MB;
use xpanel_state::validate::{assert_email, validate_domain_name};

use super::{
    cloudpanel, cpanel, cyberpanel, db_client, directadmin, existing, hestia, list_dir, notice,
    option, plesk, read_text, sql,
};
use crate::inplace::model::{Host, Notice, Panel, ServerFacts};

/// Where the web servers keep their settings: every file below is read.
const WEB_ROOTS: &[&str] = &[
    "/etc/nginx",
    "/etc/apache2",
    "/etc/httpd",
    "/usr/local/lsws/conf",
    "/www/server/apache/conf",
    "/www/server/panel/vhost/apache",
];

/// Where PHP keeps its settings: the `.ini` and `.conf` files below are read.
const PHP_ROOTS: &[&str] = &[
    "/etc/php",
    "/etc/php.ini",
    "/etc/php.d",
    "/etc/php-fpm.d",
    "/etc/opt/remi",
    "/opt/cpanel/ea-php*",
    "/opt/alt/php*",
    "/usr/local/php*",
    "/usr/local/lib/php.ini",
    "/usr/local/lsws/lsphp*",
    "/opt/plesk/php/*/etc",
    "/www/server/php/*/etc",
];

const WALK_DEPTH: usize = 6;
const WALK_FILES: usize = 20_000;
const FILE_BYTES: u64 = 1 << 20;

/// The old panel's server settings. None of them stops a run: a value the panel does not give, or
/// one xPanel does not take, gets the default a run can stand on, and a notice names it. `installer`
/// holds the name the operator gave the run, `zones` the name servers of each zone.
pub(super) fn read(
    host: &dyn Host,
    panel: Panel,
    installer: &[String],
    zones: &[Vec<String>],
    notices: &mut Vec<Notice>,
) -> ServerFacts {
    let given = match panel {
        Panel::Hestia => hestia::identity(host),
        Panel::Cpanel => cpanel::identity(host),
        Panel::Directadmin => directadmin::identity(host),
        Panel::Plesk => plesk::identity(host),
        Panel::Cyberpanel => cyberpanel::identity(host),
        Panel::Cloudpanel => cloudpanel::identity(host),
        // aaPanel keeps no name servers, and its administrator has no email.
        Panel::Aapanel | Panel::Generic => ServerFacts::default(),
    };
    let mut defaulted = |what: &str, wrong: bool, taken: &str| {
        let why = if wrong {
            format!("the {what} {} gave is not one xPanel takes", panel.label())
        } else {
            format!("{} gave no {what}", panel.label())
        };
        notices.push(notice(
            "server-setting-default",
            format!(
                "{why}: the run goes on with {taken}, which you can change in xPanel's server settings"
            ),
            Some(what),
        ));
    };
    // The panels without a host name of their own serve under the server's.
    let hostname = given.hostname.or_else(|| {
        read_text(host, "/etc/hostname")
            .and_then(|t| t.lines().next().map(|l| l.trim().to_owned()))
            .filter(|h| !h.is_empty())
    });
    let wrong = hostname.is_some();
    let hostname = hostname
        .and_then(|h| validate_domain_name(&h).ok())
        .or_else(|| {
            // The plan refuses a run without this name (`management-options`).
            let name = option(installer, "--management-hostname=")?;
            defaulted("host name", wrong, name);
            Some(name.to_owned())
        });
    let server_name = hostname.as_deref().unwrap_or("localhost");

    let names = given.nameservers.filter(|n| !n.is_empty());
    let wrong = names.is_some();
    let nameservers = names.and_then(|n| name_servers(&n)).unwrap_or_else(|| {
        // The zones here name the servers the world asks; every imported zone is written with them.
        let names = zones
            .iter()
            .filter_map(|z| name_servers(z))
            .max_by_key(|n| {
                zones
                    .iter()
                    .filter(|z| name_servers(z).as_ref() == Some(n))
                    .count()
            })
            .unwrap_or_else(|| vec![format!("ns1.{server_name}"), format!("ns2.{server_name}")]);
        defaulted("nameservers", wrong, &names.join(" / "));
        names
    });

    let wrong = given.admin_email.is_some();
    let admin_email = given
        .admin_email
        .and_then(|e| assert_email(&e, "adminEmail").ok())
        .unwrap_or_else(|| {
            let email = format!("root@{server_name}");
            defaulted("administrator's email", wrong, &email);
            email
        });

    let upload_mb = largest_upload(host, panel, notices);
    if upload_mb.is_none() {
        notices.push(notice(
            "server-setting-default",
            "no web server or PHP settings file names an upload limit: the run goes on with xPanel's own, which you can change in xPanel's server settings",
            Some("upload limit"),
        ));
    }
    let row = sql(
        host,
        &db_client(host, panel),
        "SELECT @@GLOBAL.collation_server, @@GLOBAL.sql_mode, @@version",
    )
    .and_then(|rows| rows.into_iter().next());
    let (database_collation, database_mode) = match row.as_deref() {
        Some([collation, mode, version]) if version.contains("MariaDB") => {
            (Some(collation.clone()), Some(mode.clone()))
        }
        _ => (None, None),
    };
    ServerFacts {
        hostname,
        nameservers: Some(nameservers),
        admin_email: Some(admin_email),
        upload_mb,
        database_collation,
        database_mode,
    }
}

/// `names` as xPanel saves name servers, or None when one is no host name or stands twice.
fn name_servers(names: &[String]) -> Option<Vec<String>> {
    let names: Vec<String> = names
        .iter()
        .map(|n| validate_domain_name(n.trim_end_matches('.')).ok())
        .collect::<Option<_>>()?;
    let once = names
        .iter()
        .enumerate()
        .all(|(i, n)| !names[..i].contains(n));
    (once && !names.is_empty()).then_some(names)
}

/// The largest upload any web server or PHP settings file allows, in MiB rounded up. A limit
/// that is off, or above xPanel's largest, gives xPanel's largest and says so.
fn largest_upload(host: &dyn Host, panel: Panel, notices: &mut Vec<Notice>) -> Option<u64> {
    let mut largest: Option<(Limit, String)> = None;
    let mut files = 0;
    // DirectAdmin keeps the pools of its accounts, and what their sites set, with its own records.
    let own = match panel {
        Panel::Directadmin => ["php", "domains"]
            .map(|folder| format!("{}/*/{folder}", directadmin::users(host)))
            .to_vec(),
        _ => Vec::new(),
    };
    let own: Vec<&str> = own.iter().map(String::as_str).collect();
    let roots = existing(host, WEB_ROOTS.iter())
        .into_iter()
        .map(|p| (p, true))
        .chain(
            existing(host, PHP_ROOTS.iter().chain(&own))
                .into_iter()
                .map(|p| (p, false)),
        );
    for (root, every_file) in roots {
        walk(host, &root, WALK_DEPTH, &mut files, &mut |path| {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !every_file && !name.ends_with(".ini") && !name.ends_with(".conf") {
                return;
            }
            let Some(text) = path.to_str().and_then(|p| read_text(host, p)) else {
                return;
            };
            for limit in text.lines().filter_map(upload_limit) {
                if largest.as_ref().is_none_or(|(l, _)| limit > *l) {
                    largest = Some((limit, path.display().to_string()));
                }
            }
        });
    }
    let (limit, file) = largest?;
    let mb = match limit {
        Limit::Off => {
            notices.push(notice(
                "upload-limit-off",
                format!("the old server set no upload limit; xPanel's server settings take its largest, {MAX_UPLOAD_MB} MiB"),
                Some(&file),
            ));
            return Some(MAX_UPLOAD_MB);
        }
        Limit::Bytes(b) => b.div_ceil(1 << 20).max(1),
    };
    if mb > MAX_UPLOAD_MB {
        notices.push(notice(
            "upload-limit-capped",
            format!("the old server allowed uploads of {mb} MiB; xPanel's server settings take its largest, {MAX_UPLOAD_MB} MiB"),
            Some(&file),
        ));
        return Some(MAX_UPLOAD_MB);
    }
    Some(mb)
}

/// Every regular file below `path` (or `path` itself), links not followed, up to a depth and a
/// count of files.
fn walk(
    host: &dyn Host,
    path: &Path,
    depth: usize,
    files: &mut usize,
    each: &mut dyn FnMut(&Path),
) {
    let Ok(meta) = std::fs::symlink_metadata(host.path(path)) else {
        return;
    };
    if meta.is_file() && meta.len() <= FILE_BYTES && *files < WALK_FILES {
        *files += 1;
        each(path);
    } else if meta.is_dir() && depth > 0 {
        let Some(dir) = path.to_str() else { return };
        for (name, _) in list_dir(host, dir).unwrap_or_default() {
            walk(host, &path.join(name), depth - 1, files, each);
        }
    }
}

/// An upload limit as a settings line sets it; `Off` sorts above every size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Limit {
    Bytes(u64),
    Off,
}

/// The limit a line of nginx (`client_max_body_size`), Apache (`LimitRequestBody`), LiteSpeed
/// (`maxReqBodySize`) or PHP (`upload_max_filesize`, `post_max_size`, as `php.ini`, a pool's
/// `php_admin_value[...]` or Apache's `php_value ...` sets them) sets.
fn upload_limit(line: &str) -> Option<Limit> {
    let line = line.trim();
    if line.starts_with(['#', ';']) {
        return None;
    }
    let flat = line.replace(['[', ']', '=', ';', '"', '\''], " ");
    let words: Vec<&str> = flat.split_whitespace().collect();
    let (name, value) = match words.as_slice() {
        ["php_admin_value" | "php_value", name, value, ..] | [name, value, ..] => (*name, *value),
        _ => return None,
    };
    let name = name.to_ascii_lowercase();
    let bytes = match name.as_str() {
        "client_max_body_size" | "maxreqbodysize" | "upload_max_filesize" | "post_max_size" => {
            size(value)?
        }
        "limitrequestbody" => value.parse().ok()?,
        _ => return None,
    };
    match bytes {
        // PHP takes an upload_max_filesize of 0 as no upload at all, the others as no limit.
        0 if name == "upload_max_filesize" => None,
        0 => Some(Limit::Off),
        b => Some(Limit::Bytes(b)),
    }
}

/// `1024`, `100k`, `100M` or `1G`, in bytes.
fn size(value: &str) -> Option<u64> {
    let (digits, unit) = match value.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((i, _)) => value.split_at(i),
        None => (value, ""),
    };
    let n: u64 = digits.parse().ok()?;
    let shift = match unit.to_ascii_lowercase().as_str() {
        "" => 0,
        "k" => 10,
        "m" => 20,
        "g" => 30,
        _ => return None,
    };
    n.checked_mul(1 << shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_servers_upload_line_is_read_in_bytes() {
        let at = |l: &str| upload_limit(l);
        assert_eq!(
            at("\tclient_max_body_size            1024m;"),
            Some(Limit::Bytes(1 << 30))
        );
        assert_eq!(at("client_max_body_size 0;"), Some(Limit::Off));
        assert_eq!(
            at("LimitRequestBody 52428800"),
            Some(Limit::Bytes(50 << 20))
        );
        assert_eq!(
            at("upload_max_filesize = 100M"),
            Some(Limit::Bytes(100 << 20))
        );
        assert_eq!(at("post_max_size=2G"), Some(Limit::Bytes(2 << 30)));
        assert_eq!(at("upload_max_filesize = 0"), None);
        assert_eq!(
            at("php_admin_value[upload_max_filesize] = 256M"),
            Some(Limit::Bytes(256 << 20))
        );
        assert_eq!(
            at("    php_value post_max_size 64M"),
            Some(Limit::Bytes(64 << 20))
        );
        assert_eq!(at("  maxReqBodySize 2047M"), Some(Limit::Bytes(2047 << 20)));
        for none in [
            "; upload_max_filesize = 9G",
            "# client_max_body_size 9g;",
            "memory_limit = 9G",
            "post_max_size = lots",
        ] {
            assert_eq!(at(none), None, "{none}");
        }
        assert!(Limit::Off > Limit::Bytes(u64::MAX));
    }
}
