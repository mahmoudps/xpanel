//! Domain validation grammars (`domain`, `username`, `path`, `email`, `ip`, `cidr`, `port`, UUIDs)
//! matching `packages/core/src/rules/{naming,domains,firewall,ip-pool,account-fields,check}.ts`
//! and `packages/core/src/schemas.ts`.

use crate::rules::{
    DB_NAME_MAX, DB_USER_MAX, DOMAIN_LABEL_MAX, DOMAIN_MAX, EMAIL_LOCAL_MAX, EMAIL_MAX,
    NameValidator, USERNAME_MAX, invalid,
};
use crate::{DomainKind, ErrorCode, Result, XpanelError};
use ipnet::IpNet;
use regex::Regex;
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;
use std::sync::OnceLock;
use time::Date;
use url::Url;

pub const MAX_PATH: usize = 4096;
/// The highest value of the largest upload to a site, in MiB.
pub const MAX_UPLOAD_MB: u64 = 10_240;
/// The PHP settings that bound an upload, the whole request first: a file is part of it, so its
/// size is never the larger one.
pub const UPLOAD_SIZE_DIRECTIVES: [&str; 2] = ["post_max_size", "upload_max_filesize"];
pub const RAW_DOMAIN_INPUT_MAX: usize = 1024;
pub const MIN_ARGON2_MEMORY_KIB: u64 = 65_536;

pub const RESERVED_USERNAMES: &[&str] = &[
    // panel and competitors
    "xpanel",
    "xwhm",
    "xmail",
    "cpanel",
    "whm",
    "webmail",
    "plesk",
    "aapanel",
    "bt",
    "directadmin",
    // generic / role
    "root",
    "toor",
    "admin",
    "administrator",
    "all",
    "test",
    "www",
    "wwwdata",
    "web",
    "webmaster",
    "hostmaster",
    "postmaster",
    "abuse",
    "noc",
    "security",
    "support",
    "info",
    "nobody",
    "nogroup",
    "nfsnobody",
    "anonymous",
    "guest",
    "default",
    "public",
    "system",
    "virtfs",
    "shared",
    // fixed API path segments under /api/accounts/
    "health",
    // debian/rhel base users
    "bin",
    "daemon",
    "sys",
    "sync",
    "games",
    "man",
    "lp",
    "mail",
    "news",
    "uucp",
    "proxy",
    "backup",
    "list",
    "irc",
    "gnats",
    "operator",
    "halt",
    "shutdown",
    "adm",
    "ftp",
    "ftpuser",
    "sshd",
    "ssh",
    "messagebus",
    "dbus",
    "polkitd",
    "syslog",
    "uuidd",
    "tss",
    "landscape",
    "pollinate",
    "usbmux",
    "dnsmasq",
    "avahi",
    "rpc",
    "rpcuser",
    "chrony",
    "ntp",
    "sssd",
    "tcpdump",
    "unbound",
    "nscd",
    "saslauth",
    "lxd",
    "ubuntu",
    "centos",
    "rocky",
    "alma",
    "almalinux",
    "cloud",
    "ec2user",
    "vagrant",
    "dhcpcd",
    "fwupd",
    "setroubleshoot",
    "libstoragemgmt",
    "clevis",
    "geoclue",
    "pipewire",
    "pesign",
    "saned",
    "colord",
    "rtkit",
    "gdm",
    "cups",
    "gopher",
    "utempter",
    "wireshark",
    "pcap",
    "sgx",
    "stapusr",
    "stapdev",
    "stapsys",
    // package managers
    "dnf",
    "yum",
    "rpm",
    "dpkg",
    // privileged or sensitive groups
    "sudo",
    "wheel",
    "staff",
    "users",
    "shadow",
    "utmp",
    "tty",
    "disk",
    "kmem",
    "mem",
    "dialout",
    "dip",
    "fax",
    "voice",
    "cdrom",
    "floppy",
    "tape",
    "audio",
    "video",
    "plugdev",
    "netdev",
    "input",
    "kvm",
    "render",
    "docker",
    "lxc",
    "libvirt",
    "qemu",
    "lpadmin",
    "printadmin",
    "sambashare",
    "crontab",
    "cron",
    "at",
    "mlocate",
    "lock",
    "src",
    "sasl",
    "ssl",
    "certs",
    "systemd",
    "journal",
    "apt",
    "snap",
    "snapd",
    // services the panel installs or talks to
    "mysql",
    "mariadb",
    "postgres",
    "postgresql",
    "redis",
    "valkey",
    "memcache",
    "memcached",
    "nginx",
    "apache",
    "apache2",
    "httpd",
    "litespeed",
    "lsadm",
    "lsws",
    "openlitespeed",
    "postfix",
    "postdrop",
    "dovecot",
    "dovenull",
    "vmail",
    "mailnull",
    "smmsp",
    "exim",
    "opendkim",
    "opendmarc",
    "rspamd",
    "spamd",
    "clamav",
    "clamupdate",
    "clamscan",
    "amavis",
    "mailman",
    "named",
    "bind",
    "pdns",
    "powerdns",
    "proftpd",
    "pureftpd",
    "vsftpd",
    "modsec",
    "php",
    "phpfpm",
    "fpm",
    "node",
    "python",
    "acme",
    "letsencrypt",
    "certbot",
    "squid",
    "haproxy",
    "varnish",
    "ldap",
    "nslcd",
    "git",
    "containerd",
    "podman",
    // `<username>_schema` would name a MariaDB system schema
    "information",
    "performance",
];

pub const RESERVED_USERNAME_PREFIXES: &[&str] = &["systemd", "test", "xpanel", "xwhm", "xmail"];

pub const RESERVED_TLDS: &[&str] = &[
    "localhost",
    "localdomain",
    "local",
    "invalid",
    "onion",
    "arpa",
];

pub const MARIADB_SYSTEM_SCHEMAS: &[&str] =
    &["mysql", "information_schema", "performance_schema", "sys"];
/// `root` and `mysql` sign in over the socket, `PUBLIC` is the role of everyone and Debian's
/// packages sign in as the last one. No name the panel holds is one of them.
const MARIADB_ACCOUNTS: &[&str] = &["root", "mysql", "public", "debian-sys-maint"];
/// The heads of the users MariaDB and MySQL make for themselves (`mariadb.sys`) and of the panel's
/// sign-ons to phpMyAdmin. A name that ends in `.definer` runs the views of a database.
const MARIADB_ACCOUNT_HEADS: &[&str] = &["mariadb.", "mysql.", "xpsso-"];
/// No new user takes this name; one saved before that rule stays readable.
const MARIADB_EVENT_SCHEDULER: &str = "event_scheduler";

pub const PROTECTED_HOME_DIRS: &[&str] = &["mail", "etc", "tmp", "logs", "ssl", "backups"];

pub const SYSTEM_TOP_DIRS: &[&str] = &[
    "bin", "boot", "dev", "etc", "lib", "lib32", "lib64", "libx32", "opt", "proc", "root", "run",
    "sbin", "snap", "sys", "tmp", "usr",
];

pub const SYSTEM_VAR_DIRS: &[&str] =
    &["cache", "lib", "lock", "log", "mail", "run", "spool", "tmp"];

/// The MariaDB privileges an account may hold on its own databases.
pub const MARIADB_PRIVILEGES: &[&str] = &[
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "CREATE",
    "DROP",
    "INDEX",
    "ALTER",
    "CREATE TEMPORARY TABLES",
    "LOCK TABLES",
    "EXECUTE",
    "CREATE VIEW",
    "SHOW VIEW",
    "CREATE ROUTINE",
    "ALTER ROUTINE",
    "EVENT",
    "TRIGGER",
    "REFERENCES",
];

// ---- Control characters & UUIDs -------------------------------------------------------------

/// C0/C1 controls, line separators, bidi embeddings/overrides/isolates, and BOM.
pub fn has_control_chars(s: &str) -> bool {
    s.chars().any(|c| {
        let code = c as u32;
        code <= 0x1f
            || (0x7f..=0x9f).contains(&code)
            || (0x2028..=0x202e).contains(&code)
            || (0x2066..=0x2069).contains(&code)
            || code == 0xfeff
    })
}

pub fn is_uuid(v: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")
            .expect("valid uuid regex")
    });
    re.is_match(v)
}

pub fn assert_id(v: &str, what: &str) -> Result<String> {
    if is_uuid(v) {
        Ok(v.to_ascii_lowercase())
    } else {
        let mut detail = std::collections::BTreeMap::new();
        detail.insert(
            "what".to_string(),
            serde_json::Value::String(what.to_string()),
        );
        Err(XpanelError::with_detail(
            ErrorCode::Validation,
            format!("invalid {what}"),
            detail,
        ))
    }
}

/// A DNS name or an IPv4 address, as the source host of a fetch.
pub fn is_source_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host.starts_with('-') {
        return false;
    }
    if host.parse::<std::net::Ipv4Addr>().is_ok() {
        return true;
    }
    let labels: Vec<&str> = host.split('.').collect();
    labels.len() >= 2
        && labels.iter().all(|l| {
            (1..=63).contains(&l.len())
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !l.starts_with('-')
                && !l.ends_with('-')
        })
        && labels
            .last()
            .is_some_and(|t| t.len() >= 2 && t.bytes().all(|b| b.is_ascii_alphabetic()))
}

/// `SHA256:` and 43 base64 characters, as `ssh-keygen -l -E sha256` prints it.
pub fn is_host_key_fingerprint(value: &str) -> bool {
    value.strip_prefix("SHA256:").is_some_and(|rest| {
        let rest = rest.strip_suffix('=').unwrap_or(rest);
        rest.len() == 43
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
    })
}

/// A cPanel user name as pkgacct takes it.
pub fn is_cpanel_user(value: &str) -> bool {
    let b = value.as_bytes();
    (1..=16).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

// ---- Username & Principal Username ----------------------------------------------------------

pub fn validate_username(name: &str) -> Result<String> {
    if name.is_empty() {
        return Err(invalid("username is required"));
    }
    if name.len() > USERNAME_MAX {
        return Err(invalid(format!(
            "username must be at most {USERNAME_MAX} characters"
        )));
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_lowercase()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        return Err(invalid(
            "username must be lowercase letters and digits and start with a letter",
        ));
    }
    if RESERVED_USERNAMES.contains(&name) {
        return Err(invalid(format!("username \"{name}\" is reserved")));
    }
    if let Some(prefix) = RESERVED_USERNAME_PREFIXES
        .iter()
        .find(|p| name.starts_with(*p))
    {
        return Err(invalid(format!(
            "usernames may not start with \"{prefix}\""
        )));
    }
    Ok(name.to_string())
}

pub fn assert_principal_username(v: &str) -> Result<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re =
        RE.get_or_init(|| Regex::new(r"^[a-z][a-z0-9_-]{0,31}$").expect("valid principal regex"));
    if re.is_match(v) {
        Ok(v.to_string())
    } else {
        Err(invalid(
            "invalid username: lowercase letters, digits, \"_\" or \"-\", starting with a letter, at most 32",
        ))
    }
}

// ---- Domain & IDNA validation ---------------------------------------------------------------

/// The name behind a label, `label` being what follows its `xn--`; None when it is no punycode.
/// Every crate reads a label by this one rule.
pub fn decode_punycode(label: &str) -> Option<String> {
    idna::punycode::decode_to_string(label)
}

fn to_ascii_host(host: &str) -> Option<String> {
    let url_str = format!("http://{host}/");
    let parsed = Url::parse(&url_str).ok()?;
    parsed.host_str().map(str::to_string)
}

fn is_idna_dot(c: char) -> bool {
    matches!(c, '\u{3002}' | '\u{ff0e}' | '\u{ff61}')
}

fn assert_typed_as_stored(input: &str, ascii: &str) -> Result<()> {
    let mut normalized_typed = String::with_capacity(input.len());
    for c in input.chars() {
        if is_idna_dot(c) {
            normalized_typed.push('.');
        } else {
            for lc in c.to_lowercase() {
                normalized_typed.push(lc);
            }
        }
    }
    let typed_str = normalized_typed
        .strip_suffix('.')
        .unwrap_or(&normalized_typed);
    let typed: Vec<&str> = typed_str.split('.').collect();

    let stored_str = ascii.strip_suffix('.').unwrap_or(ascii);
    let stored: Vec<&str> = stored_str.split('.').collect();

    if typed.len() != stored.len() {
        return Err(invalid(
            "domain name contains invisible or compatibility characters that IDNA would change; type the name as registered",
        ));
    }
    for (s_label, t_label) in stored.iter().zip(typed.iter()) {
        if s_label == t_label {
            continue;
        }
        if let Some(puny) = s_label.strip_prefix("xn--")
            && let Some(decoded) = decode_punycode(puny)
            && decoded == *t_label
        {
            continue;
        }
        return Err(invalid(
            "domain name contains invisible or compatibility characters that IDNA would change; type the name as registered",
        ));
    }
    Ok(())
}

pub fn validate_domain_name(input: &str) -> Result<String> {
    if input.is_empty() {
        return Err(invalid("domain name is required"));
    }
    if input.len() > RAW_DOMAIN_INPUT_MAX {
        return Err(invalid("domain name is too long"));
    }
    if input.chars().any(|c| {
        let code = c as u32;
        code <= 0x20 || code == 0x7f
    }) {
        return Err(invalid(
            "domain name contains whitespace or control characters",
        ));
    }
    if input.contains('*') {
        return Err(invalid(
            "wildcards are not allowed here; use a wildcard name",
        ));
    }
    // ASCII outside letters, digits, dot, hyphen is never legal, even mixed with Unicode.
    if input.chars().any(|c| {
        let code = c as u32;
        (0x21..=0x2c).contains(&code)
            || code == 0x2f
            || (0x3a..=0x40).contains(&code)
            || (0x5b..=0x60).contains(&code)
            || (0x7b..=0x7e).contains(&code)
    }) {
        return Err(invalid("domain name contains invalid characters"));
    }

    let mut name = if !input.is_ascii() {
        let ascii = to_ascii_host(input)
            .ok_or_else(|| invalid("domain name is not a valid internationalized name"))?;
        assert_typed_as_stored(input, &ascii)?;
        ascii
    } else {
        input.to_string()
    };

    name.make_ascii_lowercase();
    if name.ends_with('.') {
        name.pop();
    }
    if name.is_empty() || name.len() > DOMAIN_MAX {
        return Err(invalid(format!(
            "domain name must be 1..{DOMAIN_MAX} characters"
        )));
    }

    let labels: Vec<&str> = name.split('.').collect();
    if labels.len() < 2 {
        return Err(invalid(
            "domain name must be fully qualified (at least two labels)",
        ));
    }

    static LABEL_RE: OnceLock<Regex> = OnceLock::new();
    static TLD_RE: OnceLock<Regex> = OnceLock::new();
    let label_re = LABEL_RE
        .get_or_init(|| Regex::new(r"^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$").expect("valid label re"));
    let tld_re = TLD_RE.get_or_init(|| {
        Regex::new(r"^(?:[a-z]{2,63}|xn--[a-z0-9-]{1,59})$").expect("valid tld re")
    });

    let mut has_punycode = false;
    for label in &labels {
        if label.is_empty() {
            return Err(invalid("domain contains an empty label"));
        }
        if label.len() > DOMAIN_LABEL_MAX {
            return Err(invalid(format!(
                "domain label exceeds {DOMAIN_LABEL_MAX} characters"
            )));
        }
        if !label_re.is_match(label) {
            return Err(invalid(
                "domain labels may contain only a-z, 0-9 and inner hyphens",
            ));
        }
        if label.len() >= 4 && &label.as_bytes()[2..4] == b"--" && !label.starts_with("xn--") {
            return Err(invalid(
                "labels with \"--\" in positions 3-4 are reserved for IDNA",
            ));
        }
        if let Some(puny) = label.strip_prefix("xn--") {
            has_punycode = true;
            if decode_punycode(puny).is_none() {
                return Err(invalid("domain contains an invalid punycode label"));
            }
        }
    }

    let tld = labels.last().copied().unwrap_or("");
    if tld.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid(
            "IP addresses and numeric top-level labels are not domain names",
        ));
    }
    if !tld_re.is_match(tld) {
        return Err(invalid(
            "the top-level label must be letters or an xn-- IDN label",
        ));
    }
    if RESERVED_TLDS.contains(&tld) {
        return Err(invalid(format!(
            "\".{tld}\" is a special-use name and cannot be hosted"
        )));
    }
    if has_punycode && to_ascii_host(&name).as_deref() != Some(name.as_str()) {
        return Err(invalid("domain contains an invalid punycode label"));
    }

    Ok(name)
}

pub fn validate_wildcard_name(input: &str) -> Result<String> {
    let Some(rest) = input.strip_prefix("*.") else {
        return Err(invalid("wildcard name must look like *.example.com"));
    };
    let base = validate_domain_name(rest)?;
    let name = format!("*.{base}");
    if name.len() > DOMAIN_MAX {
        return Err(invalid(format!(
            "wildcard name exceeds {DOMAIN_MAX} characters"
        )));
    }
    Ok(name)
}

pub fn normalize_host(host: &str) -> Option<String> {
    if host.is_empty() || host.len() > 300 {
        return None;
    }
    static PORT_TAIL_RE: OnceLock<Regex> = OnceLock::new();
    let re = PORT_TAIL_RE.get_or_init(|| Regex::new(r":\d{1,5}$").expect("valid port tail re"));
    let bare = re.replace(host, "");
    validate_domain_name(bare.as_ref()).ok()
}

// ---- Database Names & Email Logins ----------------------------------------------------------

fn grant_pattern_length(name: &str) -> usize {
    name.len() + name.bytes().filter(|&b| b == b'_').count()
}

fn assert_db_name_fits(name: &str) -> Result<String> {
    if grant_pattern_length(name) > DB_NAME_MAX {
        return Err(invalid(format!(
            "database name exceeds {DB_NAME_MAX} characters (each \"_\" counts twice because GRANT stores it escaped)"
        )));
    }
    if MARIADB_SYSTEM_SCHEMAS
        .iter()
        .any(|s| s.eq_ignore_ascii_case(name))
    {
        return Err(invalid(format!("\"{name}\" is a MariaDB system schema")));
    }
    Ok(name.to_string())
}

pub fn db_name(username: &str, suffix: &str) -> Result<String> {
    let user = validate_username(username)?;
    if suffix.is_empty() {
        return Err(invalid("database name suffix is required"));
    }
    static SUFFIX_RE: OnceLock<Regex> = OnceLock::new();
    let re = SUFFIX_RE
        .get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_]*$").expect("valid suffix re"));
    if suffix.len() > DB_NAME_MAX || !re.is_match(suffix) {
        return Err(invalid(
            "database name suffix may contain only letters, digits and _, starting with a letter or digit",
        ));
    }
    assert_db_name_fits(&format!("{user}_{suffix}"))
}

pub fn db_user_name(username: &str, suffix: &str) -> Result<String> {
    let name = db_name(username, suffix)?;
    if name.len() > DB_USER_MAX {
        return Err(invalid(format!(
            "database user name exceeds {DB_USER_MAX} characters"
        )));
    }
    Ok(name)
}

pub fn assert_db_name_owned(username: &str, name: &str) -> Result<String> {
    let user = validate_username(username)?;
    let prefix = format!("{user}_");
    let Some(suffix) = name.strip_prefix(&prefix) else {
        return Err(invalid(format!(
            "database name must start with \"{prefix}\""
        )));
    };
    db_name(&user, suffix)
}

/// The GRANT pattern of one database, each `_` escaped. The name is one the panel can hold:
/// letters, digits, `_`, `-` and `.` after a letter or digit, and no system schema. It names files
/// too, so no two dots stand together and none ends it. Whose it is comes from the saved state: a
/// name made in the panel carries its account's prefix (`assert_db_name_owned`), a name that came
/// with an import or a transfer is as it was written.
pub fn db_grant_pattern(name: &str) -> Result<String> {
    let b = name.as_bytes();
    if b.is_empty()
        || !b[0].is_ascii_alphanumeric()
        || !b
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
        || name.contains("..")
        || name.ends_with('.')
    {
        return Err(invalid(
            "database name may contain only letters, digits, _, - and single dots, starting with a letter or digit",
        ));
    }
    let checked = assert_db_name_fits(name)?;
    Ok(checked.replace('_', "\\_"))
}

/// A MariaDB user name the panel can hold: a database name's letters within the user length,
/// and none of the accounts MariaDB and the panel make for themselves.
pub fn assert_mariadb_user_name(name: &str) -> Result<String> {
    db_grant_pattern(name)?;
    if name.len() > DB_USER_MAX {
        return Err(invalid(format!(
            "database user name exceeds {DB_USER_MAX} characters"
        )));
    }
    let low = name.to_ascii_lowercase();
    if MARIADB_ACCOUNTS.contains(&low.as_str())
        || MARIADB_ACCOUNT_HEADS.iter().any(|h| low.starts_with(h))
        || low.ends_with(".definer")
    {
        return Err(invalid(format!("{name} is an account of MariaDB itself")));
    }
    Ok(name.to_owned())
}

/// Whether a database or database user name that came from a source may stay as it was written.
/// A default MariaDB opens `test` and `test_...` to every user, and a head (the part before the
/// first `_`) that no account may take reads as a name of the panel or of the system; the event
/// scheduler shows under its own name in the process list. Such a name moves under the account's
/// prefix, like any other name this server has no room for.
pub fn mariadb_name_keeps(name: &str) -> bool {
    let head = name
        .split('_')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    !RESERVED_USERNAMES.contains(&head.as_str())
        && !RESERVED_USERNAME_PREFIXES.contains(&head.as_str())
        && !name.eq_ignore_ascii_case(MARIADB_EVENT_SCHEDULER)
}

pub fn validate_email_local_part(input: &str) -> Result<String> {
    if input.is_empty() {
        return Err(invalid("local part is required"));
    }
    if input.len() > EMAIL_LOCAL_MAX {
        return Err(invalid(format!(
            "local part exceeds {EMAIL_LOCAL_MAX} characters"
        )));
    }
    if input.bytes().any(|b| !(0x21..=0x7e).contains(&b)) {
        return Err(invalid(
            "local part may contain only ASCII letters, digits, \".\", \"_\" and \"-\"",
        ));
    }
    let local = input.to_ascii_lowercase();
    static LOCAL_RE: OnceLock<Regex> = OnceLock::new();
    let re = LOCAL_RE.get_or_init(|| {
        Regex::new(r"^[a-z0-9](?:[a-z0-9._-]*[a-z0-9_-])?$").expect("valid local re")
    });
    if !re.is_match(&local) {
        return Err(invalid(
            "local part may contain only a-z, 0-9, \".\", \"_\" and \"-\", and must start with a letter or digit",
        ));
    }
    if local.contains("..") {
        return Err(invalid("local part may not contain \"..\""));
    }
    Ok(local)
}

pub fn service_login(local: &str, domain: &str) -> Result<String> {
    let l = validate_email_local_part(local)?;
    let d = validate_domain_name(domain)?;
    let login = format!("{l}@{d}");
    if login.len() > EMAIL_MAX {
        return Err(invalid(format!("address exceeds {EMAIL_MAX} characters")));
    }
    Ok(login)
}

pub fn parse_service_login(login: &str) -> Result<(String, String)> {
    let Some(at) = login.rfind('@') else {
        return Err(invalid("login must be local@domain"));
    };
    if at == 0 || login.find('@') != Some(at) {
        return Err(invalid("login must be local@domain"));
    }
    let value = service_login(&login[..at], &login[at + 1..])?;
    let sep = value.find('@').expect("validated login has @");
    Ok((value[..sep].to_string(), value[sep + 1..].to_string()))
}

pub fn assert_email(v: &str, what: &str) -> Result<String> {
    let Some(at) = v.rfind('@') else {
        return Err(invalid(format!("invalid {what}: must be local@domain")));
    };
    if v.len() > EMAIL_MAX || at < 1 {
        return Err(invalid(format!("invalid {what}: must be local@domain")));
    }
    let local = &v[..at];
    static EMAIL_LOCAL_RE: OnceLock<Regex> = OnceLock::new();
    let re = EMAIL_LOCAL_RE
        .get_or_init(|| Regex::new(r"^[A-Za-z0-9._%+-]{1,64}$").expect("valid email local re"));
    if !re.is_match(local) || local.starts_with('.') || local.ends_with('.') || local.contains("..")
    {
        return Err(invalid(format!(
            "invalid {what}: unsupported characters in local part"
        )));
    }
    let domain = validate_domain_name(&v[at + 1..])?;
    Ok(format!("{local}@{domain}"))
}

/// Default `NameValidator` implementation backed by the canonical naming rules.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultNameValidator;

impl NameValidator for DefaultNameValidator {
    fn validate_username(&self, name: &str) -> Result<String> {
        validate_username(name)
    }

    fn validate_domain_name(&self, input: &str) -> Result<String> {
        validate_domain_name(input)
    }

    fn validate_wildcard_name(&self, input: &str) -> Result<String> {
        validate_wildcard_name(input)
    }

    fn validate_email_local_part(&self, input: &str) -> Result<String> {
        validate_email_local_part(input)
    }

    fn service_login(&self, local: &str, domain: &str) -> Result<String> {
        service_login(local, domain)
    }

    fn db_name(&self, username: &str, suffix: &str) -> Result<String> {
        db_name(username, suffix)
    }

    fn db_user_name(&self, username: &str, suffix: &str) -> Result<String> {
        db_user_name(username, suffix)
    }
}

// ---- Path & Home Validation -----------------------------------------------------------------

fn domain_segment_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_][A-Za-z0-9._-]*$").expect("valid segment re"))
}

fn config_segment_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_@+-][A-Za-z0-9._@+-]*$").expect("valid path seg re"))
}

fn home_root_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^/home[1-9]?[0-9]?$").expect("valid home root re"))
}

pub fn is_account_home(home: &str, username: &str) -> bool {
    let suffix = format!("/{username}");
    if !home.ends_with(&suffix) {
        return false;
    }
    let root = &home[..home.len() - suffix.len()];
    home_root_re().is_match(root)
}

fn assert_domain_segments(what: &str, segments: &[&str]) -> Result<()> {
    let re = domain_segment_re();
    for seg in segments {
        if !re.is_match(seg) || *seg == "." || *seg == ".." {
            return Err(invalid(format!("{what} contains an invalid path segment")));
        }
    }
    Ok(())
}

pub fn validate_home(home: &str, username: Option<&str>) -> Result<String> {
    if !home.starts_with('/') || home.len() > MAX_PATH {
        return Err(invalid("home must be an absolute path"));
    }
    let segments: Vec<&str> = home[1..].split('/').collect();
    if segments.len() < 2 {
        return Err(invalid("home must not be a top-level directory"));
    }
    assert_domain_segments("home", &segments)?;
    let top = segments[0];
    let second = segments.get(1).copied().unwrap_or("");
    if SYSTEM_TOP_DIRS.contains(&top) || (top == "var" && SYSTEM_VAR_DIRS.contains(&second)) {
        return Err(invalid("home may not be inside a system directory"));
    }
    if let Some(user) = username {
        let valid_user = validate_username(user)?;
        if segments.last().copied() != Some(valid_user.as_str()) {
            return Err(invalid("home must end with the account username"));
        }
    }
    Ok(home.to_string())
}

pub fn validate_doc_root(home_input: &str, doc_root: &str) -> Result<String> {
    let home = validate_home(home_input, None)?;
    if doc_root.is_empty() || doc_root.len() > MAX_PATH {
        return Err(invalid("document root is required"));
    }
    let rel = if doc_root.starts_with('/') {
        let prefix = format!("{home}/");
        doc_root
            .strip_prefix(&prefix)
            .ok_or_else(|| invalid("document root must be inside the account home"))?
    } else {
        doc_root
    };
    if rel.is_empty() || rel.ends_with('/') {
        return Err(invalid("document root must name a directory inside home"));
    }
    let segments: Vec<&str> = rel.split('/').collect();
    assert_domain_segments("document root", &segments)?;
    let first = segments[0];
    if PROTECTED_HOME_DIRS.contains(&first) {
        return Err(invalid(format!(
            "document root may not be inside \"{first}\""
        )));
    }
    Ok(format!("{home}/{}", segments.join("/")))
}

pub fn default_doc_root(
    home_input: &str,
    username: &str,
    kind: DomainKind,
    name: &str,
    addon_parent: Option<&str>,
    alias_of: Option<&str>,
) -> Result<String> {
    let home = validate_home(home_input, Some(username))?;
    let primary = format!("{home}/public_html");
    match kind {
        DomainKind::Primary => {
            validate_domain_name(name)?;
            Ok(primary)
        }
        DomainKind::Alias => {
            validate_domain_name(name)?;
            match alias_of {
                None => Ok(primary),
                Some(target) => validate_doc_root(&home, target),
            }
        }
        DomainKind::Addon | DomainKind::Subdomain => {
            let domain = validate_domain_name(name)?;
            match addon_parent {
                None | Some("") => Ok(format!("{home}/{domain}")),
                Some(parent) => validate_doc_root(&home, &format!("{parent}/{domain}")),
            }
        }
    }
}

pub fn assert_abs_path(v: &str, what: &str) -> Result<String> {
    if v.len() > 1024 || !v.starts_with('/') || v == "/" {
        return Err(invalid(format!(
            "invalid {what}: must be an absolute path below /"
        )));
    }
    let re = config_segment_re();
    if !v[1..].split('/').all(|seg| re.is_match(seg)) {
        return Err(invalid(format!(
            "invalid {what}: only A-Z a-z 0-9 . _ @ + - in segments; no empty, hidden or \"..\" segments"
        )));
    }
    Ok(v.to_string())
}

pub fn assert_rel_path(v: &str, what: &str) -> Result<String> {
    if v.is_empty() {
        return Ok(String::new());
    }
    if v.len() > 1024 || v.starts_with('/') {
        return Err(invalid(format!("invalid {what}: must be relative")));
    }
    let re = config_segment_re();
    if !v.split('/').all(|seg| re.is_match(seg)) {
        return Err(invalid(format!(
            "invalid {what}: only A-Z a-z 0-9 . _ @ + - in segments; no empty, hidden or \"..\" segments"
        )));
    }
    Ok(v.to_string())
}

// ---- IP, CIDR & Port Grammars ---------------------------------------------------------------

fn parse_ipv4_strict(s: &str) -> Option<Ipv4Addr> {
    // Reject leading zeros (e.g. 01.02.03.04) and invalid octets.
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut octets = [0u8; 4];
    for (idx, p) in parts.iter().enumerate() {
        if p.is_empty() || (p.len() > 1 && p.starts_with('0')) {
            return None;
        }
        if !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        octets[idx] = p.parse::<u8>().ok()?;
    }
    Some(Ipv4Addr::from(octets))
}

/// Parses an IPv4 or IPv6 literal. IPv4-mapped IPv6 (`::ffff:a.b.c.d`) normalizes to IPv4.
pub fn parse_ip(input: &str) -> Option<IpAddr> {
    if input.is_empty() || input.len() > 45 {
        return None;
    }
    if input.contains(':') {
        let v6 = Ipv6Addr::from_str(input).ok()?;
        if let Some(v4) = v6.to_ipv4_mapped() {
            return Some(IpAddr::V4(v4));
        }
        return Some(IpAddr::V6(v6));
    }
    parse_ipv4_strict(input).map(IpAddr::V4)
}

/// Parses `addr` or `addr/prefix`. Host bits must be zero.
pub fn parse_cidr(input: &str) -> Option<IpNet> {
    match input.split_once('/') {
        None => {
            let ip = parse_ip(input)?;
            let prefix = match ip {
                IpAddr::V4(_) => 32,
                IpAddr::V6(_) => 128,
            };
            IpNet::new(ip, prefix).ok()
        }
        Some((addr_part, prefix_part)) => {
            let ip = parse_ip(addr_part)?;
            // A mapped address written with an IPv6 prefix keeps v6 ambiguity; refuse it.
            if matches!(ip, IpAddr::V4(_)) && addr_part.contains(':') {
                return None;
            }
            if prefix_part.is_empty()
                || (prefix_part.len() > 1 && prefix_part.starts_with('0'))
                || !prefix_part.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            let prefix = prefix_part.parse::<u8>().ok()?;
            let max_prefix = match ip {
                IpAddr::V4(_) => 32,
                IpAddr::V6(_) => 128,
            };
            if prefix > max_prefix {
                return None;
            }
            let net = IpNet::new(ip, prefix).ok()?;
            if net.addr() != net.network() {
                return None;
            }
            Some(net)
        }
    }
}

pub fn format_cidr(net: &IpNet) -> String {
    match net {
        IpNet::V4(v4) => {
            if v4.prefix_len() == 32 {
                v4.addr().to_string()
            } else {
                v4.to_string()
            }
        }
        IpNet::V6(v6) => {
            if v6.prefix_len() == 128 {
                v6.addr().to_string()
            } else {
                v6.to_string()
            }
        }
    }
}

pub fn cidr_contains(net: &IpNet, ip: &IpAddr) -> bool {
    net.contains(ip)
}

pub fn canonical_ip(v: &str, what: &str) -> Result<(String, u8)> {
    let trimmed = v.trim();
    let parsed =
        parse_ip(trimmed).ok_or_else(|| invalid(format!("invalid IP address for {what}")))?;
    match parsed {
        IpAddr::V4(v4) => Ok((v4.to_string(), 4)),
        IpAddr::V6(v6) => Ok((v6.to_string(), 6)),
    }
}

pub fn assert_ipv4(v: &str, what: &str) -> Result<String> {
    if v.contains(':') {
        return Err(invalid(format!(
            "invalid {what}: must be a dotted-quad IPv4 address"
        )));
    }
    let Some(IpAddr::V4(v4)) = parse_ip(v) else {
        return Err(invalid(format!(
            "invalid {what}: must be a dotted-quad IPv4 address"
        )));
    };
    let canonical = v4.to_string();
    if canonical != v {
        return Err(invalid(format!(
            "invalid {what}: must be a dotted-quad IPv4 address"
        )));
    }
    Ok(canonical)
}

pub fn assert_ipv6(v: &str, what: &str) -> Result<String> {
    let (addr, ver) = canonical_ip(v, what)?;
    if ver != 6 {
        return Err(invalid(format!("{what} must be an IPv6 address")));
    }
    Ok(addr)
}

pub fn assert_ip(v: &str, what: &str) -> Result<String> {
    let ip = parse_ip(v).ok_or_else(|| invalid(format!("invalid {what}: not an IP address")))?;
    Ok(ip.to_string())
}

pub fn assert_cidr(v: &str, what: &str) -> Result<String> {
    let net = parse_cidr(v).ok_or_else(|| {
        invalid(format!(
            "invalid {what}: must be an IP address or a CIDR with zero host bits"
        ))
    })?;
    Ok(format_cidr(&net))
}

/// RFC 1918, RFC 6598 (`100.64.0.0/10`), and IPv6 ULA (`fc00::/7`).
pub fn is_private_address(raw: &str) -> bool {
    let Some(ip) = parse_ip(raw) else {
        return false;
    };
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            a == 10
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && b == 168)
                || (a == 100 && (64..=127).contains(&b))
        }
        IpAddr::V6(v6) => (v6.segments()[0] >> 9) == 0x7e,
    }
}

fn is_loopback_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.octets()[0] == 127,
        IpAddr::V6(v6) => *v6 == Ipv6Addr::LOCALHOST,
    }
}

fn is_unusable_forward_target(ip: &IpAddr) -> bool {
    if is_loopback_ip(ip) {
        return true;
    }
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            a == 0 || (a == 169 && b == 254) || a >= 224
        }
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            v6.is_unspecified() || (first >> 6) == 0x3fa || (first >> 8) == 0xff
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortRange {
    pub from: u16,
    pub to: u16,
}

pub fn parse_port_spec(input: &str) -> Option<PortRange> {
    static PORT_PART_RE: OnceLock<Regex> = OnceLock::new();
    let re =
        PORT_PART_RE.get_or_init(|| Regex::new(r"^[1-9]\d{0,4}$").expect("valid port part re"));
    let parts: Vec<&str> = input.split('-').collect();
    if parts.len() > 2 || !parts.iter().all(|p| re.is_match(p)) {
        return None;
    }
    let from = parts[0].parse::<u32>().ok()?;
    let to = parts[parts.len() - 1].parse::<u32>().ok()?;
    if from > 65_535 || to > 65_535 || (parts.len() == 2 && from >= to) {
        return None;
    }
    Some(PortRange {
        from: from as u16,
        to: to as u16,
    })
}

pub fn parse_forward_target(input: &str) -> Option<(IpAddr, u16)> {
    if input.len() > 64 {
        return None;
    }
    static FWD_RE: OnceLock<Regex> = OnceLock::new();
    let re = FWD_RE.get_or_init(|| {
        Regex::new(r"^(?:\[([0-9a-fA-F:.]+)\]|(\d{1,3}(?:\.\d{1,3}){3})):([1-9]\d{0,4})$")
            .expect("valid forward target re")
    });
    let caps = re.captures(input)?;
    let is_bracketed = caps.get(1).is_some();
    let addr_str = caps.get(1).or_else(|| caps.get(2)).map(|m| m.as_str())?;
    let port = caps.get(3)?.as_str().parse::<u32>().ok()?;
    if !(1..=65_535).contains(&port) {
        return None;
    }
    let ip = parse_ip(addr_str)?;
    if is_unusable_forward_target(&ip) {
        return None;
    }
    if is_bracketed && !matches!(ip, IpAddr::V6(_)) {
        return None;
    }
    Some((ip, port as u16))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamTarget {
    pub url: String,
    pub loopback_port: Option<u16>,
}

pub fn assert_upstream(v: &str) -> Result<UpstreamTarget> {
    static UPSTREAM_RE: OnceLock<Regex> = OnceLock::new();
    let re = UPSTREAM_RE.get_or_init(|| {
        Regex::new(
            r"^https?://([a-z0-9.-]+|\[[0-9a-f:]+\])(?::([0-9]{1,5}))?(/[A-Za-z0-9._~%/-]*)?$",
        )
        .expect("valid upstream re")
    });
    if v.len() > 512 {
        return Err(invalid("invalid upstream: like http://127.0.0.1:3000"));
    }
    let caps = re
        .captures(v)
        .ok_or_else(|| invalid("invalid upstream: like http://127.0.0.1:3000"))?;
    let port: u32 = match caps.get(2) {
        None => {
            if v.starts_with("https:") {
                443
            } else {
                80
            }
        }
        Some(m) => m.as_str().parse::<u32>().unwrap_or(0),
    };
    if !(1..=65_535).contains(&port) {
        return Err(invalid("invalid upstream: port must be 1..65535"));
    }
    let host_raw = caps.get(1).expect("group 1 exists").as_str();
    let host = host_raw.trim_start_matches('[').trim_end_matches(']');
    let ip = parse_ip(host);
    if ip.is_none() && host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return Err(invalid("invalid upstream: malformed IPv4 address"));
    }
    const FORBIDDEN: [&str; 7] = [
        "0.0.0.0/8",
        "169.254.0.0/16",
        "224.0.0.0/3",
        "::/128",
        "fe80::/10",
        "ff00::/8",
        "fd00:ec2::254",
    ];
    if let Some(ip_addr) = ip {
        for cidr_str in FORBIDDEN {
            if let Some(net) = parse_cidr(cidr_str)
                && cidr_contains(&net, &ip_addr)
            {
                return Err(invalid(
                    "invalid upstream: link-local, unspecified and multicast addresses are not allowed",
                ));
            }
        }
    }
    let is_loopback = ip.is_some_and(|ip_addr| {
        parse_cidr("127.0.0.0/8").is_some_and(|n| cidr_contains(&n, &ip_addr))
            || parse_cidr("::1").is_some_and(|n| cidr_contains(&n, &ip_addr))
    });
    Ok(UpstreamTarget {
        url: v.to_string(),
        loopback_port: if is_loopback || host == "localhost" {
            Some(port as u16)
        } else {
            None
        },
    })
}

// ---- Hashes, Text Lines, Names, SemVer, Dates, Privileges ----------------------------------

pub fn assert_sha256_hex(v: &str, what: &str) -> Result<String> {
    if v.len() == 64 && v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Ok(v.to_string())
    } else {
        Err(invalid(format!(
            "invalid {what}: must be 64 lowercase hex characters"
        )))
    }
}

pub fn assert_argon2_hash(v: &str) -> Result<String> {
    if v.len() > 512 {
        return Err(invalid(
            "invalid password hash: must be an argon2id PHC string",
        ));
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^\$argon2id\$v=19\$m=([1-9][0-9]{0,9}),t=([1-9][0-9]{0,9}),p=([1-9][0-9]{0,2})\$[A-Za-z0-9+/]{11,128}\$[A-Za-z0-9+/]{16,}$")
            .expect("valid argon2id regex")
    });
    let caps = re
        .captures(v)
        .ok_or_else(|| invalid("invalid password hash: must be an argon2id PHC string"))?;
    let m: u64 = caps[1]
        .parse()
        .map_err(|_| invalid("invalid password hash: must be an argon2id PHC string"))?;
    if m < MIN_ARGON2_MEMORY_KIB {
        return Err(invalid(format!(
            "invalid password hash: argon2id memory cost m must be at least {MIN_ARGON2_MEMORY_KIB} KiB (64 MiB)"
        )));
    }
    Ok(v.to_string())
}

pub fn assert_service_hash(v: &str) -> Result<String> {
    if v.is_empty()
        || v.len() > 512
        || v.chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == ':')
    {
        return Err(invalid(
            "invalid password hash: no whitespace, control characters or \":\"",
        ));
    }
    let lower = v.to_ascii_lowercase();
    if lower.starts_with("{argon2i}") || v.contains("$argon2i$") {
        return Err(invalid(
            "invalid password hash: argon2i is not permitted; use argon2id with m >= 65536",
        ));
    }
    static M_COST_RE: OnceLock<Regex> = OnceLock::new();
    let re =
        M_COST_RE.get_or_init(|| Regex::new(r"\$argon2id\$v=19\$m=([0-9]+),").expect("valid m re"));
    if let Some(caps) = re.captures(v)
        && let Ok(m) = caps[1].parse::<u64>()
        && m < MIN_ARGON2_MEMORY_KIB
    {
        return Err(invalid(format!(
            "invalid password hash: argon2id memory cost m must be at least {MIN_ARGON2_MEMORY_KIB} KiB (64 MiB)"
        )));
    }
    Ok(v.to_string())
}

pub fn assert_line(v: &str, max: usize, what: &str, allow_empty: bool) -> Result<String> {
    if !allow_empty && v.is_empty() {
        return Err(invalid(format!("invalid {what}: must not be empty")));
    }
    if v.chars().count() > max {
        return Err(invalid(format!("invalid {what}: at most {max} characters")));
    }
    if has_control_chars(v) {
        return Err(invalid(format!(
            "invalid {what}: control and bidi characters are not allowed"
        )));
    }
    Ok(v.to_string())
}

pub fn assert_name(v: &str, what: &str) -> Result<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE
        .get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9 ._-]{0,63}$").expect("valid name re"));
    if re.is_match(v) {
        Ok(v.to_string())
    } else {
        Err(invalid(format!(
            "invalid {what}: letters, digits, space . _ -; at most 64; starts with a letter or digit"
        )))
    }
}

pub fn assert_semver(v: &str, what: &str) -> Result<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$")
            .expect("valid semver re")
    });
    if v.len() <= 64 && re.is_match(v) {
        Ok(v.to_string())
    } else {
        Err(invalid(format!("{what} must be SemVer")))
    }
}

pub fn assert_utc_day(v: &str, what: &str) -> Result<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^\d{4}-\d{2}-\d{2}$").expect("valid day re"));
    let fmt = time::macros::format_description!("[year]-[month]-[day]");
    if re.is_match(v) && Date::parse(v, fmt).is_ok() {
        Ok(v.to_string())
    } else {
        Err(invalid(format!("{what} must be a YYYY-MM-DD day")))
    }
}

/// Database privileges as they are saved: upper case, each once, and `ALL PRIVILEGES` alone for every
/// one of them. A request may name them in any case, and `ALL` is short for `ALL PRIVILEGES`, as in SQL.
pub fn assert_db_privileges(privs: &[String]) -> Result<Vec<String>> {
    if privs.is_empty() {
        return Err(invalid("privileges must be a non-empty list"));
    }
    let mut all = false;
    let mut set = BTreeSet::new();
    for raw in privs {
        let name = raw.trim().to_ascii_uppercase();
        if name == "ALL" || name == "ALL PRIVILEGES" {
            all = true;
        } else if MARIADB_PRIVILEGES.contains(&name.as_str()) {
            set.insert(name);
        } else {
            return Err(invalid(format!("unknown privilege: {raw}")));
        }
    }
    Ok(if all {
        vec!["ALL PRIVILEGES".to_string()]
    } else {
        set.into_iter().collect()
    })
}

/// A literal IP address that routes on the public internet: no private, shared (100.64/10),
/// loopback, link-local, multicast or reserved range, and no IPv6 zone or IPv4-mapped form.
pub fn is_public_ip(raw: &str) -> bool {
    if raw.contains('%') {
        return false;
    }
    let Ok(ip) = raw.parse::<std::net::IpAddr>() else {
        return false;
    };
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            if o[0] == 0
                || o[0] == 10
                || o[0] == 127
                || (o[0] == 100 && (64..=127).contains(&o[1]))
                || (o[0] == 169 && o[1] == 254)
                || (o[0] == 172 && (16..=31).contains(&o[1]))
                || (o[0] == 192 && o[1] == 168)
                || (224..=255).contains(&o[0])
            {
                return false;
            }
            raw == v4.to_string()
        }
        std::net::IpAddr::V6(v6) => {
            if v6.is_unspecified() || v6.is_loopback() || v6.to_ipv4_mapped().is_some() {
                return false;
            }
            let seg = v6.segments();
            !((seg[0] & 0xfe00) == 0xfc00
                || (seg[0] & 0xffc0) == 0xfe80
                || (seg[0] & 0xff00) == 0xff00)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_punycode_label_may_hold_a_hyphen() {
        for (typed, stored) in [
            ("موقع-عربي.test", "xn----1mc0a4ab5cuyy.test"),
            ("سوق-غزة-الكبير.test", "xn-----dtdec5ccg8d1drl8bzb.test"),
            ("bücher-laden.test", "xn--bcher-laden-thb.test"),
            ("bücher.test", "xn--bcher-kva.test"),
        ] {
            assert_eq!(validate_domain_name(typed).unwrap(), stored);
            assert_eq!(validate_domain_name(stored).unwrap(), stored);
        }
        // Only basic characters, no end, and a hyphen at either end of the written label.
        for bad in ["xn--shop-", "xn--99999", "-shop", "shop-"] {
            assert!(
                validate_domain_name(&format!("{bad}.test")).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn database_privileges_have_one_saved_form() {
        let saved = |list: &[&str]| {
            assert_db_privileges(&list.iter().map(|p| (*p).to_string()).collect::<Vec<_>>())
        };
        for all in ["ALL", "all", " All Privileges "] {
            assert_eq!(saved(&["SELECT", all]).unwrap(), ["ALL PRIVILEGES"]);
        }
        assert_eq!(
            saved(&["update", "SELECT", "select"]).unwrap(),
            ["SELECT", "UPDATE"]
        );
        for refused in [&[][..], &["SUPER"], &["ALL", "SUPER"], &[""]] {
            assert!(saved(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn database_names_may_hold_capitals_but_not_the_username() {
        assert_eq!(db_name("alice", "ShopDB").unwrap(), "alice_ShopDB");
        assert_eq!(db_grant_pattern("alice_ShopDB").unwrap(), "alice\\_ShopDB");
        assert!(db_name("alice", "_x").is_err());
        assert!(db_name("alice", "Shop-DB").is_err());
        // A name that came with an import carries no account prefix.
        assert_eq!(db_grant_pattern("Alice_shop").unwrap(), "Alice\\_shop");
        assert_eq!(db_grant_pattern("wordpress").unwrap(), "wordpress");
    }

    #[test]
    fn a_mariadb_name_is_held_and_kept_by_one_rule_in_every_crate() {
        // The same names pass and fail in xpanel-core, xpanel-os and xpanel-state.
        let long = "a".repeat(65);
        for bad in [
            "",
            " wordpress",
            "wordpress ",
            "_x",
            "-shop",
            ".shop",
            "shop.",
            "shop..db",
            "a/b",
            "a`b",
            "MySQL",
            "sys",
            &long,
        ] {
            assert!(db_grant_pattern(bad).is_err(), "{bad:?}");
            assert!(assert_mariadb_user_name(bad).is_err(), "{bad:?}");
        }
        for held in [
            "wordpress",
            "psrc1_shop",
            "WP_Main",
            "9lives",
            "my-shop",
            "Stock-Cap.v2",
            "test_shop",
            "event_scheduler",
        ] {
            assert!(db_grant_pattern(held).is_ok(), "{held}");
            assert!(assert_mariadb_user_name(held).is_ok(), "{held}");
        }
        assert!(db_grant_pattern(&format!("a_{}", "b".repeat(61))).is_ok());
        assert!(db_grant_pattern(&format!("a_{}", "b".repeat(62))).is_err());
        assert!(assert_mariadb_user_name(&"a".repeat(32)).is_ok());
        for bad in [
            "root",
            "Mysql",
            "PUBLIC",
            "debian-sys-maint",
            "mariadb.sys",
            "mysql.session",
            "xpsso-1-ab",
            "my-shop.definer",
            &"a".repeat(33),
            &"a".repeat(40),
        ] {
            assert!(assert_mariadb_user_name(bad).is_err(), "{bad}");
        }
        for kept in [
            "wordpress",
            "psrc1_shop",
            "WP_Main",
            "testimonials",
            "eventscheduler",
            "my-shop",
            "Stock-Cap.v2",
        ] {
            assert!(mariadb_name_keeps(kept), "{kept}");
        }
        // `test` and `test_...` are open to every user of a default MariaDB; the others start
        // with a name no account may take, or are the event scheduler's.
        for folded in [
            "test",
            "TEST",
            "test_shop",
            "Test_Shop",
            "xpanel_data",
            "root_db",
            "mysql_backup",
            "systemd_x",
            "admin",
            "event_scheduler",
            "Event_Scheduler",
        ] {
            assert!(!mariadb_name_keeps(folded), "{folded}");
        }
    }
}
