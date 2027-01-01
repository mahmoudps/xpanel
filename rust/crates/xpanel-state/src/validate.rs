//! Pure desired-state, panel, security, and authority validators matching
//! `packages/state/src/validate-state.ts` and `packages/core/src/rules/*`.

use crate::atomic::{parse_iso_utc, sha256_hex};
use crate::types::*;
use crate::{AllocatedReferenceRecord, StateAuthorityMetadata};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use uuid::Uuid;
use xpanel_core::validation::{UPLOAD_SIZE_DIRECTIVES, assert_db_privileges};
use xpanel_core::{
    AccountStatus, ApacheMpm, DomainKind, EntryPoint, ErrorCode, Id, Limit, Result, SiteType,
    XpanelError,
};
use xpanel_os::validate::{
    DAV_PUBLIC_PORTS, MANAGEMENT_BACKEND_PORTS, MANAGEMENT_PUBLIC_PORTS, PHP_FROM_SOURCE,
    assert_function_names, assert_proxy_options, assert_site_options, assert_site_redirect,
    assert_site_upstream, sanitize_php_ini, validate_domain_index_files,
};

pub const MIN_ACCOUNT_UID: u32 = 20_000;
pub const MAX_ACCOUNT_UID: u32 = 60_000;
pub const USERNAME_MAX: usize = 16;
pub const DOMAIN_MAX: usize = 253;
pub const DOMAIN_LABEL_MAX: usize = 63;
pub const DB_NAME_MAX: usize = 64;
pub const DB_USER_MAX: usize = 32;
const MARIADB_SYSTEM_SCHEMAS: [&str; 4] =
    ["mysql", "information_schema", "performance_schema", "sys"];
/// `root` and `mysql` sign in over the socket, `PUBLIC` is the role of everyone and Debian's
/// packages sign in as the last one. No name the panel holds is one of them.
const MARIADB_ACCOUNTS: [&str; 4] = ["root", "mysql", "public", "debian-sys-maint"];
/// The heads of the users MariaDB and MySQL make for themselves (`mariadb.sys`) and of the panel's
/// sign-ons to phpMyAdmin. A name that ends in `.definer` runs the views of a database.
const MARIADB_ACCOUNT_HEADS: [&str; 3] = ["mariadb.", "mysql.", "xpsso-"];
/// No new user takes this name; one saved before that rule stays readable.
pub const MARIADB_EVENT_SCHEDULER: &str = "event_scheduler";
pub const EMAIL_LOCAL_MAX: usize = 64;
pub const EMAIL_MAX: usize = 254;
pub const MIN_ARGON2_MEMORY_KIB: u64 = 65_536;

pub const RESERVED_USERNAMES: &[&str] = &[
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
    "health",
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
    "dnf",
    "yum",
    "rpm",
    "dpkg",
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
pub const PROTECTED_HOME_DIRS: &[&str] = &["mail", "etc", "tmp", "logs", "ssl", "backups"];
pub const SYSTEM_TOP_DIRS: &[&str] = &[
    "bin", "boot", "dev", "etc", "lib", "lib32", "lib64", "libx32", "opt", "proc", "root", "run",
    "sbin", "snap", "sys", "tmp", "usr",
];
pub const SYSTEM_VAR_DIRS: &[&str] =
    &["cache", "lib", "lock", "log", "mail", "run", "spool", "tmp"];

pub const RESELLER_ACLS: &[&str] = &[
    "create-account",
    "edit-account",
    "suspend-account",
    "terminate-account",
    "change-plan",
    "manage-plans",
    "manage-feature-lists",
    "manage-dns",
    "manage-ssl",
    "change-password",
    "list-accounts",
    "allow-unlimited-plans",
    "allow-oversell",
    "transfer",
];

pub fn validation(msg: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, msg)
}

pub fn conflict(msg: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::Conflict, msg)
}

pub fn forbidden(msg: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::Forbidden, msg)
}

pub fn precondition(msg: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::PreconditionFailed, msg)
}

pub fn not_found(what: &str, id: &str) -> XpanelError {
    let mut detail = BTreeMap::new();
    detail.insert(
        "what".to_owned(),
        serde_json::Value::String(what.to_owned()),
    );
    detail.insert(
        "id".to_owned(),
        serde_json::Value::String(id.chars().take(128).collect()),
    );
    XpanelError::with_detail(ErrorCode::NotFound, format!("{what} not found"), detail)
}

pub fn has_unsafe_text_chars(s: &str) -> bool {
    s.chars().any(|c| {
        let code = c as u32;
        code <= 0x1f
            || (0x7f..=0x9f).contains(&code)
            || (0x2028..=0x202e).contains(&code)
            || (0x2066..=0x2069).contains(&code)
            || code == 0xfeff
    })
}

pub fn is_uuid(s: &str) -> bool {
    Uuid::parse_str(s).is_ok() && s.len() == 36
}

pub fn assert_id(s: &str, what: &str) -> Result<Id> {
    if is_uuid(s) {
        Ok(s.to_ascii_lowercase())
    } else {
        Err(validation(format!("invalid {what}")))
    }
}

pub fn assert_id_or_null(v: Option<&str>, what: &str) -> Result<Option<Id>> {
    match v {
        None => Ok(None),
        Some(s) => Ok(Some(assert_id(s, what)?)),
    }
}

pub fn assert_sha256_hex(s: &str, what: &str) -> Result<String> {
    if s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Ok(s.to_owned())
    } else {
        Err(validation(format!(
            "invalid {what}: must be 64 lowercase hex characters"
        )))
    }
}

pub fn assert_line(s: &str, max: usize, what: &str, allow_empty: bool) -> Result<String> {
    if !allow_empty && s.is_empty() {
        return Err(validation(format!("invalid {what}: must not be empty")));
    }
    if s.chars().count() > max {
        return Err(validation(format!(
            "invalid {what}: at most {max} characters"
        )));
    }
    if has_unsafe_text_chars(s) {
        return Err(validation(format!(
            "invalid {what}: control and bidi characters are not allowed"
        )));
    }
    Ok(s.to_owned())
}

pub fn assert_name(s: &str, what: &str) -> Result<String> {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return Err(validation(format!(
            "invalid {what}: letters, digits, space . _ -; at most 64; starts with a letter or digit"
        )));
    }
    if !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'.' | b'_' | b'-'))
    {
        return Err(validation(format!(
            "invalid {what}: letters, digits, space . _ -; at most 64; starts with a letter or digit"
        )));
    }
    Ok(s.to_owned())
}

pub fn validate_username(name: &str) -> Result<String> {
    if name.is_empty() || name.len() > USERNAME_MAX {
        return Err(validation(format!(
            "username must be 1..={USERNAME_MAX} characters"
        )));
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_lowercase()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        return Err(validation(
            "username must be lowercase letters and digits and start with a letter",
        ));
    }
    if RESERVED_USERNAMES.contains(&name) {
        return Err(validation(format!("username \"{name}\" is reserved")));
    }
    if let Some(prefix) = RESERVED_USERNAME_PREFIXES
        .iter()
        .find(|p| name.starts_with(**p))
    {
        return Err(validation(format!(
            "usernames may not start with \"{prefix}\""
        )));
    }
    Ok(name.to_owned())
}

pub fn validate_domain_name(input: &str) -> Result<String> {
    if input.is_empty() || input.len() > 1024 {
        return Err(validation(
            "domain name is required and must be <= 1024 chars",
        ));
    }
    if input.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(validation(
            "domain name contains whitespace or control characters",
        ));
    }
    if input.contains('*') {
        return Err(validation(
            "wildcards are not allowed here; use a wildcard name",
        ));
    }
    if !input.is_ascii() {
        return Err(validation(
            "domain name in state must be canonical ASCII/punycode",
        ));
    }
    if input
        .bytes()
        .any(|b| !b.is_ascii_alphanumeric() && b != b'.' && b != b'-')
    {
        return Err(validation("domain name contains invalid characters"));
    }
    let mut name = input.to_ascii_lowercase();
    if name.ends_with('.') {
        name.pop();
    }
    if name.is_empty() || name.len() > DOMAIN_MAX {
        return Err(validation(format!(
            "domain name must be 1..{DOMAIN_MAX} characters"
        )));
    }
    let labels: Vec<&str> = name.split('.').collect();
    if labels.len() < 2 {
        return Err(validation(
            "domain name must be fully qualified (at least two labels)",
        ));
    }
    for label in &labels {
        if label.is_empty() || label.len() > DOMAIN_LABEL_MAX {
            return Err(validation(format!(
                "domain label must be 1..={DOMAIN_LABEL_MAX} characters"
            )));
        }
        let lb = label.as_bytes();
        if !lb[0].is_ascii_alphanumeric()
            || !lb[lb.len() - 1].is_ascii_alphanumeric()
            || !lb.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        {
            return Err(validation(
                "domain labels may contain only a-z, 0-9 and inner hyphens",
            ));
        }
        if label.len() >= 4 && &label.as_bytes()[2..4] == b"--" && !label.starts_with("xn--") {
            return Err(validation(
                "labels with \"--\" in positions 3-4 are reserved for IDNA",
            ));
        }
        if let Some(rest) = label.strip_prefix("xn--")
            && xpanel_core::validation::decode_punycode(rest).is_none()
        {
            return Err(validation("domain contains an invalid punycode label"));
        }
    }
    let tld = labels[labels.len() - 1];
    if tld.bytes().all(|b| b.is_ascii_digit()) {
        return Err(validation(
            "IP addresses and numeric top-level labels are not domain names",
        ));
    }
    let valid_tld = if let Some(rest) = tld.strip_prefix("xn--") {
        !rest.is_empty() && rest.len() <= 59
    } else {
        (2..=63).contains(&tld.len()) && tld.bytes().all(|b| b.is_ascii_lowercase())
    };
    if !valid_tld {
        return Err(validation(
            "the top-level label must be letters or an xn-- IDN label",
        ));
    }
    if RESERVED_TLDS.contains(&tld) {
        return Err(validation(format!(
            "\".{tld}\" is a special-use name and cannot be hosted"
        )));
    }
    Ok(name)
}

pub fn validate_wildcard_name(input: &str) -> Result<String> {
    let Some(rest) = input.strip_prefix("*.") else {
        return Err(validation("wildcard name must look like *.example.com"));
    };
    let base = validate_domain_name(rest)?;
    let full = format!("*.{base}");
    if full.len() > DOMAIN_MAX {
        return Err(validation(format!(
            "wildcard name exceeds {DOMAIN_MAX} characters"
        )));
    }
    Ok(full)
}

pub fn validate_email_local_part(input: &str) -> Result<String> {
    if input.is_empty() || input.len() > EMAIL_LOCAL_MAX {
        return Err(validation(format!(
            "local part must be 1..={EMAIL_LOCAL_MAX} characters"
        )));
    }
    if input.bytes().any(|b| !(0x21..=0x7e).contains(&b)) {
        return Err(validation(
            "local part may contain only ASCII letters, digits, \".\", \"_\" and \"-\"",
        ));
    }
    let local = input.to_ascii_lowercase();
    let lb = local.as_bytes();
    if !(lb[0].is_ascii_lowercase() || lb[0].is_ascii_digit())
        || !(lb[lb.len() - 1].is_ascii_lowercase()
            || lb[lb.len() - 1].is_ascii_digit()
            || lb[lb.len() - 1] == b'_'
            || lb[lb.len() - 1] == b'-')
        || !lb.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
        || local.contains("..")
    {
        return Err(validation(
            "local part may contain only a-z, 0-9, \".\", \"_\" and \"-\", and must start with a letter or digit",
        ));
    }
    Ok(local)
}

pub fn service_login(local: &str, domain: &str) -> Result<String> {
    let login = format!(
        "{}@{}",
        validate_email_local_part(local)?,
        validate_domain_name(domain)?
    );
    if login.len() > EMAIL_MAX {
        return Err(validation(format!(
            "address exceeds {EMAIL_MAX} characters"
        )));
    }
    Ok(login)
}

pub fn parse_service_login(login: &str) -> Result<(String, String)> {
    let Some((local, domain)) = login.split_once('@') else {
        return Err(validation("login must be local@domain"));
    };
    if domain.contains('@') || local.is_empty() {
        return Err(validation("login must be local@domain"));
    }
    let canonical = service_login(local, domain)?;
    let (l, d) = canonical.split_once('@').expect("canonical has @");
    Ok((l.to_owned(), d.to_owned()))
}

/// The second name of an FTP login. It has no `@`, so it is never the address of another login.
pub fn validate_ftp_login(name: &str) -> Result<String> {
    if name.len() > EMAIL_LOCAL_MAX
        || !name.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(validation(
            "invalid FTP name: letters, digits, . _ -; at most 64; starts with a letter or digit",
        )
        .on_field("ftpLogin"));
    }
    // The reserved names are listed without their signs: `www-data` is `wwwdata`.
    let bare: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if RESERVED_USERNAMES.contains(&bare.as_str())
        || RESERVED_USERNAME_PREFIXES
            .iter()
            .any(|p| bare.starts_with(p))
    {
        return Err(validation(format!("the FTP name \"{name}\" is reserved")).on_field("ftpLogin"));
    }
    Ok(name.to_owned())
}

pub fn assert_email(s: &str, what: &str) -> Result<String> {
    if s.len() > EMAIL_MAX {
        return Err(validation(format!(
            "invalid {what}: exceeds 254 characters"
        )));
    }
    let Some(at) = s.rfind('@') else {
        return Err(validation(format!("invalid {what}: must be local@domain")));
    };
    if at < 1 {
        return Err(validation(format!("invalid {what}: must be local@domain")));
    }
    let local = &s[..at];
    let domain = &s[at + 1..];
    if local.len() > EMAIL_LOCAL_MAX
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
        || !local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-'))
    {
        return Err(validation(format!(
            "invalid {what}: unsupported characters in local part"
        )));
    }
    let dom = validate_domain_name(domain)?;
    Ok(format!("{local}@{dom}"))
}

// ---------------------------------------------------------------------------
// IP & CIDR helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedIp {
    pub version: u8,
    pub value: u128,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedCidr {
    pub version: u8,
    pub value: u128,
    pub prefix: u8,
}

impl ParsedCidr {
    /// The first address of the network.
    pub fn first_ip(self) -> IpAddr {
        if self.version == 6 {
            IpAddr::V6(Ipv6Addr::from(self.value))
        } else {
            IpAddr::V4(Ipv4Addr::from(self.value as u32))
        }
    }
}

pub fn parse_ip_str(input: &str) -> Option<ParsedIp> {
    if input.is_empty() || input.len() > 45 {
        return None;
    }
    if input.contains(':') {
        let v6: Ipv6Addr = input.parse().ok()?;
        if let Some(v4) = v6.to_ipv4_mapped() {
            return Some(ParsedIp {
                version: 4,
                value: u32::from(v4) as u128,
            });
        }
        return Some(ParsedIp {
            version: 6,
            value: u128::from(v6),
        });
    }
    // Refuse leading zeros in IPv4 octets
    let parts: Vec<&str> = input.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    for p in &parts {
        if p.is_empty() || (p.len() > 1 && p.starts_with('0')) {
            return None;
        }
        if !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
    }
    let v4: Ipv4Addr = input.parse().ok()?;
    Some(ParsedIp {
        version: 4,
        value: u32::from(v4) as u128,
    })
}

pub fn format_ip(ip: ParsedIp) -> String {
    if ip.version == 4 {
        Ipv4Addr::from(ip.value as u32).to_string()
    } else {
        Ipv6Addr::from(ip.value).to_string()
    }
}

pub fn parse_cidr_str(input: &str) -> Option<ParsedCidr> {
    let (addr_str, prefix_opt) = match input.split_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (input, None),
    };
    let ip = parse_ip_str(addr_str)?;
    if prefix_opt.is_some() && ip.version == 4 && addr_str.contains(':') {
        return None;
    }
    let bits: u8 = if ip.version == 4 { 32 } else { 128 };
    let prefix = match prefix_opt {
        Some(p) => {
            if p.is_empty() || (p.len() > 1 && p.starts_with('0')) {
                return None;
            }
            let n: u8 = p.parse().ok()?;
            if n > bits {
                return None;
            }
            n
        }
        None => bits,
    };
    let host_bits = (bits - prefix) as u32;
    let host_mask: u128 = if host_bits == 128 {
        u128::MAX
    } else if host_bits == 0 {
        0
    } else {
        (1u128 << host_bits) - 1
    };
    if (ip.value & host_mask) != 0 {
        return None;
    }
    Some(ParsedCidr {
        version: ip.version,
        value: ip.value,
        prefix,
    })
}

pub fn format_cidr(c: ParsedCidr) -> String {
    let bits = if c.version == 4 { 32 } else { 128 };
    let ip = format_ip(ParsedIp {
        version: c.version,
        value: c.value,
    });
    if c.prefix == bits {
        ip
    } else {
        format!("{ip}/{}", c.prefix)
    }
}

pub fn cidr_contains(c: ParsedCidr, ip: ParsedIp) -> bool {
    if c.version != ip.version {
        return false;
    }
    let bits = if ip.version == 4 { 32u32 } else { 128u32 };
    let shift = bits - (c.prefix as u32);
    if shift >= 128 {
        true
    } else {
        (ip.value >> shift) == (c.value >> shift)
    }
}

pub fn canonical_ip(raw: &str, what: &str) -> Result<(String, u8)> {
    let ip = parse_ip_str(raw.trim())
        .ok_or_else(|| validation(format!("invalid IP address for {what}")))?;
    Ok((format_ip(ip), ip.version))
}

pub fn assert_ip(raw: &str, what: &str) -> Result<String> {
    Ok(canonical_ip(raw, what)?.0)
}

pub fn assert_ipv4(raw: &str, what: &str) -> Result<String> {
    if raw.contains(':') {
        return Err(validation(format!(
            "{what} must be a dotted-quad IPv4 address"
        )));
    }
    let (addr, ver) = canonical_ip(raw, what)?;
    if ver != 4 || addr != raw {
        return Err(validation(format!(
            "{what} must be a dotted-quad IPv4 address"
        )));
    }
    Ok(addr)
}

pub fn assert_ipv6(raw: &str, what: &str) -> Result<String> {
    let (addr, ver) = canonical_ip(raw, what)?;
    if ver != 6 {
        return Err(validation(format!("{what} must be an IPv6 address")));
    }
    Ok(addr)
}

pub fn assert_cidr(raw: &str, what: &str) -> Result<String> {
    let c = parse_cidr_str(raw).ok_or_else(|| {
        validation(format!(
            "{what} must be an IP address or a CIDR with zero host bits"
        ))
    })?;
    Ok(format_cidr(c))
}

// ---------------------------------------------------------------------------
// Path, Home, DocRoot, Database & Auth Validators
// ---------------------------------------------------------------------------

fn path_segments_ok(segments: &[&str]) -> bool {
    segments.iter().all(|seg| {
        let b = seg.as_bytes();
        !b.is_empty()
            && *seg != "."
            && *seg != ".."
            && (b[0].is_ascii_alphanumeric() || matches!(b[0], b'_' | b'@' | b'+' | b'-'))
            && b.iter()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'@' | b'+' | b'-'))
    })
}

pub fn assert_abs_path(s: &str, what: &str) -> Result<String> {
    if s.len() > 1024 || !s.starts_with('/') || s == "/" {
        return Err(validation(format!(
            "invalid {what}: must be an absolute path below /"
        )));
    }
    let segments: Vec<&str> = s[1..].split('/').collect();
    if !path_segments_ok(&segments) {
        return Err(validation(format!(
            "invalid {what}: only A-Z a-z 0-9 . _ @ + - in segments; no empty, hidden or \"..\" segments"
        )));
    }
    Ok(s.to_owned())
}

pub fn assert_rel_path(s: &str, what: &str) -> Result<String> {
    if s.is_empty() {
        return Ok(String::new());
    }
    if s.len() > 1024 || s.starts_with('/') {
        return Err(validation(format!("invalid {what}: must be relative")));
    }
    let segments: Vec<&str> = s.split('/').collect();
    if !path_segments_ok(&segments) {
        return Err(validation(format!(
            "invalid {what}: invalid relative path segments"
        )));
    }
    Ok(s.to_owned())
}

fn home_segments_ok(segments: &[&str]) -> bool {
    segments.iter().all(|seg| {
        let b = seg.as_bytes();
        !b.is_empty()
            && *seg != "."
            && *seg != ".."
            && (b[0].is_ascii_alphanumeric() || b[0] == b'_')
            && b.iter()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
    })
}

pub fn is_home_root(base: &str) -> bool {
    if base == "/home" {
        return true;
    }
    if let Some(rest) = base.strip_prefix("/home") {
        if rest.len() == 1 {
            return rest.as_bytes()[0].is_ascii_digit() && rest != "0";
        }
        if rest.len() == 2 {
            let b = rest.as_bytes();
            return (b'1'..=b'9').contains(&b[0]) && b[1].is_ascii_digit();
        }
    }
    false
}

pub fn is_account_home(home: &str, username: &str) -> bool {
    let suffix = format!("/{username}");
    if let Some(prefix) = home.strip_suffix(&suffix) {
        is_home_root(prefix)
    } else {
        false
    }
}

pub fn validate_home(home: &str, expected_username: Option<&str>) -> Result<String> {
    if !home.starts_with('/') || home.len() > 4096 {
        return Err(validation("home must be an absolute path"));
    }
    let segments: Vec<&str> = home[1..].split('/').collect();
    if segments.len() < 2 || !home_segments_ok(&segments) {
        return Err(validation(
            "home must not be a top-level or malformed directory",
        ));
    }
    let top = segments[0];
    let second = segments[1];
    if SYSTEM_TOP_DIRS.contains(&top) || (top == "var" && SYSTEM_VAR_DIRS.contains(&second)) {
        return Err(validation("home may not be inside a system directory"));
    }
    if let Some(uname) = expected_username {
        let clean = validate_username(uname)?;
        if segments[segments.len() - 1] != clean {
            return Err(validation("home must end with the account username"));
        }
    }
    Ok(home.to_owned())
}

pub fn validate_doc_root(home_input: &str, doc_root: &str) -> Result<String> {
    let home = validate_home(home_input, None)?;
    if doc_root.is_empty() || doc_root.len() > 4096 {
        return Err(validation("document root is required"));
    }
    let rel = if doc_root.starts_with('/') {
        let prefix = format!("{home}/");
        doc_root
            .strip_prefix(&prefix)
            .ok_or_else(|| validation("document root must be inside the account home"))?
    } else {
        doc_root
    };
    if rel.is_empty() || rel.ends_with('/') {
        return Err(validation(
            "document root must name a directory inside home",
        ));
    }
    let segments: Vec<&str> = rel.split('/').collect();
    if !home_segments_ok(&segments) {
        return Err(validation("document root contains an invalid path segment"));
    }
    if PROTECTED_HOME_DIRS.contains(&segments[0]) {
        return Err(validation(format!(
            "document root may not be inside \"{}\"",
            segments[0]
        )));
    }
    Ok(format!("{home}/{}", segments.join("/")))
}

pub fn default_doc_root(
    home: &str,
    username: &str,
    kind: DomainKind,
    name: &str,
) -> Result<String> {
    let valid_home = validate_home(home, Some(username))?;
    let valid_name = validate_domain_name(name)?;
    match kind {
        DomainKind::Primary | DomainKind::Alias => Ok(format!("{valid_home}/public_html")),
        DomainKind::Addon | DomainKind::Subdomain => Ok(format!("{valid_home}/{valid_name}")),
    }
}

pub fn assert_db_name_owned(username: &str, name: &str) -> Result<String> {
    let user = validate_username(username)?;
    let prefix = format!("{user}_");
    let suffix = name
        .strip_prefix(&prefix)
        .ok_or_else(|| validation(format!("database name must start with \"{prefix}\"")))?;
    if suffix.is_empty() || suffix.len() > DB_NAME_MAX {
        return Err(validation("database name suffix is invalid"));
    }
    let sb = suffix.as_bytes();
    if !sb[0].is_ascii_alphanumeric() || !sb.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return Err(validation(
            "database name suffix may contain only letters, digits and _, starting with a letter or digit",
        ));
    }
    assert_mariadb_name(&format!("{user}_{suffix}"))
}

/// A MariaDB database name the panel can hold: letters, digits, `_`, `-` and `.` after a letter or
/// digit, no two dots together and none at the end (it names files too), within MariaDB's length
/// with each `_` counted twice (GRANT stores it escaped), and no system schema. A name made in the panel also carries its account's prefix (`assert_db_name_owned`);
/// a name that came with an import, a transfer or a map of the server is held as it was written.
pub fn assert_mariadb_name(name: &str) -> Result<String> {
    let b = name.as_bytes();
    if b.is_empty()
        || !b[0].is_ascii_alphanumeric()
        || !b
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
        || name.contains("..")
        || name.ends_with('.')
    {
        return Err(validation(
            "database name may contain only letters, digits, _, - and single dots, starting with a letter or digit",
        ));
    }
    let grant_len = name.len() + b.iter().filter(|&&c| c == b'_').count();
    if grant_len > DB_NAME_MAX {
        return Err(validation(format!(
            "database name exceeds {DB_NAME_MAX} characters when underscores are escaped"
        )));
    }
    if MARIADB_SYSTEM_SCHEMAS
        .iter()
        .any(|s| s.eq_ignore_ascii_case(name))
    {
        return Err(validation(format!("\"{name}\" is a MariaDB system schema")));
    }
    Ok(name.to_owned())
}

/// A MariaDB user name the panel can hold: a database name's letters within the user length,
/// and none of the accounts MariaDB and the panel make for themselves. Some panels name a user
/// `shop@example.com`: both sides of the `@` follow the same rule.
pub fn assert_mariadb_user_name(name: &str) -> Result<String> {
    for part in name.splitn(2, '@') {
        assert_mariadb_name(part)?;
    }
    if name.len() > DB_USER_MAX {
        return Err(validation(format!(
            "database user name exceeds {DB_USER_MAX} characters"
        )));
    }
    let low = name.to_ascii_lowercase();
    if MARIADB_ACCOUNTS.contains(&low.split('@').next().unwrap_or_default())
        || MARIADB_ACCOUNT_HEADS.iter().any(|h| low.starts_with(h))
        || low.ends_with(".definer")
    {
        return Err(validation(format!(
            "{name} is an account of MariaDB itself"
        )));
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

pub fn db_user_name(username: &str, suffix: &str) -> Result<String> {
    let full = assert_db_name_owned(username, &format!("{username}_{suffix}"))?;
    if full.len() > DB_USER_MAX {
        return Err(validation(format!(
            "database user name exceeds {DB_USER_MAX} characters"
        )));
    }
    Ok(full)
}

pub fn assert_db_auth(plugin: Option<&str>, auth: &str) -> Result<(String, String)> {
    let p = plugin.unwrap_or("mysql_native_password");
    if p != "mysql_native_password" && p != "ed25519" {
        return Err(validation(
            "authPlugin must be mysql_native_password or ed25519",
        ));
    }
    if auth.is_empty()
        || auth.len() > 128
        || !auth
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'*' | b'+' | b'/' | b'='))
    {
        return Err(validation("authString must be a MariaDB hash"));
    }
    if p == "mysql_native_password" {
        let valid_native = auth.len() == 41
            && auth.starts_with('*')
            && auth[1..]
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'));
        if !valid_native {
            return Err(validation("mysql_native_password hash is * + 40 hex"));
        }
    }
    Ok((p.to_owned(), auth.to_owned()))
}

pub fn assert_service_hash(hash: &str) -> Result<String> {
    if hash.is_empty()
        || hash.len() > 512
        || hash
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == ':')
    {
        return Err(validation(
            "invalid password hash: no whitespace, control characters or ':'",
        ));
    }
    let lower = hash.to_ascii_lowercase();
    if lower.starts_with("{argon2i}") || hash.contains("$argon2i$") {
        return Err(validation(
            "argon2i is not permitted; use argon2id with m >= 65536",
        ));
    }
    if let Some(pos) = hash.find("$argon2id$v=19$m=") {
        let rest = &hash[pos + "$argon2id$v=19$m=".len()..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(m) = digits.parse::<u64>()
            && m < MIN_ARGON2_MEMORY_KIB
        {
            return Err(validation(format!(
                "argon2id memory cost m must be at least {MIN_ARGON2_MEMORY_KIB} KiB"
            )));
        }
    }
    Ok(hash.to_owned())
}

pub fn assert_argon2_hash(hash: &str) -> Result<String> {
    if hash.len() > 512 || !hash.starts_with("$argon2id$v=19$m=") {
        return Err(validation("password hash must be an argon2id PHC string"));
    }
    let rest = &hash["$argon2id$v=19$m=".len()..];
    let Some((params, tail)) = rest.split_once('$') else {
        return Err(validation("password hash must be an argon2id PHC string"));
    };
    let m_str = params.split(',').next().unwrap_or("");
    let m = m_str
        .parse::<u64>()
        .map_err(|_| validation("password hash must be an argon2id PHC string"))?;
    if m < MIN_ARGON2_MEMORY_KIB {
        return Err(validation(format!(
            "argon2id memory cost m must be at least {MIN_ARGON2_MEMORY_KIB} KiB"
        )));
    }
    if !tail.contains('$') {
        return Err(validation("password hash must be an argon2id PHC string"));
    }
    Ok(hash.to_owned())
}

/// PostgreSQL folds unquoted names to lowercase, so its names stay lowercase here.
pub fn assert_postgresql_name(username: &str, name: &str) -> Result<String> {
    let owned = assert_db_name_owned(username, name)?;
    if owned.bytes().any(|b| b.is_ascii_uppercase()) {
        return Err(validation("PostgreSQL names must be lowercase"));
    }
    Ok(owned)
}

pub fn assert_postgresql_role_name(username: &str, name: &str) -> Result<String> {
    let owned = assert_postgresql_name(username, name)?;
    let role = db_user_name(username, &owned[username.len() + 1..])?;
    if role.starts_with("pg_") {
        return Err(validation(
            "PostgreSQL reserves role names that start with pg_",
        ));
    }
    Ok(role)
}

pub fn assert_postgresql_verifier(value: &str) -> Result<String> {
    if !value.starts_with("SCRAM-SHA-256$4096:") || value.len() > 256 {
        return Err(validation(
            "PostgreSQL authentication must be a SCRAM-SHA-256 verifier",
        ));
    }
    let rest = &value["SCRAM-SHA-256$4096:".len()..];
    let Some((salt, keys)) = rest.split_once('$') else {
        return Err(validation(
            "PostgreSQL authentication must be a SCRAM-SHA-256 verifier",
        ));
    };
    let Some((stored_key, server_key)) = keys.split_once(':') else {
        return Err(validation(
            "PostgreSQL authentication must be a SCRAM-SHA-256 verifier",
        ));
    };
    let b64_ok = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
    };
    if salt.len() != 24
        || !salt.ends_with("==")
        || stored_key.len() != 44
        || !stored_key.ends_with('=')
        || server_key.len() != 44
        || !server_key.ends_with('=')
        || !b64_ok(salt)
        || !b64_ok(stored_key)
        || !b64_ok(server_key)
    {
        return Err(validation(
            "PostgreSQL authentication must be a SCRAM-SHA-256 verifier",
        ));
    }
    Ok(value.to_owned())
}

// ---------------------------------------------------------------------------
// Limit helpers
// ---------------------------------------------------------------------------

pub fn limit_lte(a: Limit, b: Limit) -> bool {
    match (a, b) {
        (_, Limit::Unlimited) => true,
        (Limit::Unlimited, Limit::Bounded(_)) => false,
        (Limit::Bounded(x), Limit::Bounded(y)) => x <= y,
    }
}

pub fn sum_limits(limits: &[Limit]) -> Limit {
    let mut total: u64 = 0;
    for &lim in limits {
        match lim {
            Limit::Unlimited => return Limit::Unlimited,
            Limit::Bounded(v) => {
                total = total.saturating_add(v);
            }
        }
    }
    Limit::Bounded(total)
}

pub fn assert_cap_available(cap: Limit, used: u64, adding: u64, label: &str) -> Result<()> {
    if !cap.fits(used, adding) {
        return Err(XpanelError::new(
            ErrorCode::LimitExceeded,
            format!("{label} limit exceeded (used {used}, adding {adding})"),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Entity Validators
// ---------------------------------------------------------------------------

pub fn validate_feature_keys(keys: &[String]) -> Result<Vec<String>> {
    if keys.len() > 1024 {
        return Err(validation("disabled must have at most 1024 feature keys"));
    }
    let mut set = BTreeSet::new();
    for k in keys {
        let valid = if let Some(rest) = k.strip_prefix("plugin:") {
            (1..=57).contains(&rest.len())
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        } else {
            xpanel_core::catalog::is_account_feature(k)
        };
        if !valid {
            return Err(validation("invalid feature key"));
        }
        set.insert(k.clone());
    }
    Ok(set.into_iter().collect())
}

pub fn validate_feature_list(fl: &FeatureList) -> Result<FeatureList> {
    Ok(FeatureList {
        id: assert_id(&fl.id, "id")?,
        name: assert_name(&fl.name, "name")?,
        owner_id: assert_id_or_null(fl.owner_id.as_deref(), "ownerId")?,
        disabled: validate_feature_keys(&fl.disabled)?,
    })
}

fn validate_limit_bound(lim: Limit, min: u64, max: u64, what: &str) -> Result<()> {
    match lim {
        Limit::Unlimited => Ok(()),
        Limit::Bounded(v) => {
            if v < min || v > max {
                Err(validation(format!(
                    "{what} must be between {min} and {max} or \"unlimited\""
                )))
            } else {
                Ok(())
            }
        }
    }
}

pub const MAX_DISK_MB: u64 = 8_589_934_591;

pub fn is_reserved_plan_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("extensions")
}

pub fn validate_plan(plan: &Plan) -> Result<Plan> {
    let id = assert_id(&plan.id, "id")?;
    let nb = plan.name.as_bytes();
    if nb.is_empty()
        || nb.len() > 64
        || !nb[0].is_ascii_alphanumeric()
        || !nb[nb.len() - 1].is_ascii_alphanumeric()
            && !matches!(nb[nb.len() - 1], b'_' | b'.' | b'-')
        || !nb
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'_' | b'.' | b'-'))
    {
        return Err(validation(
            "plan name must be 1-64 characters of letters, digits, space, \"_\", \".\" or \"-\"",
        )
        .on_field("name"));
    }
    let owner_id = assert_id_or_null(plan.owner_id.as_deref(), "ownerId")?;
    let feature_list_id = assert_id(&plan.feature_list_id, "featureListId")?;

    let mib = 1024 * 1024u64;
    let r = &plan.resources;
    validate_limit_bound(r.disk_mb, 1, MAX_DISK_MB, "resources.diskMb")?;
    validate_limit_bound(
        r.bandwidth_mb_month,
        1,
        u64::MAX,
        "resources.bandwidthMbMonth",
    )?;
    validate_limit_bound(r.io_read_bps, mib, u64::MAX, "resources.ioReadBps")?;
    validate_limit_bound(r.io_write_bps, mib, u64::MAX, "resources.ioWriteBps")?;
    validate_limit_bound(r.io_read_iops, 10, u64::MAX, "resources.ioReadIops")?;
    validate_limit_bound(r.io_write_iops, 10, u64::MAX, "resources.ioWriteIops")?;
    validate_limit_bound(r.memory_mb, 64, u64::MAX, "resources.memoryMb")?;
    validate_limit_bound(r.max_processes, 10, 4_194_304, "resources.maxProcesses")?;
    validate_limit_bound(r.cpu_percent, 1, 100 * 4096, "resources.cpuPercent")?;

    let c = &plan.caps;
    validate_limit_bound(c.php_workers, 1, 1024, "caps.phpWorkers")?;

    validate_limit_bound(
        plan.default_mailbox_quota_mb,
        1,
        MAX_DISK_MB,
        "defaultMailboxQuotaMb",
    )?;
    if !plan.default_mailbox_quota_mb.is_unlimited()
        && !limit_lte(plan.default_mailbox_quota_mb, r.disk_mb)
    {
        return Err(
            validation("defaultMailboxQuotaMb may not exceed the disk quota")
                .on_field("defaultMailboxQuotaMb"),
        );
    }

    let updated_at = match &plan.updated_at {
        Some(ts) => Some(parse_iso_utc(ts, "updatedAt")?),
        None => None,
    };
    let updated_by = match &plan.updated_by {
        Some(actor) => Some(assert_line(actor, 128, "updatedBy", true)?),
        None => None,
    };

    Ok(Plan {
        id,
        name: plan.name.clone(),
        owner_id,
        feature_list_id,
        resources: plan.resources.clone(),
        caps: plan.caps.clone(),
        dedicated_ip: plan.dedicated_ip,
        shell: plan.shell,
        default_mailbox_quota_mb: plan.default_mailbox_quota_mb,
        enforce_bandwidth: plan.enforce_bandwidth,
        updated_at,
        updated_by,
    })
}

pub fn validate_new_plan(plan: &Plan) -> Result<Plan> {
    let valid = validate_plan(plan)?;
    if is_reserved_plan_name(&valid.name) {
        return Err(validation(format!(
            "invalid plan: \"{}\" is a reserved plan name",
            valid.name
        ))
        .on_field("name"));
    }
    Ok(valid)
}

pub fn assert_reseller_acl(acl: &[String]) -> Result<Vec<String>> {
    let mut set = BTreeSet::new();
    for item in acl {
        if !RESELLER_ACLS.contains(&item.as_str()) {
            return Err(validation(format!("unknown reseller privilege: {item}")));
        }
        set.insert(item.clone());
    }
    Ok(set.into_iter().collect())
}

pub fn assert_reseller_nameservers(ns: &[String]) -> Result<Vec<String>> {
    if ns.len() > 8 {
        return Err(validation("nameservers: at most 8 host names"));
    }
    let mut out = Vec::with_capacity(ns.len());
    let mut seen = BTreeSet::new();
    for item in ns {
        let canonical = validate_domain_name(item)?;
        if !seen.insert(canonical.clone()) {
            return Err(validation("nameservers must be distinct"));
        }
        out.push(canonical);
    }
    Ok(out)
}

pub fn assert_delegated_ips(ips: &[String]) -> Result<Vec<String>> {
    if ips.len() > 4096 {
        return Err(validation("delegatedIps must be a list of <= 4096 entries"));
    }
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for ip in ips {
        if ip.contains('/') {
            return Err(validation("delegated ip must be a single address"));
        }
        let canonical = assert_ip(ip, "delegated ip")?;
        if seen.insert(canonical.clone()) {
            out.push(canonical);
        }
    }
    Ok(out)
}

pub fn validate_stored_reseller(r: &StoredReseller) -> Result<StoredReseller> {
    let id = assert_id(&r.id, "id")?;
    let username = validate_username(&r.username).map_err(|e| e.on_field("username"))?;
    let acl = assert_reseller_acl(&r.acl)?;
    let nameservers = assert_reseller_nameservers(&r.nameservers)?;
    let delegated_ips = assert_delegated_ips(&r.delegated_ips)?;
    let package_limits = match &r.package_limits {
        Some(limits) => {
            if limits.len() > 4096 {
                return Err(validation("packageLimits must have at most 4096 entries"));
            }
            let mut seen = BTreeSet::new();
            let mut normalized = Vec::with_capacity(limits.len());
            for item in limits {
                let pid = assert_id(&item.plan_id, "planId")?;
                if !seen.insert(pid.clone()) {
                    return Err(validation("each package limit names one distinct plan id"));
                }
                normalized.push(ResellerPackageLimit {
                    plan_id: pid,
                    max_accounts: item.max_accounts,
                });
            }
            normalized.sort_by(|a, b| a.plan_id.cmp(&b.plan_id));
            Some(normalized)
        }
        None => None,
    };
    let shared_ip = match &r.shared_ip {
        Some(ip) => Some(assert_ip(ip, "sharedIp")?),
        None => None,
    };
    let contact_email = match &r.contact_email {
        Some(email) => {
            Some(assert_email(email, "contactEmail").map_err(|e| e.on_field("contactEmail"))?)
        }
        None => None,
    };
    let suspended = if r.suspended == Some(true) {
        Some(true)
    } else {
        None
    };

    Ok(StoredReseller {
        id,
        username,
        acl,
        max_accounts: r.max_accounts,
        total_disk_mb: r.total_disk_mb,
        total_bandwidth_mb: r.total_bandwidth_mb,
        oversell: r.oversell.clone(),
        nameservers,
        delegated_ips,
        package_limits,
        shared_ip,
        contact_email,
        suspended,
    })
}

pub fn reseller_policy(stored: StoredReseller) -> Reseller {
    let oversell = match stored.oversell {
        StoredResellerOversell::PerResource(o) => o,
        StoredResellerOversell::UniformBool(b) => ResellerOversell {
            disk: b,
            bandwidth: b,
        },
    };
    Reseller {
        id: stored.id,
        username: stored.username,
        acl: stored.acl,
        max_accounts: stored.max_accounts,
        total_disk_mb: stored.total_disk_mb,
        total_bandwidth_mb: stored.total_bandwidth_mb,
        oversell,
        nameservers: stored.nameservers,
        delegated_ips: stored.delegated_ips,
        package_limits: stored.package_limits,
        shared_ip: stored.shared_ip,
        contact_email: stored.contact_email,
        suspended: stored.suspended,
    }
}

pub fn validate_reseller_acl_list(list: &ResellerAclList) -> Result<ResellerAclList> {
    let b = list.name.as_bytes();
    if b.is_empty()
        || b.len() > 64
        || !b[0].is_ascii_alphanumeric()
        || !b
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'-')
    {
        return Err(validation(
            "ACL list name must be 1-64 letters, digits, \"_\" or \"-\"",
        ));
    }
    Ok(ResellerAclList {
        name: list.name.clone(),
        acl: assert_reseller_acl(&list.acl)?,
    })
}

pub fn validate_uid_allocator(state: &UidAllocatorState) -> Result<UidAllocatorState> {
    if state.next_uid < MIN_ACCOUNT_UID || state.next_uid > MAX_ACCOUNT_UID + 1 {
        return Err(validation(format!(
            "nextUid must be in {MIN_ACCOUNT_UID}..={}",
            MAX_ACCOUNT_UID + 1
        )));
    }
    let mut seen = BTreeSet::new();
    let mut allocated = Vec::with_capacity(state.allocated.len());
    for rec in &state.allocated {
        if rec.uid < MIN_ACCOUNT_UID || rec.uid > MAX_ACCOUNT_UID {
            return Err(validation(format!(
                "allocated uid {} out of range {MIN_ACCOUNT_UID}..={MAX_ACCOUNT_UID}",
                rec.uid
            )));
        }
        if !seen.insert(rec.uid) {
            return Err(validation(format!("duplicate allocated uid {}", rec.uid)));
        }
        if rec.uid >= state.next_uid {
            return Err(validation(format!(
                "allocated uid {} >= nextUid {}",
                rec.uid, state.next_uid
            )));
        }
        allocated.push(crate::types::UidAllocation {
            uid: rec.uid,
            username: validate_username(&rec.username)?,
            allocated_at: parse_iso_utc(&rec.allocated_at, "allocatedAt")?,
        });
    }
    Ok(UidAllocatorState {
        next_uid: state.next_uid,
        allocated,
    })
}

pub fn validate_account_log_settings(s: &AccountLogSettings) -> Result<AccountLogSettings> {
    if let Some(days) = s.retention_days
        && !(1..=3650).contains(&days)
    {
        return Err(validation("retentionDays must be 1-3650 or null"));
    }
    Ok(s.clone())
}

pub fn assert_utc_day(day: &str, what: &str) -> Result<String> {
    if day.len() == 10
        && day.as_bytes()[4] == b'-'
        && day.as_bytes()[7] == b'-'
        && parse_iso_utc(day, what).is_ok()
    {
        Ok(day.to_owned())
    } else {
        Err(validation(format!("{what} must be a YYYY-MM-DD day")))
    }
}

pub fn validate_account_file(a: &StoredAccount) -> Result<StoredAccount> {
    let username = validate_username(&a.username)?;
    if a.uid < MIN_ACCOUNT_UID || a.uid > MAX_ACCOUNT_UID {
        return Err(validation(format!(
            "uid must be in {MIN_ACCOUNT_UID}..={MAX_ACCOUNT_UID}"
        )));
    }
    if a.gid != a.uid {
        return Err(validation("gid must equal uid"));
    }
    let home = validate_home(&a.home, Some(&username))?;
    let suspend_reason = match &a.suspend_reason {
        Some(r) => Some(assert_line(r, 512, "suspendReason", false)?),
        None => None,
    };
    let suspended_at = match &a.suspended_at {
        Some(ts) => Some(parse_iso_utc(ts, "suspendedAt")?),
        None => None,
    };
    if a.status == AccountStatus::Suspended && suspended_at.is_none() {
        return Err(validation("suspended account needs suspendedAt"));
    }
    if a.status != AccountStatus::Suspended && (suspend_reason.is_some() || suspended_at.is_some())
    {
        return Err(validation(
            "non-suspended account must not have suspendReason or suspendedAt",
        ));
    }
    let extra_ips = match &a.extra_ips {
        Some(list) if !list.is_empty() => {
            let mut out = Vec::new();
            let mut seen = BTreeSet::new();
            for item in list {
                let (addr, _) = canonical_ip(item, "extraIp")?;
                if seen.insert(addr.clone()) {
                    out.push(addr);
                }
            }
            Some(out)
        }
        _ => None,
    };
    let ipv6 = match &a.ipv6 {
        Some(v6) => Some(assert_ipv6(v6, "ipv6")?),
        None => None,
    };
    let bandwidth_limited_month = match &a.bandwidth_limited_month {
        Some(m) => {
            let b = m.as_bytes();
            let valid = b.len() == 7
                && b[0..4].iter().all(|c| c.is_ascii_digit())
                && b[4] == b'-'
                && ((b[5] == b'0' && (b'1'..=b'9').contains(&b[6]))
                    || (b[5] == b'1' && (b'0'..=b'2').contains(&b[6])));
            if !valid {
                return Err(validation("bandwidthLimitedMonth must be YYYY-MM"));
            }
            Some(m.clone())
        }
        None => None,
    };
    let bandwidth_relief_date = match &a.bandwidth_relief_date {
        Some(d) => Some(assert_utc_day(d, "bandwidthReliefDate")?),
        None => None,
    };
    let logs = match &a.logs {
        Some(l) => Some(validate_account_log_settings(l)?),
        None => None,
    };
    let home_move = match &a.home_move {
        Some(hm) => {
            if hm.resume_status == AccountStatus::Terminating {
                return Err(validation(
                    "homeMove.resumeStatus must be active or suspended",
                ));
            }
            let other = match &hm.username {
                Some(name) => Some(validate_username(name)?),
                None => None,
            };
            Some(HomeMove {
                to: validate_home(&hm.to, Some(other.as_ref().unwrap_or(&username)))?,
                username: other,
                resume_status: hm.resume_status,
                resume_reason: match &hm.resume_reason {
                    Some(r) => Some(assert_line(r, 512, "resumeReason", false)?),
                    None => None,
                },
                resume_suspended_at: match &hm.resume_suspended_at {
                    Some(ts) => Some(parse_iso_utc(ts, "resumeSuspendedAt")?),
                    None => None,
                },
            })
        }
        None => None,
    };

    let held_username = match &a.held_username {
        Some(name) => Some(validate_username(name)?),
        None => None,
    };

    let database_remote_access = match &a.database_remote_access {
        Some(entries) => Some(parse_database_remote_entries(entries)?),
        None => None,
    };
    let limits = match &a.limits {
        Some(lim) => validate_account_limits(lim)?,
        None => None,
    };

    Ok(StoredAccount {
        id: assert_id(&a.id, "id")?,
        username,
        uid: a.uid,
        gid: a.gid,
        home,
        primary_domain: validate_domain_name(&a.primary_domain)?,
        plan_id: assert_id(&a.plan_id, "planId")?,
        owner_id: assert_id_or_null(a.owner_id.as_deref(), "ownerId")?,
        status: a.status,
        suspend_reason,
        suspended_at,
        contact_email: assert_email(&a.contact_email, "contactEmail")
            .map_err(|e| e.on_field("contactEmail"))?,
        ipv4: assert_ipv4(&a.ipv4, "ipv4")?,
        ipv6,
        extra_ips,
        shell: a.shell,
        database_remote_access,
        created_at: parse_iso_utc(&a.created_at, "createdAt")?,
        bandwidth_limited_month,
        limits,
        bandwidth_relief_date,
        logs,
        trash: if let Some(trash) = &a.trash {
            if a.status != AccountStatus::Suspended || a.home_move.is_some() {
                return Err(validation("an account in the trash must remain suspended"));
            }
            Some(crate::AccountTrash {
                moved_at: parse_iso_utc(&trash.moved_at, "trash.movedAt")?,
                restoring_revision: trash.restoring_revision,
                was_suspended: trash.was_suspended,
            })
        } else {
            None
        },
        suspend_locked: a.suspend_locked,
        home_move,
        held_username,
    })
}

pub const DATABASE_REMOTE_ACCESS_LIMIT: usize = 100;

fn parse_database_remote_host(raw: &str) -> Result<String> {
    if raw.encode_utf16().count() > 64 || raw.trim() != raw || raw == "localhost" {
        return Err(validation(
            "use an exact IP address or an IPv4 network; localhost is implicit",
        ));
    }
    let normalized_input = if let Some(prefix) = raw.strip_suffix(".%") {
        let octets: Vec<&str> = prefix.split('.').collect();
        if octets.is_empty()
            || octets.len() > 3
            || octets
                .iter()
                .any(|o| o.is_empty() || o.len() > 3 || !o.bytes().all(|b| b.is_ascii_digit()))
        {
            raw.to_owned()
        } else {
            let mut full = Vec::with_capacity(4);
            full.extend(octets.iter().copied());
            while full.len() < 4 {
                full.push("0");
            }
            format!("{}/{}", full.join("."), octets.len() * 8)
        }
    } else {
        raw.to_owned()
    };
    let Some(cidr) = parse_cidr_str(&normalized_input) else {
        return Err(validation(
            "use an exact IPv4/IPv6 address or an IPv4 CIDR with zero host bits; any-host access and DNS names are refused",
        ));
    };
    if cidr.prefix == 0 || (cidr.version == 6 && cidr.prefix != 128) {
        return Err(validation(
            "use an exact IPv4/IPv6 address or an IPv4 CIDR with zero host bits; any-host access and DNS names are refused",
        ));
    }
    Ok(format_cidr(cidr))
}

pub fn parse_database_remote_entries(
    entries: &[DatabaseRemoteAccessEntry],
) -> Result<Vec<DatabaseRemoteAccessEntry>> {
    if entries.len() > DATABASE_REMOTE_ACCESS_LIMIT {
        return Err(validation("at most 100 remote hosts are allowed"));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(entries.len());
    for item in entries {
        let created_at = parse_iso_utc(&item.created_at, "createdAt")?;
        let host = parse_database_remote_host(&item.host)?;
        if host != item.host || !seen.insert(host.clone()) {
            return Err(validation("remote hosts must be canonical and unique"));
        }
        if item.comment.encode_utf16().count() > 200
            || item.comment.trim() != item.comment
            || has_unsafe_text_chars(&item.comment)
            || item.comment.contains('<')
            || item.comment.contains('>')
        {
            return Err(validation(
                "comment must be plain text of at most 200 characters",
            ));
        }
        out.push(DatabaseRemoteAccessEntry {
            host,
            comment: item.comment.clone(),
            created_at,
        });
    }
    Ok(out)
}

pub fn validate_account_limits(limits: &AccountLimits) -> Result<Option<AccountLimits>> {
    const MAX_SAFE_INT: u64 = 9_007_199_254_740_991;
    const MIB: u64 = 1024 * 1024;

    let resources = match &limits.resources {
        Some(res) => {
            let mut clean = BTreeMap::new();
            for (k, val) in res {
                let (min, max) = match k.as_str() {
                    "diskMb" => (1, MAX_DISK_MB),
                    "bandwidthMbMonth" => (1, MAX_SAFE_INT),
                    "ioReadBps" => (MIB, MAX_SAFE_INT),
                    "ioWriteBps" => (MIB, MAX_SAFE_INT),
                    "ioReadIops" => (10, MAX_SAFE_INT),
                    "ioWriteIops" => (10, MAX_SAFE_INT),
                    "memoryMb" => (64, MAX_SAFE_INT),
                    "maxProcesses" => (10, 4_194_304),
                    "cpuPercent" => (1, 100 * 4096),
                    _ => {
                        return Err(validation(format!(
                            "limits.resources.{k} is not a known field"
                        )));
                    }
                };
                if let Some(lim) = val {
                    let field = format!("limits.resources.{k}");
                    validate_limit_bound(*lim, min, max, &field)?;
                    clean.insert(k.clone(), Some(*lim));
                }
            }
            if clean.is_empty() { None } else { Some(clean) }
        }
        None => None,
    };

    let caps = match &limits.caps {
        Some(caps_map) => {
            let mut clean = BTreeMap::new();
            for (k, val) in caps_map {
                let (min, max) = match k.as_str() {
                    "addonDomains" | "aliasDomains" | "subdomains" | "mailboxes" | "forwarders"
                    | "mailingLists" | "ftpAccounts" | "databases" => (0, MAX_SAFE_INT),
                    "phpWorkers" => (1, 1024),
                    _ => {
                        return Err(validation(format!("limits.caps.{k} is not a known field")));
                    }
                };
                if let Some(lim) = val {
                    let field = format!("limits.caps.{k}");
                    validate_limit_bound(*lim, min, max, &field)?;
                    clean.insert(k.clone(), Some(*lim));
                }
            }
            if clean.is_empty() { None } else { Some(clean) }
        }
        None => None,
    };

    if resources.is_none() && caps.is_none() {
        Ok(None)
    } else {
        Ok(Some(AccountLimits { resources, caps }))
    }
}

pub fn effective_plan(plan: &Plan, account: &StoredAccount) -> Plan {
    let Some(limits) = &account.limits else {
        return plan.clone();
    };
    let mut out = plan.clone();
    if let Some(res) = &limits.resources {
        for (k, v_opt) in res {
            if let Some(val) = v_opt {
                match k.as_str() {
                    "diskMb" => out.resources.disk_mb = *val,
                    "bandwidthMbMonth" => out.resources.bandwidth_mb_month = *val,
                    "ioReadBps" => out.resources.io_read_bps = *val,
                    "ioWriteBps" => out.resources.io_write_bps = *val,
                    "ioReadIops" => out.resources.io_read_iops = *val,
                    "ioWriteIops" => out.resources.io_write_iops = *val,
                    "memoryMb" => out.resources.memory_mb = *val,
                    "maxProcesses" => out.resources.max_processes = *val,
                    "cpuPercent" => out.resources.cpu_percent = *val,
                    _ => {}
                }
            }
        }
    }
    if let Some(caps) = &limits.caps {
        for (k, v_opt) in caps {
            if let Some(val) = v_opt {
                match k.as_str() {
                    "addonDomains" => out.caps.addon_domains = *val,
                    "aliasDomains" => out.caps.alias_domains = *val,
                    "subdomains" => out.caps.subdomains = *val,
                    "mailboxes" => out.caps.mailboxes = *val,
                    "forwarders" => out.caps.forwarders = *val,
                    "mailingLists" => out.caps.mailing_lists = *val,
                    "ftpAccounts" => out.caps.ftp_accounts = *val,
                    "databases" => out.caps.databases = *val,
                    "phpWorkers" => out.caps.php_workers = *val,
                    _ => {}
                }
            }
        }
    }
    out
}

pub fn validate_fpm(fpm: &FpmSettings, php_workers_cap: Limit) -> Result<FpmSettings> {
    if fpm.max_children < 1 || fpm.max_children > 1024 {
        return Err(validation("maxChildren must be between 1 and 1024"));
    }
    if fpm.start_servers > 1024 || fpm.min_spare_servers > 1024 || fpm.max_spare_servers > 1024 {
        return Err(validation("FPM server counts must be <= 1024"));
    }
    if fpm.max_requests > 10_000_000 || fpm.process_idle_timeout_sec > 86_400 {
        return Err(validation(
            "FPM maxRequests or processIdleTimeoutSec out of bounds",
        ));
    }
    if fpm.mode == xpanel_core::FpmMode::Dynamic
        && (fpm.min_spare_servers < 1
            || fpm.min_spare_servers > fpm.start_servers
            || fpm.start_servers > fpm.max_spare_servers
            || fpm.max_spare_servers > fpm.max_children)
    {
        return Err(validation(
            "dynamic FPM spare/start/maxChildren ordering is invalid",
        ));
    }
    if fpm.mode == xpanel_core::FpmMode::Ondemand && fpm.process_idle_timeout_sec == 0 {
        return Err(validation(
            "ondemand FPM requires processIdleTimeoutSec > 0",
        ));
    }
    if let Limit::Bounded(cap) = php_workers_cap
        && fpm.max_children > cap
    {
        return Err(XpanelError::new(
            ErrorCode::LimitExceeded,
            format!(
                "maxChildren {} exceeds the plan's PHP worker cap of {cap}",
                fpm.max_children
            ),
        ));
    }
    Ok(fpm.clone())
}

/// What the plan leaves to one site: its share of the disk and its PHP workers. With `before`,
/// only the one the change touches.
pub fn assert_domain_in_plan(before: Option<&Domain>, d: &Domain, plan: &Plan) -> Result<()> {
    if before.is_none_or(|b| b.path_quota_mb != d.path_quota_mb)
        && !limit_lte(d.path_quota_mb, plan.resources.disk_mb)
        && !d.path_quota_mb.is_unlimited()
    {
        return Err(
            validation("pathQuotaMb may not exceed the account disk quota").on_field("pathQuotaMb"),
        );
    }
    if before.is_none_or(|b| b.php.fpm != d.php.fpm) {
        validate_fpm(&d.php.fpm, plan.caps.php_workers).map_err(|e| e.on_field("php"))?;
    }
    Ok(())
}

/// What a change saves about one site, by the rules its web and PHP configuration is written
/// with. Only the values the change touches are read: a site that already holds a value the
/// rules refuse can still be stopped, given a certificate or repaired one value at a time.
pub fn assert_domain_change(
    before: Option<&Domain>,
    after: &Domain,
    plan: &Plan,
    reserved_ports: &BTreeSet<u16>,
) -> Result<()> {
    fn changed<T: PartialEq + Clone>(was: Option<&Option<T>>, now: &Option<T>) -> Option<T> {
        now.clone().filter(|_| was != Some(now))
    }
    assert_domain_in_plan(before, after, plan)?;
    if let Some(upstream) = &after.upstream
        && before.is_none_or(|b| (&b.upstream, b.site_type) != (&after.upstream, after.site_type))
    {
        assert_site_upstream(after.site_type, upstream, reserved_ports)?;
    }
    if let Some(r) = changed(before.map(|b| &b.redirect), &after.redirect) {
        assert_site_redirect(&r)?;
    }
    if let Some(names) = changed(before.map(|b| &b.index_files), &after.index_files) {
        validate_domain_index_files(&names)?;
    }
    if let Some(options) = changed(before.map(|b| &b.proxy), &after.proxy) {
        assert_proxy_options(&options)?;
    }
    if before.is_none_or(|b| b.php.ini != after.php.ini) {
        sanitize_php_ini(&after.php.ini, None).map_err(|e| e.on_field("php"))?;
    }
    assert_function_names(&after.php.disabled_functions).map_err(|e| e.on_field("php"))?;
    if let Some(seconds) = after.php.slow_log_seconds {
        xpanel_os::web_backend::assert_slow_log_seconds(seconds).map_err(|e| e.on_field("php"))?;
    }
    let was = before.map(|b| b.site.clone().unwrap_or_default());
    let now = after.site.clone().unwrap_or_default();
    assert_site_options(&SiteOptions {
        run_directory: changed(was.as_ref().map(|s| &s.run_directory), &now.run_directory),
        deny_rules: changed(was.as_ref().map(|s| &s.deny_rules), &now.deny_rules),
        traffic: changed(was.as_ref().map(|s| &s.traffic), &now.traffic),
        stopped_message: changed(
            was.as_ref().map(|s| &s.stopped_message),
            &now.stopped_message,
        ),
        expiry_reminder: changed(
            was.as_ref().map(|s| &s.expiry_reminder),
            &now.expiry_reminder,
        ),
        ..Default::default()
    })?;
    Ok(())
}

/// The saved record of one site. It is read this way each time the state loads, so a value that
/// only breaks this site's own configuration is left to `assert_domain_change` and to the
/// renderer: neither it nor a smaller plan ever stops the other accounts from being read.
pub fn validate_domain_file(d: &Domain, account: &StoredAccount) -> Result<Domain> {
    let id = assert_id(&d.id, "id")?;
    let account_id = assert_id(&d.account_id, "accountId")?;
    if account_id != account.id {
        return Err(validation("domain accountId does not match owning account"));
    }
    let name = validate_domain_name(&d.name)?;
    let parent_id = assert_id_or_null(d.parent_id.as_deref(), "parentId")?;
    let is_root_kind = matches!(d.kind, DomainKind::Primary | DomainKind::Addon);
    if is_root_kind != parent_id.is_none() {
        return Err(validation(
            "a subdomain or an alias belongs to a domain of the account: name it (parentId); a main or addon domain has none",
        ));
    }
    if parent_id.as_deref() == Some(id.as_str()) {
        return Err(validation("domain cannot be its own parent"));
    }
    let anchor_home = match &account.home_move {
        Some(hm) if d.doc_root.starts_with(&format!("{}/", hm.to)) => hm.to.as_str(),
        _ => account.home.as_str(),
    };
    let doc_root = validate_doc_root(anchor_home, &d.doc_root)?;
    let wildcard_doc_root = match &d.wildcard_doc_root {
        Some(_) if !d.wildcard => {
            return Err(validation(
                "a folder for the wildcard needs the wildcard to be on",
            ));
        }
        Some(root) => Some(validate_doc_root(anchor_home, root)?),
        None => None,
    };

    let needs_upstream = matches!(
        d.site_type,
        SiteType::Proxy | SiteType::Node | SiteType::Python
    );
    if needs_upstream != d.upstream.is_some() {
        return Err(validation("upstream presence does not match siteType"));
    }
    if d.path_quota_mb == Limit::Bounded(0) {
        return Err(validation("pathQuotaMb must be >= 1 or unlimited"));
    }
    assert_php_version_shape(&d.php.version)?;
    validate_fpm(&d.php.fpm, Limit::Unlimited)?;
    let certificate_id = assert_id_or_null(d.certificate_id.as_deref(), "certificateId")?;
    let expires_at = match &d.expires_at {
        Some(ts) => Some(parse_iso_utc(ts, "expiresAt")?),
        None => None,
    };
    let ipv4 = match &d.ipv4 {
        Some(ip) => Some(assert_ipv4(ip, "domain.ipv4")?),
        None => None,
    };
    let ipv6 = match &d.ipv6 {
        Some(ip) => Some(assert_ipv6(ip, "domain.ipv6")?),
        None => None,
    };

    Ok(Domain {
        id,
        account_id,
        name,
        kind: d.kind,
        parent_id,
        doc_root,
        site_type: d.site_type,
        upstream: d.upstream.clone(),
        redirect: d.redirect.clone(),
        php: d.php.clone(),
        wildcard: d.wildcard,
        wildcard_doc_root,
        certificate_id,
        suspended: d.suspended,
        expires_at,
        path_quota_mb: d.path_quota_mb,
        index_files: d.index_files.clone(),
        ipv4,
        ipv6,
        proxy: if d.site_type == SiteType::Proxy {
            d.proxy.clone()
        } else {
            None
        },
        force_https: if d.force_https == Some(true) {
            Some(true)
        } else {
            None
        },
        site: d.site.clone(),
    })
}

/// The saved mailbox or login. Its quota is checked against the plan when it changes
/// (`assert_service_user_in_plan`): a smaller plan never stops the state from being read.
pub fn validate_service_user_file(
    u: &StoredServiceUser,
    account: &StoredAccount,
    domains_by_id: &BTreeMap<Id, Domain>,
) -> Result<StoredServiceUser> {
    let id = assert_id(&u.id, "id")?;
    let account_id = assert_id(&u.account_id, "accountId")?;
    if account_id != account.id {
        return Err(validation("service user accountId mismatch"));
    }
    let domain_id = assert_id(&u.domain_id, "domainId")?;
    let dom = domains_by_id
        .get(&domain_id)
        .filter(|d| d.account_id == account_id)
        .ok_or_else(|| validation("service user domain does not belong to account"))?;
    let (local_part, _) = parse_service_login(&format!("{}@{}", u.local_part, dom.name))?;
    if !u.services.email && !u.services.ftp && !u.services.webdisk {
        return Err(validation("a service user needs at least one service"));
    }
    if u.mailbox_quota_mb == Limit::Bounded(0) {
        return Err(validation("mailboxQuotaMb must be >= 1 or unlimited"));
    }
    if (u.services.ftp || u.services.webdisk)
        && xpanel_os::service_password::mail_only(&u.password_hash)
    {
        return Err(validation(
            "the password of this mailbox is stored in an old, weak form that opens mail only; set a new password before FTP or Web Disk is switched on",
        )
        .on_field("services"));
    }
    let ftp_dir = assert_rel_path(&u.ftp_dir, "ftpDir")?;
    if u.services.webdisk && ftp_dir.chars().any(char::is_whitespace) {
        return Err(validation("a Web Disk directory may not contain blanks"));
    }
    let login = format!("{local_part}@{}", dom.name);
    Ok(StoredServiceUser {
        mail_access: u.mail_access.validated(&login)?,
        id,
        account_id,
        domain_id,
        local_part,
        login,
        password_hash: assert_service_hash(&u.password_hash)?,
        services: u.services,
        mailbox_quota_mb: u.mailbox_quota_mb,
        ftp_dir,
        webdisk_read_only: if u.webdisk_read_only == Some(true) {
            Some(true)
        } else {
            None
        },
        ftp_login: u
            .ftp_login
            .as_deref()
            .filter(|_| u.services.ftp)
            .map(validate_ftp_login)
            .transpose()?,
    })
}

pub fn assert_service_user_in_plan(u: &StoredServiceUser, plan: &Plan) -> Result<()> {
    if !limit_lte(u.mailbox_quota_mb, plan.resources.disk_mb) && !u.mailbox_quota_mb.is_unlimited()
    {
        return Err(XpanelError::new(
            ErrorCode::LimitExceeded,
            "mailboxQuotaMb may not exceed the account disk quota",
        )
        .on_field("mailboxQuotaMb"));
    }
    Ok(())
}

/// At most this many scheduled snapshots of one database are kept.
pub const MAX_SCHEDULED_SNAPSHOTS: u8 = 10;

fn assert_snapshot_schedule(
    schedule: Option<SnapshotSchedule>,
) -> Result<Option<SnapshotSchedule>> {
    if schedule.is_some_and(|s| !(1..=MAX_SCHEDULED_SNAPSHOTS).contains(&s.keep)) {
        return Err(validation("keep 1 to 10 scheduled snapshots").on_field("keep"));
    }
    Ok(schedule)
}

pub fn validate_database_file(d: &Database, account: &StoredAccount) -> Result<Database> {
    let account_id = assert_id(&d.account_id, "accountId")?;
    if account_id != account.id {
        return Err(validation("database accountId mismatch"));
    }
    if d.engine != DatabaseEngine::Mariadb {
        return Err(validation("engine must be mariadb"));
    }
    Ok(Database {
        id: assert_id(&d.id, "id")?,
        account_id,
        engine: DatabaseEngine::Mariadb,
        name: assert_mariadb_name(&d.name)?,
        owner: None,
        trashed_at: match &d.trashed_at {
            Some(ts) => Some(parse_iso_utc(ts, "trashedAt")?),
            None => None,
        },
        snapshot_schedule: assert_snapshot_schedule(d.snapshot_schedule)?,
    })
}

pub fn validate_database_user_file(
    u: &StoredDatabaseUser,
    account: &StoredAccount,
    databases_by_id: &BTreeMap<Id, Database>,
) -> Result<StoredDatabaseUser> {
    let account_id = assert_id(&u.account_id, "accountId")?;
    if account_id != account.id {
        return Err(validation("database user accountId mismatch"));
    }
    let name = assert_mariadb_user_name(&u.name)?;
    let (auth_plugin, auth_string) = assert_db_auth(Some(&u.auth_plugin), &u.auth_string)?;
    let mut grants = Vec::with_capacity(u.grants.len());
    for g in &u.grants {
        let db_id = assert_id(&g.database_id, "databaseId")?;
        let target = databases_by_id.get(&db_id);
        if target.is_none_or(|d| d.account_id != account_id) {
            return Err(forbidden("database belongs to another account"));
        }
        grants.push(crate::types::DatabaseGrant {
            database_id: db_id,
            privileges: assert_db_privileges(&g.privileges)?,
        });
    }
    grants.sort_by(|a, b| a.database_id.cmp(&b.database_id));
    Ok(StoredDatabaseUser {
        id: assert_id(&u.id, "id")?,
        account_id,
        name,
        auth_plugin,
        auth_string,
        grants,
    })
}

pub fn validate_postgresql_user_file(
    u: &StoredPostgresqlUser,
    account: &StoredAccount,
) -> Result<StoredPostgresqlUser> {
    let account_id = assert_id(&u.account_id, "accountId")?;
    if account_id != account.id || u.auth_plugin != "scram-sha-256" {
        return Err(validation("PostgreSQL user does not match its account"));
    }
    Ok(StoredPostgresqlUser {
        id: assert_id(&u.id, "id")?,
        account_id: account.id.clone(),
        name: assert_postgresql_role_name(&account.username, &u.name)?,
        auth_plugin: "scram-sha-256".to_owned(),
        auth_string: assert_postgresql_verifier(&u.auth_string)?,
    })
}

pub fn validate_postgresql_database_file(
    d: &Database,
    account: &StoredAccount,
    owners: &BTreeSet<String>,
) -> Result<Database> {
    let account_id = assert_id(&d.account_id, "accountId")?;
    if account_id != account.id || d.engine != DatabaseEngine::Postgresql {
        return Err(validation("PostgreSQL database does not match its account"));
    }
    let owner_raw = d
        .owner
        .as_deref()
        .ok_or_else(|| validation("PostgreSQL database requires an owner role"))?;
    let owner = assert_postgresql_role_name(&account.username, owner_raw)?;
    if !owners.contains(&owner) {
        return Err(validation(
            "PostgreSQL database owner is not a saved PostgreSQL user of the account",
        ));
    }
    Ok(Database {
        id: assert_id(&d.id, "id")?,
        account_id: account.id.clone(),
        engine: DatabaseEngine::Postgresql,
        name: assert_postgresql_name(&account.username, &d.name)?,
        owner: Some(owner),
        trashed_at: match &d.trashed_at {
            Some(ts) => Some(parse_iso_utc(ts, "trashedAt")?),
            None => None,
        },
        snapshot_schedule: assert_snapshot_schedule(d.snapshot_schedule)?,
    })
}

pub fn validate_certificate_file(c: &StoredCertificate) -> Result<StoredCertificate> {
    if c.names.is_empty() || c.names.len() > 100 {
        return Err(validation("certificate names must be 1..100 names"));
    }
    let mut names = Vec::with_capacity(c.names.len());
    for n in &c.names {
        if n.starts_with("*.") {
            names.push(validate_wildcard_name(n)?);
        } else {
            names.push(validate_domain_name(n)?);
        }
    }
    if (c.source == CertificateSource::Acme) != c.challenge.is_some() {
        return Err(validation(
            "acme certificates require a challenge; others take null",
        ));
    }
    if c.source != CertificateSource::Acme && c.auto_renew {
        return Err(validation("only acme certificates can autoRenew"));
    }
    if c.challenge == Some(AcmeChallenge::Http01) && names.iter().any(|n| n.starts_with("*.")) {
        return Err(validation("wildcard certificates require dns-01"));
    }
    let not_before = match &c.not_before {
        Some(ts) => Some(parse_iso_utc(ts, "notBefore")?),
        None => None,
    };
    let not_after = parse_iso_utc(&c.not_after, "notAfter")?;
    if let Some(nb) = &not_before
        && nb >= &not_after
    {
        return Err(validation("notBefore must be before notAfter"));
    }
    Ok(StoredCertificate {
        id: assert_id(&c.id, "id")?,
        account_id: assert_id_or_null(c.account_id.as_deref(), "accountId")?,
        names,
        source: c.source,
        challenge: c.challenge,
        not_before,
        not_after,
        auto_renew: c.auto_renew,
        cert_path: assert_abs_path(&c.cert_path, "certPath")?,
        key_path: assert_abs_path(&c.key_path, "keyPath")?,
        chain_path: match &c.chain_path {
            Some(p) => Some(assert_abs_path(p, "chainPath")?),
            None => None,
        },
        fingerprint_sha256: match &c.fingerprint_sha256 {
            Some(h) => Some(assert_sha256_hex(h, "fingerprintSha256")?),
            None => None,
        },
        last_error: match &c.last_error {
            Some(err) => Some(assert_line(err, 4000, "lastError", true)?),
            None => None,
        },
        renewed_at: match &c.renewed_at {
            Some(ts) => Some(parse_iso_utc(ts, "renewedAt")?),
            None => None,
        },
    })
}

fn valid_dns_rel_name(name: &str) -> bool {
    if name == "@" || name == "*" {
        return true;
    }
    if name.len() > 253 {
        return false;
    }
    let rest = name.strip_prefix("*.").unwrap_or(name);
    if rest.is_empty() {
        return false;
    }
    rest.split('.').all(|label| {
        let lb = label.as_bytes();
        !lb.is_empty()
            && lb.len() <= 63
            && (lb[0].is_ascii_lowercase() || lb[0].is_ascii_digit() || lb[0] == b'_')
            && (lb[lb.len() - 1].is_ascii_lowercase()
                || lb[lb.len() - 1].is_ascii_digit()
                || lb[lb.len() - 1] == b'_')
            && lb
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
    })
}

/// One record of the saved zone `zone` (an already validated zone name).
pub fn validate_dns_record(zone: &str, r: &DnsRecord) -> Result<DnsRecord> {
    if !valid_dns_rel_name(&r.name) {
        return Err(validation("invalid dns record name"));
    }
    let needs_priority = matches!(r.r#type, DnsRecordType::Mx | DnsRecordType::Srv);
    if needs_priority != r.priority.is_some() {
        return Err(validation(
            "MX and SRV records require priority; others forbid it",
        ));
    }
    let content = assert_line(&r.content, 4096, "content", false)?;
    if r.r#type == DnsRecordType::A {
        assert_ipv4(&content, "A record content")?;
    }
    if r.r#type == DnsRecordType::Aaaa {
        assert_ipv6(&content, "AAAA record content")?;
    }
    Ok(DnsRecord {
        id: assert_id(&r.id, "id")?,
        zone: zone.to_owned(),
        name: r.name.clone(),
        r#type: r.r#type,
        ttl: r.ttl,
        content,
        priority: r.priority,
    })
}

pub fn validate_dns_zone_file(z: &DnsZoneState) -> Result<DnsZoneState> {
    let zone_name = validate_domain_name(&z.name)?;
    if z.serial == 0 {
        return Err(validation("serial must be >= 1"));
    }
    let records = z
        .records
        .iter()
        .map(|r| validate_dns_record(&zone_name, r))
        .collect::<Result<Vec<_>>>()?;
    let replica = match &z.replica {
        Some(rep) => Some(DnsZoneReplica {
            peer: validate_domain_name(&rep.peer)?,
            digest: assert_sha256_hex(&rep.digest, "replica.digest")?,
            at: parse_iso_utc(&rep.at, "replica.at")?,
        }),
        None => None,
    };
    Ok(DnsZoneState {
        id: assert_id(&z.id, "id")?,
        account_id: assert_id_or_null(z.account_id.as_deref(), "accountId")?,
        name: zone_name,
        serial: z.serial,
        records,
        replica,
    })
}

pub fn valid_cron_schedule(s: &str) -> bool {
    if matches!(
        s,
        "@yearly" | "@annually" | "@monthly" | "@weekly" | "@daily" | "@hourly" | "@reboot"
    ) {
        return true;
    }
    let fields: Vec<&str> = s.split(' ').collect();
    if fields.len() != 5 {
        return false;
    }
    for (idx, field) in fields.iter().enumerate() {
        if field.is_empty() || field.len() > 64 {
            return false;
        }
        let ok = if idx < 3 {
            field
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'*' | b'/' | b',' | b'-'))
        } else {
            field
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'*' | b'/' | b',' | b'-'))
        };
        if !ok {
            return false;
        }
    }
    true
}

pub fn validate_cron_job(c: &CronJobState, default_account_id: &str) -> Result<CronJobState> {
    if !valid_cron_schedule(&c.schedule) {
        return Err(validation("invalid cron schedule"));
    }
    let account_id = if c.account_id.is_empty() {
        assert_id(default_account_id, "accountId")?
    } else {
        assert_id(&c.account_id, "accountId")?
    };
    if let Some(max_rt) = c.max_runtime_sec
        && !(1..=604_800).contains(&max_rt)
    {
        return Err(validation("maxRuntimeSec must be 1..=604800"));
    }
    Ok(CronJobState {
        id: assert_id(&c.id, "id")?,
        account_id,
        schedule: c.schedule.clone(),
        command: assert_line(&c.command, 4096, "command", false)?,
        comment: assert_line(&c.comment, 255, "comment", true)?,
        enabled: c.enabled,
        max_runtime_sec: c.max_runtime_sec,
    })
}

pub fn validate_domain_custom_config(
    cfg: &DomainCustomConfig,
    account: &StoredAccount,
    domains_by_id: &BTreeMap<Id, Domain>,
) -> Result<DomainCustomConfig> {
    let domain_id = assert_id(&cfg.domain_id, "domainId")?;
    let account_id = assert_id(&cfg.account_id, "accountId")?;
    if account_id != account.id {
        return Err(validation("custom config accountId mismatch"));
    }
    let dom = domains_by_id
        .get(&domain_id)
        .filter(|d| d.account_id == account.id)
        .ok_or_else(|| validation("custom config domain does not belong to account"))?;

    let mut responses = cfg.responses.clone();
    let mut seen = BTreeSet::new();
    responses
        .cache_bypass_paths
        .retain(|path| seen.insert(path.clone()));
    let updated_by = match cfg.updated_by.as_str() {
        "root" | "reseller" | "user" => cfg.updated_by.clone(),
        _ => "user".to_owned(),
    };
    Ok(DomainCustomConfig {
        domain_id,
        account_id,
        domain_name: dom.name.clone(),
        responses,
        updated_at: parse_iso_utc(&cfg.updated_at, "updatedAt")?,
        updated_by,
    })
}

pub fn validate_stored_server(s: &StoredServerSettings) -> Result<StoredServerSettings> {
    let settings = validate_server_settings(&s.settings, true)?;
    Ok(StoredServerSettings {
        settings,
        setup_completed_at: match &s.setup_completed_at {
            Some(ts) => Some(parse_iso_utc(ts, "setupCompletedAt")?),
            None => None,
        },
        updated_at: parse_iso_utc(&s.updated_at, "updatedAt")?,
    })
}

pub fn validate_server_settings(s: &ServerSettings, allow_prefork: bool) -> Result<ServerSettings> {
    if !allow_prefork && s.apache_mpm == ApacheMpm::Prefork {
        return Err(XpanelError::new(
            ErrorCode::EngineUnavailable,
            "settings.apacheMpm \"prefork\" is refused: xPanel requires mpm_itk",
        ));
    }
    if s.nameservers.len() > 8 {
        return Err(validation("at most 8 nameservers"));
    }
    let mut nameservers = Vec::with_capacity(s.nameservers.len());
    let mut seen_ns = BTreeSet::new();
    for ns in &s.nameservers {
        let canonical = validate_domain_name(ns)?;
        if !seen_ns.insert(canonical.clone()) {
            return Err(validation("nameservers must be distinct"));
        }
        nameservers.push(canonical);
    }
    let ports = [s.panel_port, s.ssh_port, s.backend_port, s.backend_tls_port];
    if ports.contains(&0) {
        return Err(validation("ports must be 1..65535"));
    }
    let mut port_set = BTreeSet::from([80u16, 443u16]);
    for p in ports {
        if !port_set.insert(p) {
            return Err(validation(
                "panel, ssh and backend ports must differ from each other and from 80/443",
            ));
        }
    }
    Ok(ServerSettings {
        hostname: validate_domain_name(&s.hostname)?,
        nameservers,
        admin_email: assert_email(&s.admin_email, "adminEmail")?,
        engine: s.engine,
        apache_mpm: s.apache_mpm,
        panel_port: s.panel_port,
        ssh_port: s.ssh_port,
        nginx: s.nginx.clone(),
        apache: s.apache.clone(),
        backend_port: s.backend_port,
        backend_tls_port: s.backend_tls_port,
        default_site: s.default_site.clone(),
        default_php_version: s
            .default_php_version
            .as_deref()
            .map(validate_default_php_version)
            .transpose()?,
        php_function_exceptions: s.php_function_exceptions.clone(),
        php_ini: s
            .php_ini
            .as_ref()
            .map(validate_server_php_ini)
            .transpose()?,
        php_pool_defaults: s
            .php_pool_defaults
            .as_ref()
            .map(validate_php_pool_defaults)
            .transpose()?,
        web: s.web.clone(),
        ftp: s.ftp.clone(),
        ssh: s
            .ssh
            .as_ref()
            .map(|ssh| validate_server_ssh_settings(ssh, &port_set))
            .transpose()?,
        default_ttl: s.default_ttl,
        host_tuning: s
            .host_tuning
            .as_ref()
            .map(validate_host_tuning)
            .transpose()?,
    })
}

/// Rendered into sysctl, journald and the PHP-FPM command line, so every value is bounded here.
fn validate_host_tuning(t: &HostTuning) -> Result<HostTuning> {
    for (name, value, range) in [
        ("swappiness", t.swappiness, 0..=200),
        ("somaxconn", t.somaxconn, 128..=65_535),
        ("fileMax", t.file_max, 65_536..=i64::MAX as u64),
        ("journalMaxUseMib", t.journal_max_use_mib, 64..=1_048_576),
        ("opcacheMemoryMib", t.opcache_memory_mib, 8..=4096),
        ("opcacheFiles", t.opcache_files, 200..=1_000_000),
    ] {
        if value.is_some_and(|v| !range.contains(&v)) {
            return Err(validation(format!(
                "hostTuning.{name} must be between {} and {}",
                range.start(),
                range.end()
            )));
        }
    }
    Ok(t.clone())
}

pub const SSH_ROOT_LOGINS: [&str; 4] = ["prohibit-password", "no", "yes", "forced-commands-only"];

/// The SSH sign-in policy is rendered into the sshd drop-in, so every value is checked here.
/// `taken` holds the server's other ports; the old port kept open during a port move may not be one.
fn validate_server_ssh_settings(
    ssh: &ServerSshSettings,
    taken: &BTreeSet<u16>,
) -> Result<ServerSshSettings> {
    if !ssh.password_auth && !ssh.pubkey_auth {
        return Err(XpanelError::new(
            ErrorCode::NoAuthMethod,
            "password and key sign-in cannot both be off",
        ));
    }
    if !SSH_ROOT_LOGINS.contains(&ssh.root_login.as_str()) {
        return Err(validation(
            "rootLogin is not a supported root sign-in policy",
        ));
    }
    if let Some(p) = ssh.previous_port
        && (p == 0 || taken.contains(&p))
    {
        return Err(validation(
            "previousPort must be 1-65535 and not another server port",
        ));
    }
    Ok(ssh.clone())
}

/// The version that only old sites need is never the one a new site gets.
fn validate_default_php_version(version: &str) -> Result<String> {
    if version == PHP_FROM_SOURCE {
        return Err(validation(
            "the makers of PHP 5.4 ended all fixes for it, so it cannot be the server's default",
        ));
    }
    Ok(version.to_owned())
}

/// Server php.ini values per PHP version. The directive rules are applied by the panel before
/// saving (`xpanel_os::validate::sanitize_php_ini`); here the shape is bounded.
pub fn validate_server_php_ini(
    by_version: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<BTreeMap<String, BTreeMap<String, String>>> {
    let mut out = BTreeMap::new();
    for (version, ini) in by_version {
        assert_php_version_shape(version)?;
        if ini.len() > 64 {
            return Err(validation("at most 64 php.ini directives may be set"));
        }
        if ini.iter().any(|(k, v)| {
            k.is_empty() || k.len() > 64 || v.is_empty() || v.len() > 256 || v.contains('\n')
        }) {
            return Err(validation("php.ini directives need a name and a value"));
        }
        if !ini.is_empty() {
            out.insert(version.clone(), ini.clone());
        }
    }
    Ok(out)
}

/// The two upload sizes are not values of the server's php.ini: every pool takes them from the
/// largest upload of the web server settings.
pub fn refuse_server_upload_sizes(ini: &BTreeMap<String, String>) -> Result<()> {
    if UPLOAD_SIZE_DIRECTIVES.iter().any(|k| ini.contains_key(*k)) {
        return Err(validation(
            "post_max_size and upload_max_filesize follow the largest upload to a site; change it on the Web server page",
        ));
    }
    Ok(())
}

fn assert_php_version_shape(version: &str) -> Result<()> {
    let parts: Vec<&str> = version.split('.').collect();
    if parts.len() != 2
        || parts
            .iter()
            .any(|p| p.is_empty() || p.len() > 2 || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(validation("php.version must look like 8.3"));
    }
    Ok(())
}

/// Pool defaults follow php-fpm's own bounds, with no plan cap at server level.
pub fn validate_php_pool_defaults(fpm: &FpmSettings) -> Result<FpmSettings> {
    let v = validate_fpm(fpm, Limit::Unlimited)?;
    if !(1..=10_000_000).contains(&v.max_requests) {
        return Err(validation("max requests must be from 1 to 10000000"));
    }
    if !(1..=86_400).contains(&v.process_idle_timeout_sec) {
        return Err(validation(
            "process idle timeout must be from 1 to 86400 seconds",
        ));
    }
    Ok(v)
}

pub fn validate_prefix_list(name: &str, entries: &[String]) -> Result<PrefixList> {
    let b = name.as_bytes();
    if b.is_empty()
        || b.len() > 24
        || !b[0].is_ascii_lowercase()
        || !b
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
    {
        return Err(validation("list name must match [a-z][a-z0-9_]{0,23}"));
    }
    if entries.len() > 65_536 {
        return Err(validation("prefix list entries must be <= 65536"));
    }
    let mut canonical = Vec::with_capacity(entries.len());
    for entry in entries {
        canonical.push(assert_cidr(entry, "prefix list entry")?);
    }
    Ok(PrefixList {
        name: name.to_owned(),
        entries: canonical,
    })
}

pub fn validate_prefix_lists(lists: &[PrefixList]) -> Result<Vec<PrefixList>> {
    if lists.len() > 256 {
        return Err(validation("prefixLists must have at most 256 lists"));
    }
    let mut out = Vec::with_capacity(lists.len());
    let mut seen = BTreeSet::new();
    for l in lists {
        let valid = validate_prefix_list(&l.name, &l.entries)?;
        if !seen.insert(valid.name.clone()) {
            return Err(validation(format!(
                "duplicate prefix list \"{}\"",
                valid.name
            )));
        }
        out.push(valid);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

pub fn validate_firewall_rule(rule: &FirewallRule) -> Result<FirewallRule> {
    let rb = rule.id.as_bytes();
    if rb.is_empty()
        || rb.len() > 64
        || !rb[0].is_ascii_alphanumeric()
        || !rb
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
    {
        return Err(validation(
            "rule id must be 1-64 letters, digits, '_' or '-'",
        ));
    }
    if rule.comment.len() > 128 || !rule.comment.chars().all(firewall_comment_char) {
        return Err(validation(
            "comment must be at most 128 bytes of letters, digits, spaces and ._,:;()/@+#=%&!?*'[]-",
        ));
    }
    let source = match &rule.source {
        Some(s) => Some(assert_cidr(s, "rule.source")?),
        None => None,
    };
    if let Some(port) = &rule.port
        && parse_port_spec(port).is_none()
    {
        return Err(validation("port must be 1-65535 or a range like 8000-8100"));
    }
    if rule.port.is_some() && rule.protocol.is_none() {
        return Err(validation("a port needs a protocol (tcp, udp or both)"));
    }
    if let Some(list) = &rule.list {
        validate_prefix_list(list, &[])?;
    }
    if let Some(target) = &rule.forward_to {
        let (ip, _) = parse_forward_target(target).ok_or_else(|| {
            validation(
                "forwardTo must be ip:port or [ipv6]:port and may not be loopback, unspecified, link-local, multicast or broadcast",
            )
        })?;
        if rule.port.as_deref().is_some_and(|p| p.contains('-')) {
            return Err(validation(
                "forward rules take a single public port, not a range",
            ));
        }
        if let Some(src) = source.as_deref().and_then(parse_cidr_str)
            && src.version != ip.version
        {
            return Err(validation(
                "source and forward target must be the same IP family",
            ));
        }
    }
    match rule.kind {
        FirewallRuleKind::Port => {
            if rule.port.is_none() || rule.forward_to.is_some() || rule.list.is_some() {
                return Err(validation("invalid port firewall rule fields"));
            }
        }
        FirewallRuleKind::Ip => {
            if source.is_none() || rule.forward_to.is_some() || rule.list.is_some() {
                return Err(validation("invalid ip firewall rule fields"));
            }
        }
        FirewallRuleKind::Forward => {
            if rule.port.is_none()
                || rule.forward_to.is_none()
                || rule.list.is_some()
                || rule.action != FirewallAction::Accept
            {
                return Err(validation("invalid forward firewall rule fields"));
            }
        }
        FirewallRuleKind::Icmp => {
            if rule.port.is_some()
                || rule.forward_to.is_some()
                || rule.list.is_some()
                || rule.protocol.is_some()
            {
                return Err(validation("invalid icmp firewall rule fields"));
            }
        }
        FirewallRuleKind::PrefixList => {
            if rule.list.is_none() || source.is_some() || rule.forward_to.is_some() {
                return Err(validation("invalid prefix-list firewall rule fields"));
            }
        }
    }
    Ok(FirewallRule {
        id: rule.id.clone(),
        kind: rule.kind,
        action: rule.action,
        protocol: rule.protocol,
        port: rule.port.clone(),
        source,
        forward_to: rule.forward_to.clone(),
        list: rule.list.clone(),
        comment: rule.comment.clone(),
        enabled: rule.enabled,
    })
}

/// Letters, digits, marks and the punctuation nft reads inside a quoted comment; never `"` or `\\`.
fn firewall_comment_char(c: char) -> bool {
    c.is_alphanumeric()
        || matches!(
            c,
            ' ' | '_'
                | '.'
                | ','
                | ':'
                | ';'
                | '('
                | ')'
                | '/'
                | '@'
                | '+'
                | '#'
                | '='
                | '%'
                | '&'
                | '!'
                | '?'
                | '*'
                | '\''
                | '['
                | ']'
                | '-'
        )
}

/// `80` or `8000-8100`; a range runs upwards (`80-80` is written `80`).
pub fn parse_port_spec(input: &str) -> Option<(u16, u16)> {
    let one = |p: &str| -> Option<u16> {
        if p.is_empty()
            || p.len() > 5
            || p.starts_with('0')
            || !p.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        p.parse::<u32>()
            .ok()
            .filter(|n| (1..=65535).contains(n))
            .map(|n| n as u16)
    };
    match input.split_once('-') {
        None => one(input).map(|p| (p, p)),
        Some((a, b)) => {
            let (from, to) = (one(a)?, one(b)?);
            (from < to).then_some((from, to))
        }
    }
}

fn is_unusable_forward_target(ip: ParsedIp) -> bool {
    let v = ip.value;
    if v == 0 {
        return true;
    }
    if ip.version == 4 {
        v >> 24 == 127 || v >> 24 == 0 || v >> 16 == 0xa9fe || v >> 28 >= 0xe
    } else {
        v == 1 || v >> 118 == 0x3fa || v >> 120 == 0xff
    }
}

/// `a.b.c.d:port` or `[v6]:port`; refuses loopback, unspecified, link-local, multicast,
/// reserved and broadcast targets.
pub fn parse_forward_target(input: &str) -> Option<(ParsedIp, u16)> {
    if input.len() > 64 {
        return None;
    }
    let (host, port) = input.rsplit_once(':')?;
    let (ip, bracketed) = match host.strip_prefix('[') {
        Some(inner) => (parse_ip_str(inner.strip_suffix(']')?)?, true),
        None => {
            if host.contains(':') {
                return None;
            }
            (parse_ip_str(host)?, false)
        }
    };
    if bracketed != (ip.version == 6) || is_unusable_forward_target(ip) {
        return None;
    }
    let (p, q) = parse_port_spec(port)?;
    (p == q).then_some((ip, p))
}

/// The server ports a rule list is checked against before it is stored.
#[derive(Debug, Clone)]
pub struct FirewallPorts {
    pub ssh_port: u16,
    pub panel_port: u16,
    pub backend_ports: Vec<u16>,
}

fn is_loopback_source(c: ParsedCidr) -> bool {
    if c.version == 4 {
        c.prefix >= 8 && c.value >> 24 == 127
    } else {
        c.prefix == 128 && c.value == 1
    }
}

/// List-level checks, the same ones the nftables renderer relies on, run on every stored rule
/// (disabled ones too, so a stored rule is always safe to enable):
/// - an accept opens a backend port only from loopback (the web server is the only way in);
/// - a forward never takes the panel, SSH, web, Web Disk or a backend port.
pub fn validate_firewall_rule_set(rules: &[FirewallRule], ports: &FirewallPorts) -> Result<()> {
    let mut backend: Vec<u16> = ports.backend_ports.clone();
    backend.extend(MANAGEMENT_BACKEND_PORTS);
    let mut reserved: Vec<u16> = vec![ports.ssh_port, ports.panel_port, 80, 443];
    reserved.extend(MANAGEMENT_PUBLIC_PORTS);
    reserved.extend(DAV_PUBLIC_PORTS);
    reserved.extend(&backend);
    for r in rules {
        let Some((from, to)) = r.port.as_deref().and_then(parse_port_spec) else {
            continue;
        };
        let covers = |list: &[u16]| list.iter().any(|p| (from..=to).contains(p));
        if r.kind == FirewallRuleKind::Forward {
            if covers(&reserved) {
                return Err(validation(format!(
                    "rule {}: forwards may not take the panel, SSH, HTTP(S) or backend ports",
                    r.id
                )));
            }
        } else if r.action == FirewallAction::Accept
            && covers(&backend)
            && !r
                .source
                .as_deref()
                .and_then(parse_cidr_str)
                .is_some_and(is_loopback_source)
        {
            return Err(validation(format!(
                "rule {}: backend ports accept loopback only",
                r.id
            )));
        }
    }
    Ok(())
}

pub fn validate_firewall_rules(rules: &[FirewallRule]) -> Result<Vec<FirewallRule>> {
    if rules.len() > 4096 {
        return Err(validation("too many firewall rules"));
    }
    let mut out = Vec::with_capacity(rules.len());
    let mut seen = BTreeSet::new();
    for r in rules {
        let valid = validate_firewall_rule(r)?;
        if !seen.insert(valid.id.clone()) {
            return Err(validation(format!("duplicate rule id \"{}\"", valid.id)));
        }
        out.push(valid);
    }
    Ok(out)
}

pub fn validate_stored_firewall_state(f: &StoredFirewallState) -> Result<StoredFirewallState> {
    let rules = validate_firewall_rules(&f.rules)?;
    let prefix_lists = validate_prefix_lists(&f.prefix_lists)?;
    let names: BTreeSet<&str> = prefix_lists.iter().map(|l| l.name.as_str()).collect();
    for r in &rules {
        if let Some(list) = &r.list
            && !names.contains(list.as_str())
        {
            return Err(validation(format!("prefix list \"{list}\" does not exist")));
        }
    }
    let countries = f.countries.as_ref().map(validate_country_policy);
    Ok(StoredFirewallState {
        rules,
        prefix_lists,
        enabled: f.enabled,
        block_ping: f.block_ping,
        doors: validate_firewall_doors(&f.doors)?,
        countries: countries.transpose()?,
        trusted: address_list(&f.trusted, "trusted address", FIREWALL_ADDRESSES_MAX)?,
        every_port: f.every_port,
    })
}

/// The services with a door. Everybody reaches the websites, mail delivery and DNS.
pub const FIREWALL_DOORS: [&str; 7] = ["ssh", "admin", "panel", "webmail", "mail", "files", "ftp"];
pub const FIREWALL_ADDRESSES_MAX: usize = 256;

/// Each address once, in the order it was written.
fn address_list(raw: &[String], what: &str, max: usize) -> Result<Vec<String>> {
    if raw.len() > max {
        return Err(validation(format!("at most {max} addresses: {what}")));
    }
    let mut out: Vec<String> = Vec::with_capacity(raw.len());
    for entry in raw {
        let cidr = assert_cidr(entry, what)?;
        if parse_cidr_str(&cidr).is_none_or(|c| c.prefix == 0) {
            return Err(validation(format!(
                "{what}: a list of every address is no list"
            )));
        }
        if !out.contains(&cidr) {
            out.push(cidr);
        }
    }
    Ok(out)
}

fn validate_firewall_doors(
    doors: &BTreeMap<String, FirewallDoor>,
) -> Result<BTreeMap<String, FirewallDoor>> {
    let mut out = BTreeMap::new();
    for (id, door) in doors {
        if !FIREWALL_DOORS.contains(&id.as_str()) {
            return Err(validation(format!("\"{id}\" is not a service with a door")));
        }
        if id == "admin" && door.mode == DoorMode::Closed {
            return Err(validation(
                "the administration panel cannot be closed for everybody; choose who enters",
            ));
        }
        let sources = address_list(&door.sources, "address let in", FIREWALL_ADDRESSES_MAX)?;
        if door.mode == DoorMode::Chosen && sources.is_empty() {
            return Err(validation("name at least one address that enters"));
        }
        // An open door that keeps no address says nothing.
        if door.mode != DoorMode::Open || !sources.is_empty() {
            out.insert(
                id.clone(),
                FirewallDoor {
                    mode: door.mode,
                    sources,
                },
            );
        }
    }
    Ok(out)
}

fn validate_country_policy(policy: &CountryPolicy) -> Result<CountryPolicy> {
    let codes: BTreeSet<String> = policy
        .codes
        .iter()
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if codes.is_empty() || codes.len() > 250 {
        return Err(validation("name 1 to 250 countries"));
    }
    if codes
        .iter()
        .any(|c| c.len() != 2 || !c.bytes().all(|b| b.is_ascii_uppercase()))
    {
        return Err(validation("a country is its two-letter code, as in PS"));
    }
    Ok(CountryPolicy {
        codes: codes.into_iter().collect(),
        ..policy.clone()
    })
}

pub fn firewall_policy(stored: StoredFirewallState) -> FirewallState {
    let enabled = stored.enabled.unwrap_or(!stored.rules.is_empty());
    let block_ping = stored.block_ping.unwrap_or(false);
    FirewallState {
        rules: stored.rules,
        prefix_lists: stored.prefix_lists,
        enabled,
        block_ping,
        doors: stored.doors,
        countries: stored.countries,
        trusted: stored.trusted,
        every_port: stored.every_port,
    }
}

pub fn firewall_revision(state: &FirewallState) -> String {
    sha256_hex(&serde_json::to_vec(state).unwrap_or_default())
}

pub fn validate_server_ip_entry(e: &ServerIpEntry) -> Result<ServerIpEntry> {
    let id = assert_id(&e.id, "id")?;
    let (address, version) = canonical_ip(&e.address, "address")?;
    if e.version != version {
        return Err(validation("IP family does not match address"));
    }
    let max_prefix = if version == 4 { 32 } else { 128 };
    if e.prefix_length < 1 || e.prefix_length > max_prefix {
        return Err(validation(format!("prefixLength must be 1..{max_prefix}")));
    }
    if e.interface_name.is_empty()
        || e.interface_name.len() > 32
        || !e.interface_name.as_bytes()[0].is_ascii_alphanumeric()
    {
        return Err(validation("invalid network interface name"));
    }
    let owner_id = match e.owner_kind {
        IpOwnerKind::Root => {
            if e.owner_id.is_some() {
                return Err(validation("root-owned IP entry must have ownerId: null"));
            }
            None
        }
        IpOwnerKind::Reseller | IpOwnerKind::Account => {
            let oid = e
                .owner_id
                .as_deref()
                .ok_or_else(|| validation("non-root IP entry requires ownerId"))?;
            Some(assert_id(oid, "ownerId")?)
        }
    };
    if e.is_primary && (e.role != IpRole::Shared || e.owner_kind != IpOwnerKind::Root) {
        return Err(validation("the default IP must be root-owned and shared"));
    }
    if e.reserved == Some(true) && e.is_primary {
        return Err(validation("the default IP cannot be reserved"));
    }
    let ptr_hostname = match &e.ptr_hostname {
        Some(h) if !h.is_empty() => Some(validate_domain_name(h)?),
        _ => None,
    };
    let public_address = match &e.public_address {
        Some(pa) => {
            let (public, public_version) = canonical_ip(pa, "publicAddress")?;
            let ip: std::net::IpAddr = public
                .parse()
                .map_err(|_| validation("publicAddress must be an IP address"))?;
            let unroutable = match ip {
                std::net::IpAddr::V4(v4) => {
                    v4.is_loopback()
                        || v4.is_link_local()
                        || v4.is_multicast()
                        || v4.is_unspecified()
                }
                std::net::IpAddr::V6(v6) => {
                    v6.is_loopback()
                        || v6.is_multicast()
                        || v6.is_unspecified()
                        || v6.segments()[0] & 0xffc0 == 0xfe80
                }
            };
            if public_version != version
                || public == address
                || unroutable
                || crate::account_moves::is_private_address(&public)
            {
                return Err(validation(
                    "publicAddress must be another public address of the same IP version",
                ));
            }
            Some(public)
        }
        None => None,
    };
    let releasing = match &e.releasing {
        Some(rel) => Some(crate::types::IpReleasingHold {
            account_id: assert_id(&rel.account_id, "releasing.accountId")?,
            since: parse_iso_utc(&rel.since, "releasing.since")?,
        }),
        None => None,
    };
    Ok(ServerIpEntry {
        id,
        address,
        version,
        prefix_length: e.prefix_length,
        interface_name: e.interface_name.clone(),
        role: e.role,
        owner_kind: e.owner_kind,
        owner_id,
        ptr_hostname,
        is_primary: e.is_primary,
        notes: e.notes.clone(),
        reserved: e.reserved,
        public_address,
        releasing,
    })
}

pub fn validate_ip_pool(entries: &[ServerIpEntry]) -> Result<Vec<ServerIpEntry>> {
    if entries.len() > 4096 {
        return Err(validation("IP pool must contain at most 4096 entries"));
    }
    let mut out = Vec::with_capacity(entries.len());
    let mut ids = BTreeSet::new();
    let mut addrs = BTreeSet::new();
    let mut primary_families = BTreeSet::new();
    for e in entries {
        let valid = validate_server_ip_entry(e)?;
        if !ids.insert(valid.id.clone()) || !addrs.insert(valid.address.clone()) {
            return Err(validation("duplicate IP pool ID or canonical address"));
        }
        if valid.is_primary && !primary_families.insert(valid.version) {
            return Err(validation(
                "only one default shared IP is allowed per address family",
            ));
        }
        out.push(valid);
    }
    out.sort_by(|a, b| a.address.cmp(&b.address));
    Ok(out)
}

pub fn validate_ipv6_ranges(ranges: &[Ipv6Range]) -> Result<Vec<Ipv6Range>> {
    if ranges.len() > 4096 {
        return Err(validation("IPv6 ranges must have at most 4096 entries"));
    }
    let mut out = Vec::with_capacity(ranges.len());
    let mut ids = BTreeSet::new();
    let mut parsed_list: Vec<ParsedCidr> = Vec::with_capacity(ranges.len());
    for r in ranges {
        let id = assert_id(&r.id, "id")?;
        if !ids.insert(id.clone()) {
            return Err(validation("duplicate IPv6 range id"));
        }
        let cidr = parse_cidr_str(&r.cidr)
            .filter(|c| c.version == 6 && c.prefix >= 8)
            .ok_or_else(|| validation("cidr must be an IPv6 network /8 to /128"))?;
        for prev in &parsed_list {
            let min_prefix = cidr.prefix.min(prev.prefix) as u32;
            let shift = 128 - min_prefix;
            if (cidr.value >> shift) == (prev.value >> shift) {
                return Err(validation("IPv6 ranges overlap"));
            }
        }
        parsed_list.push(cidr);
        let owner_id = match r.owner_kind {
            IpOwnerKind::Root => {
                if r.owner_id.is_some() {
                    return Err(validation("root IPv6 range must have ownerId: null"));
                }
                None
            }
            IpOwnerKind::Reseller | IpOwnerKind::Account => Some(assert_id(
                r.owner_id
                    .as_deref()
                    .ok_or_else(|| validation("ownerId required"))?,
                "ownerId",
            )?),
        };
        out.push(Ipv6Range {
            id,
            cidr: format!(
                "{}/{}",
                format_ip(ParsedIp {
                    version: 6,
                    value: cidr.value
                }),
                cidr.prefix
            ),
            owner_kind: r.owner_kind,
            owner_id,
            notes: assert_line(&r.notes, 255, "notes", true)?,
        });
    }
    out.sort_by(|a, b| a.cidr.cmp(&b.cidr));
    Ok(out)
}

pub fn validate_mail_ip_config(cfg: &MailIpConfig) -> Result<MailIpConfig> {
    let default_ipv4 = match &cfg.default_ipv4 {
        Some(ip) if !ip.is_empty() => Some(assert_ipv4(ip, "defaultIpv4")?),
        _ => None,
    };
    let default_ipv6 = match &cfg.default_ipv6 {
        Some(ip) if !ip.is_empty() => Some(assert_ipv6(ip, "defaultIpv6")?),
        _ => None,
    };
    let default_helo = match &cfg.default_helo {
        Some(h) if !h.is_empty() => Some(validate_domain_name(h)?),
        _ => None,
    };
    if cfg.domain_overrides.len() > 2048 {
        return Err(validation("at most 2048 domain mail IP overrides allowed"));
    }
    let mut seen = BTreeSet::new();
    let mut overrides = Vec::with_capacity(cfg.domain_overrides.len());
    for item in &cfg.domain_overrides {
        let domain_name = validate_domain_name(&item.domain_name)?;
        if !seen.insert(domain_name.clone()) {
            return Err(validation(format!(
                "duplicate mail IP override for domain \"{domain_name}\""
            )));
        }
        let ipv4 = match &item.ipv4 {
            Some(ip) if !ip.is_empty() => Some(assert_ipv4(ip, "override.ipv4")?),
            _ => None,
        };
        let ipv6 = match &item.ipv6 {
            Some(ip) if !ip.is_empty() => Some(assert_ipv6(ip, "override.ipv6")?),
            _ => None,
        };
        let helo_hostname = match &item.helo_hostname {
            Some(h) if !h.is_empty() => Some(validate_domain_name(h)?),
            _ => None,
        };
        if ipv4.is_none() && ipv6.is_none() && helo_hostname.is_none() {
            return Err(validation(format!(
                "mail override for \"{domain_name}\" must specify ipv4, ipv6, or heloHostname"
            )));
        }
        overrides.push(DomainMailIpOverride {
            domain_name,
            ipv4,
            ipv6,
            helo_hostname,
        });
    }
    overrides.sort_by(|a, b| a.domain_name.cmp(&b.domain_name));
    Ok(MailIpConfig {
        mode: cfg.mode,
        default_ipv4,
        default_ipv6,
        default_helo,
        domain_overrides: overrides,
    })
}

pub fn normalize_reference_kind(kind: &str) -> Result<String> {
    let trimmed = kind.trim();
    if trimmed.is_empty() {
        return Err(validation(
            "reference kind must be a non-empty ASCII string",
        ));
    }
    let mapped = match trimmed.to_ascii_lowercase().as_str() {
        "job" | "jobs" => Some("JOB"),
        "bkp" | "backup" | "backups" => Some("BKP"),
        "mig" | "migration" | "migrations" | "transfer" => Some("MIG"),
        "gen" | "generation" | "generations" => Some("GEN"),
        "upg" | "upgrade" | "upgrades" => Some("UPG"),
        _ => None,
    };
    if let Some(m) = mapped {
        return Ok(m.to_owned());
    }
    if (2..=8).contains(&trimmed.len()) && trimmed.bytes().all(|b| b.is_ascii_uppercase()) {
        return Ok(trimmed.to_owned());
    }
    Err(validation(format!("invalid reference kind \"{trimmed}\"")))
}

pub fn format_short_reference(kind: &str, sequence: u64) -> Result<String> {
    let prefix = normalize_reference_kind(kind)?;
    if sequence == 0 || sequence > 999_999_999 {
        return Err(validation("sequence must be 1..=999999999"));
    }
    Ok(format!("{prefix}-{sequence:06}"))
}

pub fn validate_short_reference(reference: &str, field: &str) -> Result<String> {
    let Some((prefix, digits)) = reference.split_once('-') else {
        return Err(validation(format!(
            "{field} must be a canonical ASCII reference (e.g. JOB-000001)"
        )));
    };
    if !(2..=8).contains(&prefix.len())
        || !prefix.bytes().all(|b| b.is_ascii_uppercase())
        || !(6..=12).contains(&digits.len())
        || !digits.bytes().all(|b| b.is_ascii_digit())
        || digits.parse::<u64>().unwrap_or(0) == 0
    {
        return Err(validation(format!(
            "{field} must be a canonical ASCII reference (e.g. JOB-000001)"
        )));
    }
    Ok(reference.to_owned())
}

pub fn validate_state_authority(auth: &StateAuthorityMetadata) -> Result<StateAuthorityMetadata> {
    if let Some(cid) = &auth.committed_lease_id {
        assert_id(cid, "committedLeaseId")?;
    }
    let updated_at = parse_iso_utc(&auth.updated_at, "updatedAt")?;
    let mut references = BTreeMap::new();
    for (raw_key, &count) in &auth.references {
        let prefix = normalize_reference_kind(raw_key)?;
        if count > 999_999_999 {
            return Err(validation(format!("references.{prefix} exceeds 999999999")));
        }
        references.insert(prefix, count);
    }
    let allocated_references = match &auth.allocated_references {
        Some(map) if !map.is_empty() => {
            let mut out = BTreeMap::new();
            for (k, rec) in map {
                let kind = normalize_reference_kind(&rec.kind)?;
                let reference = validate_short_reference(&rec.r#ref, "allocatedReference.ref")?;
                if reference != format_short_reference(&kind, rec.sequence)? {
                    return Err(validation(format!(
                        "allocatedReference.ref \"{reference}\" does not match {kind} sequence {}",
                        rec.sequence
                    )));
                }
                if references.get(&kind).copied().unwrap_or(0) < rec.sequence {
                    return Err(validation(format!(
                        "allocatedReference sequence {} exceeds counter for {kind}",
                        rec.sequence
                    )));
                }
                let entity_id = match &rec.entity_id {
                    Some(eid) => Some(assert_line(eid, 128, "entityId", false)?),
                    None => None,
                };
                out.insert(
                    k.clone(),
                    AllocatedReferenceRecord {
                        r#ref: reference,
                        kind,
                        sequence: rec.sequence,
                        entity_id,
                        allocated_at: parse_iso_utc(&rec.allocated_at, "allocatedAt")?,
                    },
                );
            }
            Some(out)
        }
        _ => None,
    };

    Ok(StateAuthorityMetadata {
        committed_lease_id: auth
            .committed_lease_id
            .as_ref()
            .map(|s| s.to_ascii_lowercase()),
        revision: auth.revision,
        fencing_token: auth.fencing_token,
        updated_at,
        references,
        allocated_references,
    })
}

/// Computes the deterministic SHA-256 checksum of the desired-state tree matching
/// `checksumStateTree` in `packages/state/src/validate-state.ts`.
pub fn checksum_state_tree(tree: &StateSnapshot) -> String {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct ServerPart<'a> {
        settings: &'a ServerSettings,
        setup_completed_at: &'a Option<String>,
    }

    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct CustomCfgPart<'a> {
        domain_id: &'a str,
        account_id: &'a str,
        #[serde(flatten)]
        responses: &'a SiteResponses,
    }

    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct ChecksumPayload<'a> {
        server: Option<ServerPart<'a>>,
        firewall: &'a StoredFirewallState,
        feature_lists: &'a [FeatureList],
        plans: &'a [Plan],
        resellers: &'a [StoredReseller],
        accounts: &'a [StoredAccount],
        domains: &'a [Domain],
        service_users: &'a [StoredServiceUser],
        databases: &'a [Database],
        database_users: &'a [StoredDatabaseUser],
        certificates: &'a [StoredCertificate],
        zones: &'a [DnsZoneState],
        cron_jobs: &'a [CronJobState],
        #[serde(skip_serializing_if = "Option::is_none")]
        domain_custom_configs: Option<Vec<CustomCfgPart<'a>>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        ip_pool: Option<&'a [ServerIpEntry]>,
        #[serde(skip_serializing_if = "Option::is_none")]
        ipv6_ranges: Option<&'a [Ipv6Range]>,
        #[serde(skip_serializing_if = "Option::is_none")]
        acl_lists: Option<&'a [ResellerAclList]>,
        #[serde(skip_serializing_if = "Option::is_none")]
        mail_ip_config: Option<&'a MailIpConfig>,
        #[serde(skip_serializing_if = "Option::is_none")]
        mail_routing: Option<&'a MailRoutingState>,
        #[serde(skip_serializing_if = "Option::is_none")]
        postgresql_databases: Option<&'a [Database]>,
        #[serde(skip_serializing_if = "Option::is_none")]
        postgresql_users: Option<&'a [StoredPostgresqlUser]>,
    }

    let domain_custom_configs = tree
        .domain_custom_configs
        .as_ref()
        .filter(|v| !v.is_empty())
        .map(|list| {
            list.iter()
                .map(|c| CustomCfgPart {
                    domain_id: &c.domain_id,
                    account_id: &c.account_id,
                    responses: &c.responses,
                })
                .collect()
        });

    let has_pg = tree
        .postgresql_users
        .as_ref()
        .is_some_and(|u| !u.is_empty());

    let payload = ChecksumPayload {
        server: tree.server.as_ref().map(|s| ServerPart {
            settings: &s.settings,
            setup_completed_at: &s.setup_completed_at,
        }),
        firewall: &tree.firewall,
        feature_lists: &tree.feature_lists,
        plans: &tree.plans,
        resellers: &tree.resellers,
        accounts: &tree.accounts,
        domains: &tree.domains,
        service_users: &tree.service_users,
        databases: &tree.databases,
        database_users: &tree.database_users,
        certificates: &tree.certificates,
        zones: &tree.zones,
        cron_jobs: &tree.cron_jobs,
        domain_custom_configs,
        ip_pool: tree.ip_pool.as_deref().filter(|v| !v.is_empty()),
        ipv6_ranges: tree.ipv6_ranges.as_deref().filter(|v| !v.is_empty()),
        acl_lists: tree.acl_lists.as_deref().filter(|v| !v.is_empty()),
        mail_ip_config: tree.mail_ip_config.as_ref(),
        mail_routing: tree.mail_routing.as_ref(),
        postgresql_databases: if has_pg {
            Some(tree.postgresql_databases.as_deref().unwrap_or(&[]))
        } else {
            None
        },
        postgresql_users: if has_pg {
            tree.postgresql_users.as_deref()
        } else {
            None
        },
    };

    let json = serde_json::to_vec(&payload).unwrap_or_default();
    sha256_hex(&json)
}

/// The API and the nginx compiler must agree on every stored cache key. Only an absent
/// file gets the server default. A disabled cache can have no epoch until it is enabled.
pub fn edge_cache_setting<'a>(
    account_id: &str,
    saved: &'a serde_json::Value,
) -> Result<(bool, Option<&'a str>)> {
    let invalid = || {
        XpanelError::new(
            ErrorCode::Validation,
            format!("saved cache settings of account {account_id} are invalid"),
        )
    };
    let enabled = saved["enabled"].as_bool().ok_or_else(invalid)?;
    let epoch = match saved.get("epoch") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .filter(|s| {
                    (1..=16).contains(&s.len())
                        && s.bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                })
                .ok_or_else(invalid)?,
        ),
    };
    Ok((enabled, epoch))
}

pub fn panel_config_revision(namespace: &str, raw: &serde_json::Value) -> String {
    #[derive(Serialize)]
    struct RevPayload<'a> {
        namespace: &'a str,
        value: &'a serde_json::Value,
    }
    let bytes = serde_json::to_vec(&RevPayload {
        namespace,
        value: raw,
    })
    .unwrap_or_default();
    sha256_hex(&bytes)
}

// ---------------------------------------------------------------------------
// Panel Branding, Settings, Gate, Access & Sign-In Validators
// ---------------------------------------------------------------------------

pub fn validate_panel_branding_fields(f: &PanelBrandingFields) -> Result<PanelBrandingFields> {
    let check_plain = |s: &str, max: usize, field: &str| -> Result<String> {
        if s.chars().count() > max
            || has_unsafe_text_chars(s)
            || s.contains('<')
            || s.contains('>')
            || s.trim() != s
        {
            return Err(validation(format!(
                "{field} is plain text of at most {max} characters, without \"<\" or \">\""
            )));
        }
        Ok(s.to_owned())
    };
    let support_url = check_plain(&f.support_url, 2048, "supportUrl")?;
    if !support_url.is_empty()
        && (!support_url.starts_with("https://")
            || support_url.contains('@')
            || support_url
                .chars()
                .any(|c| c.is_whitespace() || c == '"' || c == '\''))
    {
        return Err(validation("supportUrl must be an https:// address"));
    }
    let support_email = check_plain(&f.support_email, 254, "supportEmail")?;
    if !support_email.is_empty() {
        assert_email(&support_email, "supportEmail")?;
    }
    if f.default_theme != "light" && f.default_theme != "dark" {
        return Err(validation("defaultTheme must be light or dark"));
    }
    if f.default_density != "comfortable" && f.default_density != "compact" {
        return Err(validation("defaultDensity must be comfortable or compact"));
    }
    Ok(PanelBrandingFields {
        company_name: check_plain(&f.company_name, 80, "companyName")?,
        product_name: check_plain(&f.product_name, 40, "productName")?,
        footer_text: check_plain(&f.footer_text, 200, "footerText")?,
        support_url,
        support_email,
        default_theme: f.default_theme.clone(),
        default_density: f.default_density.clone(),
    })
}

pub fn validate_panel_branding_record(r: &PanelBrandingRecord) -> Result<PanelBrandingRecord> {
    if r.version != 1 {
        return Err(validation("branding record version must be 1"));
    }
    let fields = validate_panel_branding_fields(&PanelBrandingFields {
        company_name: r.company_name.clone(),
        product_name: r.product_name.clone(),
        footer_text: r.footer_text.clone(),
        support_url: r.support_url.clone(),
        support_email: r.support_email.clone(),
        default_theme: r.default_theme.clone(),
        default_density: r.default_density.clone(),
    })?;
    Ok(PanelBrandingRecord {
        version: 1,
        company_name: fields.company_name,
        product_name: fields.product_name,
        footer_text: fields.footer_text,
        support_url: fields.support_url,
        support_email: fields.support_email,
        default_theme: fields.default_theme,
        default_density: fields.default_density,
        logo: r.logo.clone(),
        favicon: r.favicon.clone(),
        updated_at: parse_iso_utc(&r.updated_at, "updatedAt")?,
    })
}

pub fn validate_panel_settings_fields(f: &PanelSettingsFields) -> Result<PanelSettingsFields> {
    if f.offline_message.chars().count() > 280
        || has_unsafe_text_chars(&f.offline_message)
        || f.offline_message.trim() != f.offline_message
    {
        return Err(validation(
            "offlineMessage must be plain text of at most 280 characters",
        ));
    }
    if f.reverse_proxy_allowed_hosts.len() > 32 {
        return Err(validation("at most 32 reverseProxyAllowedHosts"));
    }
    let mut hosts = Vec::with_capacity(f.reverse_proxy_allowed_hosts.len());
    let mut seen = BTreeSet::new();
    for raw in &f.reverse_proxy_allowed_hosts {
        if raw.len() > 253 {
            return Err(validation("reverseProxyAllowedHosts entry too long"));
        }
        let trimmed = raw
            .trim()
            .to_ascii_lowercase()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();
        let normalized = if trimmed.parse::<IpAddr>().is_ok() {
            trimmed
        } else {
            validate_domain_name(&trimmed)?
        };
        if !seen.insert(normalized.clone()) {
            return Err(validation("each allowed host is listed once"));
        }
        hosts.push(normalized);
    }
    Ok(PanelSettingsFields {
        offline_mode: f.offline_mode,
        offline_message: f.offline_message.clone(),
        developer_mode: f.developer_mode,
        reverse_proxy_allowed_hosts: hosts,
    })
}

pub fn validate_panel_settings_record(r: &PanelSettingsRecord) -> Result<PanelSettingsRecord> {
    if r.version != 1 {
        return Err(validation("panel settings record version must be 1"));
    }
    let fields = validate_panel_settings_fields(&PanelSettingsFields {
        offline_mode: r.offline_mode,
        offline_message: r.offline_message.clone(),
        developer_mode: r.developer_mode,
        reverse_proxy_allowed_hosts: r.reverse_proxy_allowed_hosts.clone(),
    })?;
    Ok(PanelSettingsRecord {
        version: 1,
        offline_mode: fields.offline_mode,
        offline_message: fields.offline_message,
        developer_mode: fields.developer_mode,
        reverse_proxy_allowed_hosts: fields.reverse_proxy_allowed_hosts,
        updated_at: parse_iso_utc(&r.updated_at, "updatedAt")?,
    })
}

pub fn validate_entrance_path(path: &str) -> Result<String> {
    if path.len() < 8 || path.len() > 64 {
        return Err(validation("entrance path must be 8..=64 characters"));
    }
    if !path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        || !path.bytes().any(|b| b.is_ascii_digit())
    {
        return Err(validation(
            "entrance path must contain only [A-Za-z0-9_-] and at least one digit",
        ));
    }
    Ok(path.to_owned())
}

fn canonical_listeners(list: &[EntryPoint], what: &str) -> Result<Vec<EntryPoint>> {
    if list.is_empty() {
        return Err(validation(format!(
            "{what} must name at least one entry point"
        )));
    }
    let mut out = Vec::new();
    for ep in [EntryPoint::Xpanel, EntryPoint::Xwhm, EntryPoint::Xmail] {
        if list.contains(&ep) {
            out.push(ep);
        }
    }
    Ok(out)
}

pub fn validate_panel_gate_policy(p: &PanelGatePolicy) -> Result<PanelGatePolicy> {
    let entrance = match &p.entrance {
        Some(ent) => Some(PanelGateEntrance {
            path: validate_entrance_path(&ent.path)?,
            listeners: canonical_listeners(&ent.listeners, "the entrance")?,
        }),
        None => None,
    };
    let url = match p.response.kind {
        UnauthResponseKind::Redirect => {
            let u = p
                .response
                .url
                .as_deref()
                .ok_or_else(|| validation("redirect response requires url"))?;
            if u.len() > 512
                || !u.starts_with("https://")
                || has_unsafe_text_chars(u)
                || u.contains('@')
            {
                return Err(validation("the redirect must be one exact https address"));
            }
            Some(u.to_owned())
        }
        _ => {
            if p.response.url.is_some() {
                return Err(validation("only a redirect takes an address"));
            }
            None
        }
    };
    let basic_auth = match &p.basic_auth {
        Some(ba) => {
            if ba.username.is_empty()
                || ba.username.len() > 64
                || !ba
                    .username
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            {
                return Err(validation("invalid basicAuth username"));
            }
            if !ba.password_hash.starts_with("$argon2id$") || ba.password_hash.len() < 26 {
                return Err(validation("basicAuth passwordHash must be argon2id"));
            }
            Some(PanelGateBasicAuth {
                username: ba.username.clone(),
                password_hash: ba.password_hash.clone(),
                listeners: canonical_listeners(&ba.listeners, "basic authentication")?,
            })
        }
        None => None,
    };
    if p.stopped
        .iter()
        .any(|ep| !matches!(ep, EntryPoint::Xpanel | EntryPoint::Xmail))
    {
        return Err(validation(
            "only xPanel and xMail can be stopped, never xWHM",
        ));
    }
    let stopped = [EntryPoint::Xpanel, EntryPoint::Xmail]
        .into_iter()
        .filter(|ep| p.stopped.contains(ep))
        .collect();
    Ok(PanelGatePolicy {
        entrance,
        response: PanelGateResponse {
            kind: p.response.kind,
            url,
        },
        basic_auth,
        stopped,
    })
}

pub fn validate_sec_panel_access_policy(p: &SecPanelAccessPolicy) -> Result<SecPanelAccessPolicy> {
    let check_list = |entries: &[SecAccessEntry], name: &str| -> Result<Vec<SecAccessEntry>> {
        if entries.len() > 256 {
            return Err(validation(format!(
                "{name} allowlist holds at most 256 entries"
            )));
        }
        let mut out = Vec::with_capacity(entries.len());
        let mut seen = BTreeSet::new();
        for e in entries {
            let cidr = parse_cidr_str(&e.cidr).ok_or_else(|| {
                validation(format!("{name} allowlist entry must be a canonical CIDR"))
            })?;
            let min_prefix = if cidr.version == 4 { 8 } else { 16 };
            if cidr.prefix < min_prefix {
                return Err(validation(
                    "allowlist networks must be at least /8 (IPv4) or /16 (IPv6)",
                ));
            }
            let canonical = format_cidr(cidr);
            if !seen.insert(canonical.clone()) {
                return Err(validation("allowlist networks must be distinct"));
            }
            if e.note.chars().count() > 64
                || has_unsafe_text_chars(&e.note)
                || e.note.trim() != e.note
            {
                return Err(validation("allowlist note must be <= 64 clean characters"));
            }
            out.push(SecAccessEntry {
                cidr: canonical,
                note: e.note.clone(),
            });
        }
        Ok(out)
    };
    Ok(SecPanelAccessPolicy {
        listeners: SecPanelAccessListeners {
            xpanel: check_list(&p.listeners.xpanel, "xpanel")?,
            xwhm: check_list(&p.listeners.xwhm, "xwhm")?,
            xmail: check_list(&p.listeners.xmail, "xmail")?,
        },
    })
}

pub fn validate_panel_temporary_logins(t: &PanelTemporaryLogins) -> Result<PanelTemporaryLogins> {
    if t.logins.len() > 64 {
        return Err(validation("at most 64 temporary sign-in links are allowed"));
    }
    let mut logins = Vec::with_capacity(t.logins.len());
    for item in &t.logins {
        if item.id.len() != 16
            || !item
                .id
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(validation("temporary login id must be 16 hex chars"));
        }
        assert_sha256_hex(&item.token_hash, "tokenHash")?;
        assert_line(&item.note, 128, "note", true)?;
        assert_line(&item.issuer, 254, "issuer", false)?;
        logins.push(PanelTemporaryLogin {
            id: item.id.clone(),
            token_hash: item.token_hash.clone(),
            note: item.note.clone(),
            issuer_id: item.issuer_id.clone(),
            issuer: item.issuer.clone(),
            created_at: parse_iso_utc(&item.created_at, "createdAt")?,
            expires_at: parse_iso_utc(&item.expires_at, "expiresAt")?,
            used_at: match &item.used_at {
                Some(ts) => Some(parse_iso_utc(ts, "usedAt")?),
                None => None,
            },
            revoked_at: match &item.revoked_at {
                Some(ts) => Some(parse_iso_utc(ts, "revokedAt")?),
                None => None,
            },
        });
    }
    Ok(PanelTemporaryLogins { logins })
}

pub fn validate_sign_in_policy(p: &SignInPolicy) -> Result<SignInPolicy> {
    let check_limit = |l: &crate::types::FailureLimit, field: &str| -> Result<()> {
        if !(1..=1000).contains(&l.attempts)
            || !(1..=1440).contains(&l.window_min)
            || !(1..=10_080).contains(&l.duration_min)
        {
            return Err(validation(format!("invalid {field} failure limit bounds")));
        }
        Ok(())
    };
    check_limit(&p.lockout.username, "lockout.username")?;
    check_limit(&p.lockout.ip, "lockout.ip")?;
    let check_cidrs = |list: &[String], field: &str| -> Result<Vec<String>> {
        if list.len() > 256 {
            return Err(validation(format!("{field} holds at most 256 entries")));
        }
        let mut out = Vec::with_capacity(list.len());
        let mut seen = BTreeSet::new();
        for item in list {
            let c = assert_cidr(item.trim(), field)?;
            if !seen.insert(c.clone()) {
                return Err(validation(format!("{field} lists each address once")));
            }
            out.push(c);
        }
        Ok(out)
    };
    let ip_allow = check_cidrs(&p.lockout.ip_allow, "lockout.ipAllow")?;
    let ip_deny = check_cidrs(&p.lockout.ip_deny, "lockout.ipDeny")?;
    if ip_deny.iter().any(|entry| ip_allow.contains(entry)) {
        return Err(validation("an address cannot be both allowed and denied"));
    }
    let round_strength = |v: u8, field: &str| -> Result<u8> {
        if v > 100 {
            return Err(validation(format!("{field} must be 0..=100")));
        }
        Ok(v.div_ceil(5) * 5)
    };
    if !(1..=30).contains(&p.session.idle_min) || !(1..=24).contains(&p.session.absolute_hours) {
        return Err(validation("session limits out of bounds"));
    }
    Ok(SignInPolicy {
        lockout: crate::types::SignInLockoutConfig {
            username: p.lockout.username.clone(),
            ip: p.lockout.ip.clone(),
            ip_allow,
            ip_deny,
        },
        password_strength: crate::types::PasswordStrengthPolicy {
            default: round_strength(p.password_strength.default, "passwordStrength.default")?,
            per_service: crate::types::PasswordStrengthPerService {
                panel: p
                    .password_strength
                    .per_service
                    .panel
                    .map(|v| round_strength(v, "passwordStrength.perService.panel"))
                    .transpose()?,
                ssh: p
                    .password_strength
                    .per_service
                    .ssh
                    .map(|v| round_strength(v, "passwordStrength.perService.ssh"))
                    .transpose()?,
                email: p
                    .password_strength
                    .per_service
                    .email
                    .map(|v| round_strength(v, "passwordStrength.perService.email"))
                    .transpose()?,
                ftp: p
                    .password_strength
                    .per_service
                    .ftp
                    .map(|v| round_strength(v, "passwordStrength.perService.ftp"))
                    .transpose()?,
                database: p
                    .password_strength
                    .per_service
                    .database
                    .map(|v| round_strength(v, "passwordStrength.perService.database"))
                    .transpose()?,
            },
        },
        session: p.session.clone(),
    })
}

pub fn validate_sec_waf_policy(p: &SecWafPolicy) -> Result<SecWafPolicy> {
    if p.denied_response != 403 && p.denied_response != 444 {
        return Err(validation("deniedResponse must be 403 or 444"));
    }
    if p.requests_per_second.is_none() && p.burst.is_some() {
        return Err(validation("burst requires a request limit"));
    }
    let mut deny_ips = Vec::with_capacity(p.deny_ips.len());
    for ip in &p.deny_ips {
        deny_ips.push(assert_cidr(ip, "denyIps")?);
    }
    Ok(SecWafPolicy {
        requests_per_second: p.requests_per_second,
        burst: p.burst,
        denied_response: p.denied_response,
        deny_ips,
        deny_paths: p.deny_paths.clone(),
        deny_user_agents: p.deny_user_agents.clone(),
        modsecurity: p.modsecurity,
    })
}

/// Keep inactive values readable for review and exact recovery. Validate all
/// controls on an operator proposal and anything the host can actually render.
pub fn validate_stored_flood_policy(p: &SecFloodPolicy) -> Result<SecFloodPolicy> {
    if p.network_reviewed {
        return validate_sec_flood_policy(p);
    }
    validate_sec_flood_policy(&p.effective())?;
    Ok(p.clone())
}

pub fn validate_sec_flood_policy(p: &SecFloodPolicy) -> Result<SecFloodPolicy> {
    if !p.adaptive && p.new_connections_per_second.is_none() && p.new_connections_burst.is_some() {
        return Err(validation("a burst requires a new-connection rate"));
    }
    if !p.adaptive && p.web_requests_per_second.is_none() && p.web_request_burst.is_some() {
        return Err(validation("an HTTP burst requires a request rate"));
    }
    let limits = [
        p.connections_per_address,
        p.new_connections_per_second,
        p.ping_per_second,
        p.udp_packets_per_second,
        p.web_connections_per_address,
        p.web_requests_per_second,
        p.network_connections_per_second,
        p.sign_in_per_minute,
    ];
    if p.quiet_seconds.is_some_and(|v| !(5..=3600).contains(&v)) {
        return Err(validation("an address is held back for 5 to 3600 seconds"));
    }
    if p.block_minutes.is_some_and(|v| v > 1440) {
        return Err(validation("an address is blocked for at most 1440 minutes"));
    }
    if limits
        .into_iter()
        .flatten()
        .any(|v| !(1..=100_000).contains(&v))
    {
        return Err(validation("traffic limits must be between 1 and 100000"));
    }
    if [p.new_connections_burst, p.web_request_burst]
        .into_iter()
        .flatten()
        .any(|v| v > 100_000)
    {
        return Err(validation("traffic bursts must be between 0 and 100000"));
    }
    if p.enabled && !p.adaptive && limits.iter().all(Option::is_none) {
        return Err(validation(
            "enable at least one traffic limit or adaptive protection",
        ));
    }
    Ok(p.clone())
}

pub fn validate_sec_waf_sites(s: &SecWafSites) -> Result<SecWafSites> {
    if s.sites.len() > 10_000 {
        return Err(validation("too many site WAF switches"));
    }
    let mut sites = BTreeMap::new();
    for (dom, entry) in &s.sites {
        let name = validate_domain_name(dom)?;
        let mut exceptions = entry.exceptions.clone();
        exceptions.sort();
        exceptions.dedup();
        if exceptions.len() > WAF_EXCEPTIONS_MAX {
            return Err(validation(format!(
                "a site does without at most {WAF_EXCEPTIONS_MAX} rules"
            )));
        }
        for e in &exceptions {
            validate_waf_exception(e)?;
        }
        sites.insert(
            name,
            crate::types::SecWafSiteEntry {
                account_id: assert_id(&entry.account_id, "accountId")?,
                modsecurity: entry
                    .level
                    .map_or(entry.modsecurity, |level| level != WafLevel::Off),
                level: entry.level,
                exceptions,
                cookies: entry.cookies,
                block_ai_crawlers: entry.block_ai_crawlers,
            },
        );
    }
    Ok(SecWafSites {
        sites,
        adaptive: s.adaptive,
        cookies: s.cookies,
        block_ai_crawlers: s.block_ai_crawlers,
    })
}

pub const WAF_EXCEPTIONS_MAX: usize = 200;

/// The parts of a request an exception names.
pub const WAF_FIELD_PARTS: [&str; 5] = [
    "ARGS",
    "ARGS_NAMES",
    "FILES",
    "REQUEST_COOKIES",
    "REQUEST_HEADERS",
];

/// Whether a rule can leave `field` out: a part of the request and a plain name in it.
pub fn is_waf_field(field: &str) -> bool {
    field.split_once(':').is_some_and(|(part, name)| {
        WAF_FIELD_PARTS.contains(&part)
            && (1..=80).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-[]$".contains(&b))
    })
}

/// The path and the field go into a rule as they are written, so they hold only what plain ones do.
pub fn validate_waf_exception(e: &WafException) -> Result<()> {
    if !(1..=99_999_999).contains(&e.rule) {
        return Err(validation("a rule is a number from 1 to 99999999"));
    }
    if e.path.as_deref().is_some_and(|path| {
        path.len() > 512
            || !path.starts_with('/')
            || !path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/._~-+@:%".contains(&b))
    }) {
        return Err(validation(
            "a path begins with / and holds letters, digits and / . _ ~ - + @ : %",
        ));
    }
    if e.field.as_deref().is_some_and(|field| !is_waf_field(field)) {
        return Err(validation(
            "a field is ARGS, ARGS_NAMES, FILES, REQUEST_COOKIES or REQUEST_HEADERS with a name, as in ARGS:text",
        ));
    }
    Ok(())
}

/// The longest time the server stays under attack without being asked again.
pub const ATTACK_MAX_MINUTES: i64 = 24 * 60;

pub fn validate_attack_mode(mode: &AttackMode) -> Result<AttackMode> {
    let minutes = (mode.until_ms - mode.started_ms) / 60_000;
    if mode.started_ms <= 0 || !(5..=ATTACK_MAX_MINUTES).contains(&minutes) {
        return Err(validation("attack mode lasts from 5 minutes to 24 hours"));
    }
    assert_sha256_hex(&mode.secret, "secret")?;
    let mut open_sites = Vec::new();
    for site in &mode.open_sites {
        let name = validate_domain_name(site)?;
        if !open_sites.contains(&name) {
            open_sites.push(name);
        }
    }
    if open_sites.len() > 500 {
        return Err(validation("at most 500 sites stay open to every visitor"));
    }
    Ok(AttackMode {
        open_sites,
        ..mode.clone()
    })
}

pub fn validate_sec_compiler_access_policy(
    p: &SecCompilerAccessPolicy,
) -> Result<SecCompilerAccessPolicy> {
    if p.account_ids.len() > 5000 {
        return Err(validation("too many granted accounts"));
    }
    let mut ids = BTreeSet::new();
    for id in &p.account_ids {
        ids.insert(assert_id(id, "accountId")?);
    }
    Ok(SecCompilerAccessPolicy {
        restricted: p.restricted,
        account_ids: ids.into_iter().collect(),
    })
}

pub fn validate_sec_record<T>(
    rec: &SecRecord<T>,
    validate_policy: fn(&T) -> Result<T>,
) -> Result<SecRecord<T>> {
    if rec.version != 1 {
        return Err(validation("sec record version must be 1"));
    }
    Ok(SecRecord {
        version: 1,
        policy: validate_policy(&rec.policy)?,
        updated_at: parse_iso_utc(&rec.updated_at, "updatedAt")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use xpanel_core::ShellAccess;

    #[test]
    fn a_punycode_label_may_hold_a_hyphen() {
        for name in [
            "xn----1mc0a4ab5cuyy.test",
            "xn-----dtdec5ccg8d1drl8bzb.test",
            "xn--bcher-laden-thb.test",
            "xn--bcher-kva.test",
        ] {
            assert_eq!(validate_domain_name(name).unwrap(), name);
        }
        for bad in ["xn--shop-", "xn--99999", "-shop", "shop-"] {
            let refused = validate_domain_name(&format!("{bad}.test"));
            assert!(refused.is_err(), "{bad}");
        }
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
            assert!(assert_mariadb_name(bad).is_err(), "{bad:?}");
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
            assert!(assert_mariadb_name(held).is_ok(), "{held}");
            assert!(assert_mariadb_user_name(held).is_ok(), "{held}");
        }
        assert!(assert_mariadb_name(&format!("a_{}", "b".repeat(61))).is_ok());
        assert!(assert_mariadb_name(&format!("a_{}", "b".repeat(62))).is_err());
        assert!(assert_mariadb_user_name(&"a".repeat(32)).is_ok());
        assert!(assert_mariadb_user_name("shopdata@example.com").is_ok());
        for bad in [
            "root",
            "Mysql",
            "PUBLIC",
            "debian-sys-maint",
            "mariadb.sys",
            "mysql.session",
            "xpsso-1-ab",
            "my-shop.definer",
            "root@example.com",
            "shop@",
            "@example.com",
            "a@b@c",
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
        assert!(assert_mariadb_user_name("xpsso-1-ab").is_err());
        // A PostgreSQL role is the account's prefixed name and nothing of MariaDB's.
        assert_eq!(
            assert_postgresql_role_name("event", "event_scheduler").unwrap(),
            "event_scheduler"
        );
    }

    #[test]
    fn database_names_keep_capitals_except_in_postgresql() {
        assert_eq!(
            assert_db_name_owned("alice", "alice_ShopDB").unwrap(),
            "alice_ShopDB"
        );
        assert!(assert_db_name_owned("alice", "alice__x").is_err());
        assert!(assert_db_name_owned("alice", "alice_-x").is_err());
        assert!(assert_db_name_owned("alice", "wordpress").is_err());
        assert!(assert_postgresql_name("alice", "alice_ShopDB").is_err());
        assert_eq!(
            assert_postgresql_role_name("alice", "alice_shop").unwrap(),
            "alice_shop"
        );
    }

    #[test]
    fn a_nat_public_address_is_another_public_address_of_the_same_version() {
        let entry = |address: &str, public: &str| -> ServerIpEntry {
            serde_json::from_value(serde_json::json!({
                "id": "11111111-1111-4111-8111-111111111111", "address": address,
                "version": if address.contains(':') { 6 } else { 4 }, "prefixLength": 24,
                "interfaceName": "eth0", "role": "shared", "ownerKind": "root", "ownerId": null,
                "ptrHostname": null, "isPrimary": false, "notes": "", "publicAddress": public
            }))
            .unwrap()
        };
        let saved = validate_server_ip_entry(&entry("10.0.0.5", "203.0.113.5")).unwrap();
        assert_eq!(saved.public_address.as_deref(), Some("203.0.113.5"));
        for (address, public) in [
            ("10.0.0.5", "10.0.0.6"),
            ("10.0.0.5", "172.16.0.1"),
            ("10.0.0.5", "127.0.0.1"),
            ("10.0.0.5", "169.254.1.1"),
            ("10.0.0.5", "0.0.0.0"),
            ("10.0.0.5", "2001:db8::5"),
            ("203.0.113.5", "203.0.113.5"),
            ("fd00::5", "fe80::1"),
        ] {
            assert!(
                validate_server_ip_entry(&entry(address, public)).is_err(),
                "{address} -> {public}"
            );
        }
    }

    fn sample_account(
        remote_access: Option<Vec<DatabaseRemoteAccessEntry>>,
        limits: Option<AccountLimits>,
    ) -> StoredAccount {
        StoredAccount {
            id: "11111111-1111-4111-8111-111111111111".to_owned(),
            username: "alice".to_owned(),
            uid: 20_000,
            gid: 20_000,
            home: "/home/alice".to_owned(),
            primary_domain: "example.com".to_owned(),
            plan_id: "22222222-2222-4222-8222-222222222222".to_owned(),
            owner_id: None,
            status: AccountStatus::Active,
            suspend_reason: None,
            suspended_at: None,
            contact_email: "alice@example.com".to_owned(),
            ipv4: "192.0.2.10".to_owned(),
            ipv6: None,
            extra_ips: None,
            shell: ShellAccess::None,
            database_remote_access: remote_access,
            created_at: "2026-01-01T00:00:00.000Z".to_owned(),
            bandwidth_limited_month: None,
            limits,
            bandwidth_relief_date: None,
            logs: None,
            trash: None,
            suspend_locked: None,
            home_move: None,
            held_username: None,
        }
    }

    #[test]
    fn stored_account_serializes_shell_before_database_remote_access_and_created_at() {
        let acct = validate_account_file(&sample_account(
            Some(vec![DatabaseRemoteAccessEntry {
                host: "198.51.100.0/24".to_owned(),
                comment: "office".to_owned(),
                created_at: "2026-01-02T00:00:00.000Z".to_owned(),
            }]),
            None,
        ))
        .unwrap();

        let serialized = serde_json::to_string(&acct).unwrap();
        let shell_pos = serialized.find("\"shell\":").unwrap();
        let remote_pos = serialized.find("\"databaseRemoteAccess\":").unwrap();
        let created_pos = serialized.find("\"createdAt\":").unwrap();
        assert!(shell_pos < remote_pos);
        assert!(remote_pos < created_pos);

        let snapshot = StateSnapshot {
            checksum: String::new(),
            revision: None,
            server: None,
            firewall: StoredFirewallState::default(),
            uid_allocator: UidAllocatorState::default(),
            feature_lists: Vec::new(),
            plans: Vec::new(),
            resellers: Vec::new(),
            accounts: vec![acct.clone()],
            domains: Vec::new(),
            service_users: Vec::new(),
            databases: Vec::new(),
            database_users: Vec::new(),
            certificates: Vec::new(),
            zones: Vec::new(),
            cron_jobs: Vec::new(),
            domain_custom_configs: None,
            ip_pool: None,
            ipv6_ranges: None,
            acl_lists: None,
            mail_ip_config: None,
            mail_routing: None,
            postgresql_databases: None,
            postgresql_users: None,
        };
        let expected_json = concat!(
            r#"{"server":null,"firewall":{"rules":[],"prefixLists":[]},"#,
            r#""featureLists":[],"plans":[],"resellers":[],"#,
            r#""accounts":[{"id":"11111111-1111-4111-8111-111111111111","username":"alice","#,
            r#""uid":20000,"gid":20000,"home":"/home/alice","primaryDomain":"example.com","#,
            r#""planId":"22222222-2222-4222-8222-222222222222","ownerId":null,"status":"active","#,
            r#""suspendReason":null,"suspendedAt":null,"contactEmail":"alice@example.com","#,
            r#""ipv4":"192.0.2.10","shell":"none","#,
            r#""databaseRemoteAccess":[{"host":"198.51.100.0/24","comment":"office","#,
            r#""createdAt":"2026-01-02T00:00:00.000Z"}],"createdAt":"2026-01-01T00:00:00.000Z"}],"#,
            r#""domains":[],"serviceUsers":[],"databases":[],"databaseUsers":[],"certificates":[],"#,
            r#""zones":[],"cronJobs":[]}"#
        );
        assert_eq!(
            checksum_state_tree(&snapshot),
            sha256_hex(expected_json.as_bytes())
        );
    }

    #[test]
    fn validate_account_file_validates_and_normalizes_remote_access_and_limits() {
        let mut res_overrides = BTreeMap::new();
        res_overrides.insert("diskMb".to_owned(), None);
        res_overrides.insert("memoryMb".to_owned(), Some(Limit::Bounded(512)));
        let mut cap_overrides = BTreeMap::new();
        cap_overrides.insert("mailboxes".to_owned(), None);

        let normalized = validate_account_file(&sample_account(
            None,
            Some(AccountLimits {
                resources: Some(res_overrides),
                caps: Some(cap_overrides),
            }),
        ))
        .unwrap();
        let lim = normalized.limits.unwrap();
        assert!(lim.caps.is_none());
        assert_eq!(lim.resources.unwrap().len(), 1);

        let mut only_null_res = BTreeMap::new();
        only_null_res.insert("diskMb".to_owned(), None);
        let dropped = validate_account_file(&sample_account(
            None,
            Some(AccountLimits {
                resources: Some(only_null_res),
                caps: None,
            }),
        ))
        .unwrap();
        assert!(dropped.limits.is_none());

        let mut bad_key = BTreeMap::new();
        bad_key.insert("unknownMetric".to_owned(), Some(Limit::Bounded(10)));
        assert!(
            validate_account_file(&sample_account(
                None,
                Some(AccountLimits {
                    resources: Some(bad_key),
                    caps: None,
                }),
            ))
            .is_err()
        );

        let mut bad_bound = BTreeMap::new();
        bad_bound.insert("memoryMb".to_owned(), Some(Limit::Bounded(16)));
        assert!(
            validate_account_file(&sample_account(
                None,
                Some(AccountLimits {
                    resources: Some(bad_bound),
                    caps: None,
                }),
            ))
            .is_err()
        );

        // Uncanonical remote host (host bits or /32 or duplicate) must fail
        assert!(
            validate_account_file(&sample_account(
                Some(vec![DatabaseRemoteAccessEntry {
                    host: "198.51.100.1/32".to_owned(),
                    comment: "non-canonical".to_owned(),
                    created_at: "2026-01-02T00:00:00.000Z".to_owned(),
                }]),
                None,
            ))
            .is_err()
        );
        assert!(
            validate_account_file(&sample_account(
                Some(vec![DatabaseRemoteAccessEntry {
                    host: "198.51.100.1".to_owned(),
                    comment: "<bad>".to_owned(),
                    created_at: "2026-01-02T00:00:00.000Z".to_owned(),
                }]),
                None,
            ))
            .is_err()
        );
    }
}
