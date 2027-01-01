//! Strict validators, IP/CIDR parsers, PHP/worker/domain rules, and config quoting.

use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;
use xpanel_core::rules::{
    DB_NAME_MAX, DB_USER_MAX, DOMAIN_LABEL_MAX, DOMAIN_MAX, EMAIL_LOCAL_MAX, EMAIL_MAX,
    USERNAME_MAX,
};
use xpanel_core::telemetry::BYTES_PER_MB;
use xpanel_core::validation::{MAX_UPLOAD_MB, UPLOAD_SIZE_DIRECTIVES};
use xpanel_core::{
    ApacheMpm, Engine, ErrorCode, FpmMode, Limit, PhpHandler, Result, SiteType, XpanelError,
};

use crate::types::{
    ApacheWorkers, Domain, DomainRedirect, FpmSettings, HostHeaderMode, NginxWorkers, ProxyOptions,
    ServerSettings, ServerWebSettings, SiteOptions, SiteResponses, SiteTraffic, TlsProtocol,
    WorkerProcesses,
};

pub const MIN_ACCOUNT_UID: u32 = 1000;
pub const MAX_ACCOUNT_UID: u32 = 60_000;
pub const MANAGEMENT_PUBLIC_PORTS: &[u16] = &[2083, 2087, 2096];
pub const MANAGEMENT_BACKEND_PORTS: &[u16] = &[12083, 12087, 12096];
pub const DAV_PUBLIC_PORTS: &[u16] = &[2078, 2080];
/// Loopback ports of the services xPanel runs on a server.
pub const LOCAL_SERVICE_PORTS: &[u16] = &[3306, 5432, 6379, 11211, 8081, 4190, 7080, 8088];
pub const XPANEL_FPM_SOCKET_DIR: &str = "/run/xpanel-fpm";
/// Every PHP version a site can run on, oldest first: the one a server builds itself, then those
/// a package source the product uses builds for some system. What one system can install is
/// `XpanelOsProfile::installable_php_versions`.
pub const SUPPORTED_PHP_VERSIONS: &[&str] = &[
    "5.4", "5.6", "7.0", "7.1", "7.2", "7.3", "7.4", "8.0", "8.1", "8.2", "8.3", "8.4", "8.5",
    "8.6",
];
/// The version no package source carries: a server that needs it builds it from the pinned
/// sources of the release (`scripts/php-source`).
pub const PHP_FROM_SOURCE: &str = "5.4";
/// The package version that `scripts/php-source/build.sh` gives its build.
pub const PHP_FROM_SOURCE_BUILD: &str = "5.4.45-1";
/// The versions the panel runs its own PHP tools on (phpMyAdmin, phpPgAdmin): the range their
/// packaged releases support, whatever else the host has for sites.
pub const PANEL_TOOL_PHP_VERSIONS: &[&str] = &["7.4", "8.0", "8.1", "8.2", "8.3", "8.4"];
/// The versions OpenLiteSpeed's own PHP is offered for.
pub const LSPHP_VERSIONS: &[&str] = &["7.4", "8.0", "8.1", "8.2", "8.3", "8.4"];
/// Upstream support of each version: the last day of active support and of security fixes
/// (php.net, Supported Versions).
const PHP_SUPPORT_ENDS: &[(&str, &str, &str)] = &[
    ("5.4", "2014-09-14", "2015-09-03"),
    ("5.6", "2017-01-19", "2018-12-31"),
    ("7.0", "2018-01-04", "2019-01-10"),
    ("7.1", "2018-12-01", "2019-12-01"),
    ("7.2", "2019-11-30", "2020-11-30"),
    ("7.3", "2020-12-06", "2021-12-06"),
    ("7.4", "2021-11-28", "2022-11-28"),
    ("8.0", "2022-11-26", "2023-11-26"),
    ("8.1", "2023-11-25", "2025-12-31"),
    ("8.2", "2024-12-31", "2026-12-31"),
    ("8.3", "2025-12-31", "2027-12-31"),
    ("8.4", "2026-12-31", "2028-12-31"),
    ("8.5", "2027-12-31", "2029-12-31"),
    ("8.6", "2028-12-31", "2030-12-31"),
];
pub const APACHE_SERVER_LIMIT_MAX: u32 = 20_000;
pub const NOFILE_MAX: u32 = 1_048_576;
pub const NGINX_WORKER_PROCESSES_MAX: u32 = 1024;
pub const FPM_MAX_CHILDREN: u32 = 1024;
pub const MAX_INI_ENTRIES: usize = 64;
pub const DEFAULT_INDEX_FILES: &[&str] = &["index.php", "index.html", "index.htm"];
pub const SITE_DENY_RULES_MAX: usize = 20;
pub const SITE_STOPPED_MESSAGE_MAX: usize = 1000;
/// nginx reads one configuration value of at most 4096 bytes; the page around the message
/// takes the rest.
const SITE_STOPPED_TEXT_MAX_BYTES: usize = 3000;

pub const DANGEROUS_FUNCTIONS: &[&str] = &[
    "exec",
    "passthru",
    "shell_exec",
    "system",
    "proc_open",
    "popen",
    "proc_close",
    "proc_get_status",
    "proc_nice",
    "proc_terminate",
    "pcntl_exec",
    "pcntl_fork",
    "pcntl_rfork",
    "pcntl_forkx",
    "pcntl_unshare",
    "pcntl_signal",
    "pcntl_alarm",
    "pcntl_waitpid",
    "pcntl_wait",
    "pcntl_setpriority",
    "posix_kill",
    "posix_mkfifo",
    "posix_setpgid",
    "posix_setsid",
    "posix_setuid",
    "posix_setgid",
    "posix_seteuid",
    "posix_setegid",
    "putenv",
    "dl",
    "imap_open",
    "expect_popen",
    "link",
    "symlink",
    "openlog",
    "syslog",
    "apache_setenv",
];

/// The functions of [`DANGEROUS_FUNCTIONS`] an administrator may free, for the server or an account.
pub const PHP_EXCEPTION_FUNCTIONS: &[&str] = &[
    "exec",
    "shell_exec",
    "system",
    "passthru",
    "proc_open",
    "popen",
    "putenv",
    "symlink",
    "link",
];

/// The function whose switch frees `name`: itself, or `proc_open` for those that watch, end and
/// close the process it started, which a library that starts one calls too. `None`: nothing does.
pub fn php_function_switch(name: &str) -> Option<&'static str> {
    let switch = match name {
        "proc_close" | "proc_get_status" | "proc_nice" | "proc_terminate" => "proc_open",
        own => own,
    };
    PHP_EXCEPTION_FUNCTIONS
        .iter()
        .copied()
        .find(|f| *f == switch)
}

pub const FORBIDDEN_PHP_DIRECTIVES: &[&str] = &[
    "disable_functions",
    "disable_classes",
    "open_basedir",
    "allow_url_include",
    "auto_prepend_file",
    "auto_append_file",
    "include_path",
    "extension",
    "zend_extension",
    "extension_dir",
    "enable_dl",
    "sendmail_path",
    "sendmail_from",
    "mail.log",
    "mail.add_x_header",
    "error_log",
    "session.save_path",
    "session.save_handler",
    "upload_tmp_dir",
    "sys_temp_dir",
    "user_ini.filename",
    "user_ini.cache_ttl",
    "doc_root",
    "user_dir",
    "expose_php",
    "opcache.restrict_api",
    "opcache.file_cache",
];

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

pub fn validation_err(message: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

pub fn validation_with(
    message: impl Into<String>,
    pairs: Vec<(&str, serde_json::Value)>,
) -> XpanelError {
    let mut detail = BTreeMap::new();
    for (k, v) in pairs {
        detail.insert(k.to_string(), v);
    }
    XpanelError::with_detail(ErrorCode::Validation, message, detail)
}

pub fn invalid(what: &str, value: &str, why: &str) -> XpanelError {
    let shown: String = value.chars().take(256).collect();
    validation_with(
        format!("invalid {what}: {why}"),
        vec![
            ("what", serde_json::Value::String(what.to_string())),
            ("value", serde_json::Value::String(shown)),
        ],
    )
}

/// A refusal from the configuration of one site, with the site it is about.
pub fn of_site(name: &str, e: XpanelError) -> XpanelError {
    let message = format!("the site {name}: {}", e.message);
    XpanelError { message, ..e }
}

pub fn preview_str(s: &str) -> String {
    s.chars().take(64).collect()
}

pub fn has_control(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c, '\u{0000}'..='\u{001f}' | '\u{007f}'..='\u{009f}'))
}

pub fn has_ascii_control(s: &str) -> bool {
    s.bytes().any(|b| b < 0x20 || b == 0x7f)
}

pub fn assert_str_max<'a>(what: &str, v: &'a str, max: usize) -> Result<&'a str> {
    if v.chars().count() > max {
        return Err(invalid(what, v, &format!("longer than {max} characters")));
    }
    Ok(v)
}

pub fn assert_line<'a>(what: &str, v: &'a str, max: usize) -> Result<&'a str> {
    assert_str_max(what, v, max)?;
    if has_ascii_control(v) {
        return Err(invalid(what, v, "contains control characters or newlines"));
    }
    Ok(v)
}

pub fn assert_no_control<'a>(what: &str, v: &'a str, max_len: usize) -> Result<&'a str> {
    if v.len() > max_len || has_ascii_control(v) {
        return Err(validation_err(format!(
            "{what} must be a string of at most {max_len} chars without control characters"
        )));
    }
    Ok(v)
}

// ---- OS / argv / package validators -------------------------------------------------------------

pub fn is_safe_arg(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 1024
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@+=:./_-".contains(&b))
}

pub fn assert_absolute_path(v: &str) -> Result<&str> {
    if v.len() > 4096 || !v.starts_with('/') {
        return Err(validation_with(
            "expected an absolute path",
            vec![("path", serde_json::Value::String(preview_str(v)))],
        ));
    }
    let segments: Vec<&str> = v[1..].split('/').collect();
    let ok = segments.iter().enumerate().all(|(i, s)| {
        if s.is_empty() {
            i == segments.len() - 1 && v != "/"
        } else {
            *s != "."
                && *s != ".."
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._@+-".contains(&b))
        }
    });
    if ok {
        Ok(v)
    } else {
        Err(validation_with(
            "unsafe absolute path",
            vec![("path", serde_json::Value::String(preview_str(v)))],
        ))
    }
}

pub fn assert_safe_argv(argv: &[String]) -> Result<Vec<String>> {
    if argv.is_empty() {
        return Err(validation_err("argv must be a non-empty array"));
    }
    for (i, a) in argv.iter().enumerate() {
        if !is_safe_arg(a) {
            return Err(validation_with(
                "unsafe argv element",
                vec![
                    ("index", serde_json::Value::Number(i.into())),
                    ("value", serde_json::Value::String(preview_str(a))),
                ],
            ));
        }
    }
    assert_absolute_path(&argv[0])?;
    Ok(argv.to_vec())
}

pub fn assert_unit_name(name: &str) -> Result<&str> {
    let b = name.as_bytes();
    let ok = !b.is_empty()
        && b.len() <= 255
        && b[0].is_ascii_alphanumeric()
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || b":_.@-".contains(c))
        && !name.contains("..");
    if ok {
        Ok(name)
    } else {
        Err(validation_with(
            "invalid systemd unit name",
            vec![("unit", serde_json::Value::String(preview_str(name)))],
        ))
    }
}

pub fn assert_system_user<'a>(v: &'a str, what: &str) -> Result<&'a str> {
    let b = v.as_bytes();
    let ok = !b.is_empty()
        && b.len() <= 32
        && (b[0].is_ascii_lowercase() || b[0] == b'_')
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'-');
    if ok {
        Ok(v)
    } else {
        Err(invalid(what, v, "is not a unix user name"))
    }
}

pub fn is_safe_abs_path(v: &str) -> bool {
    if v.len() < 2 || v.len() > 1024 || !v.starts_with('/') || v.ends_with('/') {
        return false;
    }
    if v.contains("//") {
        return false;
    }
    v[1..].split('/').all(|s| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    })
}

pub fn assert_safe_abs_path<'a>(v: &'a str, what: &str) -> Result<&'a str> {
    if is_safe_abs_path(v) {
        Ok(v)
    } else {
        Err(invalid(
            what,
            v,
            "must be an absolute normalized path of [A-Za-z0-9._-] segments",
        ))
    }
}

pub fn assert_abs_path<'a>(what: &str, p: &'a str) -> Result<&'a str> {
    if p.len() < 2 || p.len() > 1024 || !p.starts_with('/') || p.ends_with('/') {
        return Err(validation_err(format!("{what} must be an absolute path")));
    }
    for seg in p[1..].split('/') {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || !seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
        {
            return Err(validation_err(format!("{what} has an unsafe path segment")));
        }
    }
    Ok(p)
}

pub fn assert_include_glob<'a>(v: &'a str, what: &str) -> Result<&'a str> {
    assert_str_max(what, v, 1024)?;
    let Some(i) = v.rfind('/') else {
        return Err(invalid(
            what,
            v,
            "must be an absolute path whose last segment is a file name or *.ext glob",
        ));
    };
    let dir = &v[..i];
    let base = &v[i + 1..];
    static BASE_RE: OnceLock<Regex> = OnceLock::new();
    let re = BASE_RE.get_or_init(|| {
        Regex::new(r"^(?:\*|[A-Za-z0-9_-]+)?(?:\.[A-Za-z0-9_-]+)*\.?[A-Za-z0-9_*-]*$").unwrap()
    });
    if i == 0 || !is_safe_abs_path(dir) || base.is_empty() || !re.is_match(base) {
        return Err(invalid(
            what,
            v,
            "must be an absolute path whose last segment is a file name or *.ext glob",
        ));
    }
    Ok(v)
}

// ---- Core naming rules --------------------------------------------------------------------------

pub fn validate_username(name: &str) -> Result<String> {
    if name.is_empty() {
        return Err(validation_err("username is required"));
    }
    if name.len() > USERNAME_MAX {
        return Err(validation_err(format!(
            "username must be at most {USERNAME_MAX} characters"
        )));
    }
    let b = name.as_bytes();
    if !b[0].is_ascii_lowercase()
        || !b
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    {
        return Err(validation_err(
            "username must be lowercase letters and digits and start with a letter",
        ));
    }
    if RESERVED_USERNAMES.contains(&name) {
        return Err(validation_err(format!("username \"{name}\" is reserved")));
    }
    if let Some(prefix) = RESERVED_USERNAME_PREFIXES
        .iter()
        .find(|p| name.starts_with(**p))
    {
        return Err(validation_err(format!(
            "usernames may not start with \"{prefix}\""
        )));
    }
    Ok(name.to_string())
}

fn validate_domain_labels(labels: &[&str]) -> Result<()> {
    for &label in labels {
        if label.is_empty() {
            return Err(validation_err("domain contains an empty label"));
        }
        if label.len() > DOMAIN_LABEL_MAX {
            return Err(validation_err(format!(
                "domain label exceeds {DOMAIN_LABEL_MAX} characters"
            )));
        }
        let lb = label.as_bytes();
        let valid_chars = lb
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-');
        if !valid_chars || lb[0] == b'-' || lb[lb.len() - 1] == b'-' {
            return Err(validation_err(
                "domain labels may contain only a-z, 0-9 and inner hyphens",
            ));
        }
        if label.len() >= 4 && &label[2..4] == "--" && !label.starts_with("xn--") {
            return Err(validation_err(
                "labels with \"--\" in positions 3-4 are reserved for IDNA",
            ));
        }
        if let Some(rest) = label.strip_prefix("xn--")
            && xpanel_core::validation::decode_punycode(rest).is_none()
        {
            return Err(validation_err("domain contains an invalid punycode label"));
        }
    }
    let tld = labels[labels.len() - 1];
    if tld.bytes().all(|b| b.is_ascii_digit()) {
        return Err(validation_err(
            "IP addresses and numeric top-level labels are not domain names",
        ));
    }
    let tld_ok = (tld.len() >= 2 && tld.len() <= 63 && tld.bytes().all(|b| b.is_ascii_lowercase()))
        || (tld.starts_with("xn--")
            && tld.len() >= 5
            && tld.len() <= 63
            && tld[4..]
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'));
    if !tld_ok {
        return Err(validation_err(
            "the top-level label must be letters or an xn-- IDN label",
        ));
    }
    if RESERVED_TLDS.contains(&tld) {
        return Err(validation_err(format!(
            "\".{tld}\" is a special-use name and cannot be hosted"
        )));
    }
    Ok(())
}

pub fn validate_domain_name(input: &str) -> Result<String> {
    if input.is_empty() {
        return Err(validation_err("domain name is required"));
    }
    if input.chars().count() > 1024 {
        return Err(validation_err("domain name is too long"));
    }
    if input.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(validation_err(
            "domain name contains whitespace or control characters",
        ));
    }
    if input.contains('*') {
        return Err(validation_err(
            "wildcards are not allowed here; use a wildcard name",
        ));
    }
    if !input.is_ascii() {
        return Err(validation_err(
            "domain name must be canonical ASCII/punycode in Rust renderer",
        ));
    }
    for b in input.bytes() {
        if !(b.is_ascii_alphanumeric() || b == b'.' || b == b'-') {
            return Err(validation_err("domain name contains invalid characters"));
        }
    }
    let mut name = input.to_ascii_lowercase();
    if name.ends_with('.') {
        name.pop();
    }
    if name.is_empty() || name.len() > DOMAIN_MAX {
        return Err(validation_err(format!(
            "domain name must be 1..{DOMAIN_MAX} characters"
        )));
    }
    let labels: Vec<&str> = name.split('.').collect();
    if labels.len() < 2 {
        return Err(validation_err(
            "domain name must be fully qualified (at least two labels)",
        ));
    }
    validate_domain_labels(&labels)?;
    Ok(name)
}

/// `/` or a lowercase path of one to four segments without a trailing slash: the paths an app
/// route or a reverse proxy rule may take.
pub fn is_proxy_rule_path(v: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^/(?:[a-z0-9][a-z0-9._-]{0,62}(?:/[a-z0-9][a-z0-9._-]{0,62}){0,3})?$").unwrap()
    })
    .is_match(v)
}

pub fn is_domain_name(v: &str) -> bool {
    validate_domain_name(v).map(|c| c == v).unwrap_or(false)
}

pub fn assert_domain_name(v: &str, what: &str) -> Result<String> {
    if is_domain_name(v) {
        Ok(v.to_string())
    } else {
        Err(invalid(
            what,
            v,
            "must be a canonical (lowercase, punycode) fully qualified name",
        ))
    }
}

pub fn validate_wildcard_name(input: &str) -> Result<String> {
    let Some(rest) = input.strip_prefix("*.") else {
        return Err(validation_err("wildcard name must look like *.example.com"));
    };
    let base = validate_domain_name(rest)?;
    let name = format!("*.{base}");
    if name.len() > DOMAIN_MAX {
        return Err(validation_err(format!(
            "wildcard name exceeds {DOMAIN_MAX} characters"
        )));
    }
    Ok(name)
}

pub fn assert_wildcard_name(v: &str, what: &str) -> Result<String> {
    match validate_wildcard_name(v) {
        Ok(c) if c == v => Ok(c),
        _ => Err(invalid(
            what,
            v,
            "must look like *.example.com in canonical form",
        )),
    }
}

pub fn assert_served_name(v: &str, what: &str) -> Result<String> {
    if v.starts_with("*.") {
        assert_wildcard_name(v, what)
    } else {
        assert_domain_name(v, what)
    }
}

pub fn normalize_hostname(v: &str, what: &str) -> Result<String> {
    validate_domain_name(v).map_err(|e| invalid(what, v, &e.message))
}

pub fn is_dns_label(label: &str) -> bool {
    let b = label.as_bytes();
    if b.is_empty() || b.len() > 63 {
        return false;
    }
    let edge = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_';
    edge(b[0])
        && edge(b[b.len() - 1])
        && b.iter()
            .all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-')
}

pub fn normalize_dns_name(v: &str, what: &str) -> Result<String> {
    assert_str_max(what, v, 254)?;
    if !v.contains('_') {
        return normalize_hostname(v, what);
    }
    if !v.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(invalid(what, v, "must be ASCII without spaces"));
    }
    let s = v.strip_suffix('.').unwrap_or(v).to_ascii_lowercase();
    if s.len() > 253 {
        return Err(invalid(what, v, "longer than 253 characters"));
    }
    let labels: Vec<&str> = s.split('.').collect();
    let last = labels
        .iter()
        .rposition(|l| l.contains('_'))
        .map(|i| i as isize)
        .unwrap_or(-1);
    let prefix_end = (last + 1) as usize;
    for &l in &labels[..prefix_end] {
        if !is_dns_label(l) {
            return Err(invalid(
                what,
                v,
                &format!("bad label \"{}\"", preview_str(l)),
            ));
        }
    }
    let host = normalize_hostname(&labels[prefix_end..].join("."), what)?;
    Ok(format!("{}.{}", labels[..prefix_end].join("."), host))
}

pub fn validate_email_local_part(input: &str) -> Result<String> {
    if input.is_empty() {
        return Err(validation_err("local part is required"));
    }
    if input.len() > EMAIL_LOCAL_MAX {
        return Err(validation_err(format!(
            "local part exceeds {EMAIL_LOCAL_MAX} characters"
        )));
    }
    if !input.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(validation_err(
            "local part may contain only ASCII letters, digits, \".\", \"_\" and \"-\"",
        ));
    }
    let local = input.to_ascii_lowercase();
    let b = local.as_bytes();
    let ok = (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && (b[b.len() - 1].is_ascii_lowercase()
            || b[b.len() - 1].is_ascii_digit()
            || b[b.len() - 1] == b'_'
            || b[b.len() - 1] == b'-')
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(c));
    if !ok {
        return Err(validation_err(
            "local part may contain only a-z, 0-9, \".\", \"_\" and \"-\", and must start with a letter or digit",
        ));
    }
    if local.contains("..") {
        return Err(validation_err("local part may not contain \"..\""));
    }
    Ok(local)
}

pub fn service_login(local: &str, domain: &str) -> Result<String> {
    let l = validate_email_local_part(local)?;
    let d = validate_domain_name(domain)?;
    let login = format!("{l}@{d}");
    if login.len() > EMAIL_MAX {
        return Err(validation_err(format!(
            "address exceeds {EMAIL_MAX} characters"
        )));
    }
    Ok(login)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailParts {
    pub local: String,
    pub domain: String,
    pub address: String,
}

pub fn normalize_hosted_email(v: &str, what: &str) -> Result<EmailParts> {
    let Some(at) = v.rfind('@') else {
        return Err(invalid(what, v, "login must be local@domain"));
    };
    if at == 0 || v.find('@') != Some(at) {
        return Err(invalid(what, v, "login must be local@domain"));
    }
    let l = validate_email_local_part(&v[..at]).map_err(|e| invalid(what, v, &e.message))?;
    let d = validate_domain_name(&v[at + 1..]).map_err(|e| invalid(what, v, &e.message))?;
    let address = format!("{l}@{d}");
    if address.len() > EMAIL_MAX {
        return Err(invalid(
            what,
            v,
            &format!("address exceeds {EMAIL_MAX} characters"),
        ));
    }
    Ok(EmailParts {
        local: l,
        domain: d,
        address,
    })
}

pub fn normalize_email(v: &str, what: &str) -> Result<EmailParts> {
    assert_str_max(what, v, 320)?;
    let Some(at) = v.rfind('@') else {
        return Err(invalid(what, v, "must look like local@domain"));
    };
    if at == 0 || at == v.len() - 1 {
        return Err(invalid(what, v, "must look like local@domain"));
    }
    let l_raw = &v[..at];
    if !l_raw.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(invalid(
            what,
            l_raw,
            "local part must be ASCII without spaces",
        ));
    }
    let local = l_raw.to_ascii_lowercase();
    static REMOTE_LOCAL_RE: OnceLock<Regex> = OnceLock::new();
    let re = REMOTE_LOCAL_RE.get_or_init(|| {
        Regex::new(r"^[a-z0-9!#%&*+/=?^_{}~-]+(?:\.[a-z0-9!#%&*+/=?^_{}~-]+)*$").unwrap()
    });
    if local.len() > 64 || !re.is_match(&local) {
        return Err(invalid(what, l_raw, "local part is not a plain dot-atom"));
    }
    let domain = normalize_hostname(&v[at + 1..], &format!("{what} domain"))?;
    let address = format!("{local}@{domain}");
    if address.len() > 254 {
        return Err(invalid(what, &address, "longer than 254 characters"));
    }
    Ok(EmailParts {
        local,
        domain,
        address,
    })
}

// ---- DB naming ----------------------------------------------------------------------------------

const MARIADB_SYSTEM_SCHEMAS: &[&str] =
    &["mysql", "information_schema", "performance_schema", "sys"];
/// `root` and `mysql` sign in over the socket, `PUBLIC` is the role of everyone and Debian's
/// packages sign in as the last one. No name the panel holds is one of them.
const MARIADB_ACCOUNTS: &[&str] = &["root", "mysql", "public", "debian-sys-maint"];
/// The heads of the users MariaDB and MySQL make for themselves (`mariadb.sys`) and of the panel's
/// sign-ons to phpMyAdmin. A name that ends in `.definer` runs the views of a database.
const MARIADB_ACCOUNT_HEADS: &[&str] = &["mariadb.", "mysql.", "xpsso-"];
/// No new user takes this name; one saved before that rule stays readable.
const MARIADB_EVENT_SCHEDULER: &str = "event_scheduler";

pub fn grant_pattern_length(name: &str) -> usize {
    name.len() + name.bytes().filter(|&b| b == b'_').count()
}

fn assert_db_name_fits(name: &str) -> Result<()> {
    if grant_pattern_length(name) > DB_NAME_MAX {
        return Err(validation_err(format!(
            "database name exceeds {DB_NAME_MAX} characters (each \"_\" counts twice because GRANT stores it escaped)"
        )));
    }
    if MARIADB_SYSTEM_SCHEMAS
        .iter()
        .any(|s| s.eq_ignore_ascii_case(name))
    {
        return Err(validation_err(format!(
            "\"{name}\" is a MariaDB system schema"
        )));
    }
    Ok(())
}

/// A MariaDB user name the panel can hold: a database name's letters within the user length,
/// and none of the accounts MariaDB and the panel make for themselves. Some panels name a user
/// `shop@example.com`: both sides of the `@` follow the same rule.
pub fn assert_mariadb_user_name(name: &str) -> Result<String> {
    for part in name.splitn(2, '@') {
        db_grant_pattern(part)?;
    }
    if name.len() > DB_USER_MAX {
        return Err(validation_err(format!(
            "database user name exceeds {DB_USER_MAX} characters"
        )));
    }
    let low = name.to_ascii_lowercase();
    if MARIADB_ACCOUNTS.contains(&low.split('@').next().unwrap_or_default())
        || MARIADB_ACCOUNT_HEADS.iter().any(|h| low.starts_with(h))
        || low.ends_with(".definer")
    {
        return Err(validation_err(format!(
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

pub fn db_name(username: &str, suffix: &str) -> Result<String> {
    let user = validate_username(username)?;
    if suffix.is_empty() {
        return Err(validation_err("database name suffix is required"));
    }
    let sb = suffix.as_bytes();
    let ok = suffix.len() <= DB_NAME_MAX
        && sb[0].is_ascii_alphanumeric()
        && sb.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_');
    if !ok {
        return Err(validation_err(
            "database name suffix may contain only letters, digits and _, starting with a letter or digit",
        ));
    }
    let full = format!("{user}_{suffix}");
    assert_db_name_fits(&full)?;
    Ok(full)
}

pub fn db_user_name(username: &str, suffix: &str) -> Result<String> {
    let name = db_name(username, suffix)?;
    if name.len() > DB_USER_MAX {
        return Err(validation_err(format!(
            "database user name exceeds {DB_USER_MAX} characters"
        )));
    }
    Ok(name)
}

pub fn assert_db_name_owned(username: &str, name: &str) -> Result<String> {
    let user = validate_username(username)?;
    let prefix = format!("{user}_");
    let Some(suffix) = name.strip_prefix(&prefix) else {
        return Err(validation_err(format!(
            "database name must start with \"{user}_\""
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
        return Err(validation_err(
            "database name may contain only letters, digits, _, - and single dots, starting with a letter or digit",
        ));
    }
    assert_db_name_fits(name)?;
    Ok(name.replace('_', "\\_"))
}

// ---- Account / Home / DocRoot / IDs -------------------------------------------------------------

pub fn assert_account_id(what: &str, v: u32) -> Result<u32> {
    if !(MIN_ACCOUNT_UID..=MAX_ACCOUNT_UID).contains(&v) {
        return Err(validation_err(format!(
            "{what} must be an integer in [{MIN_ACCOUNT_UID}, {MAX_ACCOUNT_UID}]"
        )));
    }
    Ok(v)
}

pub fn validate_home(home: &str, username: Option<&str>) -> Result<String> {
    if !home.starts_with('/') || home.len() > 4096 {
        return Err(validation_err("home must be an absolute path"));
    }
    let segments: Vec<&str> = home[1..].split('/').collect();
    if segments.len() < 2 {
        return Err(validation_err("home must not be a top-level directory"));
    }
    for &seg in &segments {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || !(seg.as_bytes()[0].is_ascii_alphanumeric() || seg.as_bytes()[0] == b'_')
            || !seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(validation_err("home contains an invalid path segment"));
        }
    }
    const SYSTEM_TOP: &[&str] = &[
        "bin", "boot", "dev", "etc", "lib", "lib32", "lib64", "libx32", "opt", "proc", "root",
        "run", "sbin", "snap", "sys", "tmp", "usr",
    ];
    const SYSTEM_VAR: &[&str] = &["cache", "lib", "lock", "log", "mail", "run", "spool", "tmp"];
    let top = segments[0];
    let second = segments[1];
    if SYSTEM_TOP.contains(&top) || (top == "var" && SYSTEM_VAR.contains(&second)) {
        return Err(validation_err("home may not be inside a system directory"));
    }
    if let Some(u) = username {
        let valid_u = validate_username(u)?;
        if segments[segments.len() - 1] != valid_u {
            return Err(validation_err("home must end with the account username"));
        }
    }
    Ok(home.to_string())
}

pub fn validate_doc_root(home_input: &str, doc_root: &str) -> Result<String> {
    let home = validate_home(home_input, None)?;
    if doc_root.is_empty() || doc_root.len() > 4096 {
        return Err(validation_err("document root is required"));
    }
    let rel = if doc_root.starts_with('/') {
        let prefix = format!("{home}/");
        doc_root
            .strip_prefix(&prefix)
            .ok_or_else(|| validation_err("document root must be inside the account home"))?
    } else {
        doc_root
    };
    if rel.is_empty() || rel.ends_with('/') {
        return Err(validation_err(
            "document root must name a directory inside home",
        ));
    }
    let segments: Vec<&str> = rel.split('/').collect();
    for &seg in &segments {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || !(seg.as_bytes()[0].is_ascii_alphanumeric() || seg.as_bytes()[0] == b'_')
            || !seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(validation_err(
                "document root contains an invalid path segment",
            ));
        }
    }
    const PROTECTED_HOME: &[&str] = &["mail", "etc", "tmp", "logs", "ssl", "backups"];
    if PROTECTED_HOME.contains(&segments[0]) {
        return Err(validation_err(format!(
            "document root may not be inside \"{}\"",
            segments[0]
        )));
    }
    Ok(format!("{home}/{}", segments.join("/")))
}

pub fn assert_id<'a>(v: &'a str, what: &str) -> Result<&'a str> {
    let b = v.as_bytes();
    let ok = !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'-');
    if ok {
        Ok(v)
    } else {
        Err(invalid(what, v, "must be 1-64 of [A-Za-z0-9_-]"))
    }
}

pub fn assert_account(a: &xpanel_core::Account) -> Result<()> {
    validate_username(&a.username)?;
    assert_account_id("uid", a.uid)?;
    assert_account_id("gid", a.gid)?;
    let h = validate_home(&a.home, Some(&a.username))?;
    if h != a.home {
        return Err(invalid("home directory", &a.home, "must be canonical"));
    }
    Ok(())
}

// ---- IP / CIDR / Upstream / Redirect ------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpVersion {
    V4,
    V6,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpAddrVal {
    pub version: IpVersion,
    pub value: u128,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CidrVal {
    pub version: IpVersion,
    pub value: u128,
    pub prefix: u8,
}

impl CidrVal {
    pub fn ip(self) -> IpAddrVal {
        IpAddrVal {
            version: self.version,
            value: self.value,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressClass {
    Loopback,
    Private,
    Forbidden,
    Public,
}

fn parse_ipv4_u128(s: &str) -> Option<u128> {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut v = 0u128;
    for p in parts {
        if p.is_empty() || p.len() > 3 {
            return None;
        }
        if p.len() > 1 && p.starts_with('0') {
            return None;
        }
        if !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n: u8 = p.parse().ok()?;
        v = (v << 8) | (n as u128);
    }
    Some(v)
}

fn parse_ipv6_u128(s: &str) -> Option<u128> {
    if s.len() < 2 || s.len() > 45 {
        return None;
    }
    let halves: Vec<&str> = s.split("::").collect();
    if halves.len() > 2 {
        return None;
    }
    let mut head: Vec<&str> = if halves[0].is_empty() {
        Vec::new()
    } else {
        halves[0].split(':').collect()
    };
    let mut tail: Vec<&str> = if halves.len() == 2 && !halves[1].is_empty() {
        halves[1].split(':').collect()
    } else {
        Vec::new()
    };

    let mut v4: Option<u128> = None;
    if halves.len() == 2 {
        if let Some(last) = tail.last().copied()
            && last.contains('.')
        {
            tail.pop();
            v4 = Some(parse_ipv4_u128(last)?);
        }
    } else if let Some(last) = head.last().copied()
        && last.contains('.')
    {
        head.pop();
        v4 = Some(parse_ipv4_u128(last)?);
    }

    let groups_len = head.len() + tail.len();
    for g in head.iter().chain(tail.iter()) {
        if g.is_empty() || g.len() > 4 || !g.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
    }
    let count = groups_len + if v4.is_some() { 2 } else { 0 };
    if (halves.len() == 1 && count != 8) || (halves.len() == 2 && count > 7) {
        return None;
    }
    let zeros = 8 - count;
    let mut v = 0u128;
    for g in head {
        let w = u16::from_str_radix(g, 16).ok()?;
        v = (v << 16) | (w as u128);
    }
    if halves.len() == 2 {
        for _ in 0..zeros {
            v <<= 16;
        }
    }
    for g in tail {
        let w = u16::from_str_radix(g, 16).ok()?;
        v = (v << 16) | (w as u128);
    }
    if let Some(v4_val) = v4 {
        v = (v << 32) | v4_val;
    }
    Some(v)
}

pub fn parse_ip(input: &str) -> Option<IpAddrVal> {
    if input.is_empty() || input.len() > 45 {
        return None;
    }
    if input.contains(':') {
        let value = parse_ipv6_u128(input)?;
        if (value >> 32) == 0xffff {
            return Some(IpAddrVal {
                version: IpVersion::V4,
                value: value & 0xffff_ffff,
            });
        }
        Some(IpAddrVal {
            version: IpVersion::V6,
            value,
        })
    } else {
        let value = parse_ipv4_u128(input)?;
        Some(IpAddrVal {
            version: IpVersion::V4,
            value,
        })
    }
}

pub fn parse_cidr(input: &str) -> Option<CidrVal> {
    let (addr_part, prefix_part) = match input.find('/') {
        Some(idx) => (&input[..idx], Some(&input[idx + 1..])),
        None => (input, None),
    };
    let addr = parse_ip(addr_part)?;
    if prefix_part.is_some() && addr.version == IpVersion::V4 && addr_part.contains(':') {
        return None;
    }
    let bits: u8 = match addr.version {
        IpVersion::V4 => 32,
        IpVersion::V6 => 128,
    };
    let prefix = if let Some(p) = prefix_part {
        if p.is_empty()
            || p.len() > 3
            || (p.len() > 1 && p.starts_with('0'))
            || !p.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let n: u8 = p.parse().ok()?;
        if n > bits {
            return None;
        }
        n
    } else {
        bits
    };
    let host_bits = (bits - prefix) as u32;
    let mask = if host_bits == 128 {
        u128::MAX
    } else if host_bits == 0 {
        0
    } else {
        (1u128 << host_bits) - 1
    };
    if (addr.value & mask) != 0 {
        return None;
    }
    Some(CidrVal {
        version: addr.version,
        value: addr.value,
        prefix,
    })
}

pub fn parse_cidr_strict(v: &str, what: &str) -> Result<CidrVal> {
    assert_str_max(what, v, 64)?;
    if v.matches('/').count() > 1 {
        return Err(invalid(what, v, "has more than one \"/\""));
    }
    if v.contains('%') {
        return Err(invalid(what, v, "zone ids are not allowed"));
    }
    parse_cidr(v).ok_or_else(|| invalid(what, v, "is not a valid IP or CIDR"))
}

pub fn format_ip(ip: IpAddrVal) -> String {
    match ip.version {
        IpVersion::V4 => {
            format!(
                "{}.{}.{}.{}",
                (ip.value >> 24) & 0xff,
                (ip.value >> 16) & 0xff,
                (ip.value >> 8) & 0xff,
                ip.value & 0xff
            )
        }
        IpVersion::V6 => {
            let mut words = [0u16; 8];
            for (i, w) in words.iter_mut().enumerate() {
                *w = ((ip.value >> ((7 - i) * 16)) & 0xffff) as u16;
            }
            let mut best: isize = -1;
            let mut best_len = 0usize;
            let mut i = 0usize;
            while i < 8 {
                if words[i] != 0 {
                    i += 1;
                    continue;
                }
                let mut j = i;
                while j < 8 && words[j] == 0 {
                    j += 1;
                }
                if j - i > best_len && j - i >= 2 {
                    best = i as isize;
                    best_len = j - i;
                }
                i = j;
            }
            let hex: Vec<String> = words.iter().map(|w| format!("{w:x}")).collect();
            if best == -1 {
                hex.join(":")
            } else {
                let b = best as usize;
                format!("{}::{}", hex[..b].join(":"), hex[b + best_len..].join(":"))
            }
        }
    }
}

pub fn format_cidr(c: CidrVal) -> String {
    let bits = match c.version {
        IpVersion::V4 => 32,
        IpVersion::V6 => 128,
    };
    let ip_s = format_ip(c.ip());
    if c.prefix == bits {
        ip_s
    } else {
        format!("{ip_s}/{}", c.prefix)
    }
}

/// Remote Service IPs (cPanel WHM): remote SMTP servers exempt from the Postfix client limits
/// (never a relay permission) and remote nameservers allowed to transfer zones.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteServiceIps {
    pub smtp: Vec<String>,
    pub nameservers: Vec<String>,
}

/// Each list holds at most 64 canonical addresses or networks of /8 (IPv6 /16) or longer,
/// deduplicated and sorted.
pub fn validate_remote_service_ips(v: &RemoteServiceIps) -> Result<RemoteServiceIps> {
    let list = |raw: &[String], what: &str| -> Result<Vec<String>> {
        if raw.len() > 64 {
            return Err(invalid(
                what,
                &raw.len().to_string(),
                "lists at most 64 entries",
            ));
        }
        let mut out = BTreeSet::new();
        for item in raw {
            let cidr = parse_cidr_strict(item.trim(), what)?;
            let min = match cidr.version {
                IpVersion::V4 => 8,
                IpVersion::V6 => 16,
            };
            if cidr.prefix < min {
                return Err(invalid(what, item, "must be /8 (IPv6 /16) or longer"));
            }
            out.insert(format_cidr(cidr));
        }
        Ok(out.into_iter().collect())
    };
    Ok(RemoteServiceIps {
        smtp: list(&v.smtp, "remote SMTP server")?,
        nameservers: list(&v.nameservers, "remote nameserver")?,
    })
}

pub fn cidr_contains(cidr: CidrVal, ip: IpAddrVal) -> bool {
    if cidr.version != ip.version {
        return false;
    }
    let bits = match ip.version {
        IpVersion::V4 => 32u32,
        IpVersion::V6 => 128u32,
    };
    let shift = bits - cidr.prefix as u32;
    if shift == 128 {
        true
    } else if shift == 0 {
        ip.value == cidr.value
    } else {
        (ip.value >> shift) == (cidr.value >> shift)
    }
}

pub fn is_loopback(ip: IpAddrVal) -> bool {
    match ip.version {
        IpVersion::V4 => (ip.value >> 24) == 127,
        IpVersion::V6 => ip.value == 1,
    }
}

pub fn is_loopback_cidr(c: CidrVal) -> bool {
    match c.version {
        IpVersion::V4 => c.prefix >= 8 && (c.value >> 24) == 127,
        IpVersion::V6 => c.prefix == 128 && c.value == 1,
    }
}

pub fn classify_ip(ip_str: &str) -> AddressClass {
    let Some(ip) = parse_ip(ip_str) else {
        return AddressClass::Forbidden;
    };
    match ip.version {
        IpVersion::V4 => {
            if (ip.value >> 24) == 127 {
                return AddressClass::Loopback;
            }
            let a = ip.value >> 24;
            let b = (ip.value >> 16) & 0xff;
            if a == 0 || (a == 169 && b == 254) || (a >= 224) {
                return AddressClass::Forbidden;
            }
            // 100.64/10 is carrier-grade NAT and 198.18/15 the benchmarking range.
            if a == 10
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && b == 168)
                || (a == 100 && (64..=127).contains(&b))
                || (a == 198 && (18..=19).contains(&b))
            {
                return AddressClass::Private;
            }
            AddressClass::Public
        }
        IpVersion::V6 => {
            if ip.value == 1 {
                return AddressClass::Loopback;
            }
            if ip.value == 0 {
                return AddressClass::Forbidden;
            }
            // IPv4-mapped / IPv4-compatible / NAT64
            let top96 = ip.value >> 32;
            let g0 = ((ip.value >> 112) & 0xffff) as u16;
            let g1 = ((ip.value >> 96) & 0xffff) as u16;
            if (ip.value >> 48) == 0 && (top96 == 0xffff || top96 == 0) {
                return AddressClass::Forbidden;
            }
            // NAT64 (64:ff9b::/96) and 6to4 (2002::/16) carry an IPv4 address of any kind.
            if (g0 == 0x0064 && g1 == 0xff9b) || g0 == 0x2002 {
                return AddressClass::Forbidden;
            }
            if (g0 & 0xffc0) == 0xfe80 || (g0 & 0xffc0) == 0xfec0 || (g0 & 0xff00) == 0xff00 {
                return AddressClass::Forbidden;
            }
            if (g0 & 0xfe00) == 0xfc00 {
                return AddressClass::Private;
            }
            AddressClass::Public
        }
    }
}

/// A public address of another network, the only kind an outbound fetch may be pinned to: an
/// IPv4-mapped IPv6 address never is one, whatever the address inside it.
pub fn is_public_address(ip: &std::net::IpAddr) -> bool {
    xpanel_core::validation::is_public(*ip) && classify_ip(&ip.to_string()) == AddressClass::Public
}

pub fn canonical_ipv4(v: &str, what: &str) -> Result<String> {
    assert_str_max(what, v, 64)?;
    if v.contains(':') {
        return Err(invalid(what, v, "is not a dotted-quad IPv4 address"));
    }
    match parse_ip(v) {
        Some(ip) if ip.version == IpVersion::V4 => Ok(format_ip(ip)),
        _ => Err(invalid(what, v, "is not a dotted-quad IPv4 address")),
    }
}

pub fn canonical_ipv6(v: &str, what: &str) -> Result<String> {
    assert_str_max(what, v, 64)?;
    match parse_ip(v) {
        Some(ip) if ip.version == IpVersion::V6 => Ok(format_ip(ip)),
        Some(_) => Err(invalid(what, v, "is an IPv4 or IPv4-mapped address")),
        None => Err(invalid(what, v, "is not an IPv6 address")),
    }
}

pub fn is_private_address(raw: &str) -> bool {
    let Some(ip) = parse_ip(raw) else {
        return false;
    };
    match ip.version {
        IpVersion::V6 => (ip.value >> 121) == 0x7e,
        IpVersion::V4 => {
            let a = ip.value >> 24;
            let b = (ip.value >> 16) & 0xff;
            a == 10
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && b == 168)
                || (a == 100 && (64..=127).contains(&b))
        }
    }
}

pub fn parse_port_spec(input: &str) -> Option<(u16, u16)> {
    let parts: Vec<&str> = input.split('-').collect();
    if parts.len() > 2 {
        return None;
    }
    let parse_p = |s: &str| -> Option<u16> {
        if s.is_empty()
            || s.len() > 5
            || s.starts_with('0')
            || !s.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let n: u32 = s.parse().ok()?;
        if (1..=65535).contains(&n) {
            Some(n as u16)
        } else {
            None
        }
    };
    let from = parse_p(parts[0])?;
    let to = parse_p(parts[parts.len() - 1])?;
    if parts.len() == 2 && from >= to {
        return None;
    }
    Some((from, to))
}

pub fn parse_forward_target(input: &str) -> Option<(IpAddrVal, u16)> {
    if input.len() > 64 {
        return None;
    }
    let (ip_str, port_str) = if input.starts_with('[') {
        let close = input.find("]:")?;
        (&input[1..close], &input[close + 2..])
    } else {
        let colon = input.rfind(':')?;
        (&input[..colon], &input[colon + 1..])
    };
    if port_str.is_empty()
        || port_str.len() > 5
        || port_str.starts_with('0')
        || !port_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let port_u32: u32 = port_str.parse().ok()?;
    if !(1..=65535).contains(&port_u32) {
        return None;
    }
    let ip = parse_ip(ip_str)?;
    if input.starts_with('[') && ip.version != IpVersion::V6 {
        return None;
    }
    let unusable = is_loopback(ip)
        || ip.value == 0
        || match ip.version {
            IpVersion::V4 => {
                (ip.value >> 24) == 0 || (ip.value >> 16) == 0xa9fe || (ip.value >> 28) >= 0xe
            }
            IpVersion::V6 => (ip.value >> 118) == 0x3fa || (ip.value >> 120) == 0xff,
        };
    if unusable {
        return None;
    }
    Some((ip, port_u32 as u16))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamHostKind {
    Ip,
    Name,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamAddressClass {
    Loopback,
    Private,
    Forbidden,
    Public,
    Name,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upstream {
    pub scheme: String,
    pub host: String,
    pub host_literal: String,
    pub port: u16,
    pub path: String,
    pub url: String,
    pub host_kind: UpstreamHostKind,
    pub address_class: UpstreamAddressClass,
}

pub fn parse_upstream(v: &str, what: &str) -> Result<Upstream> {
    assert_str_max(what, v, 512)?;
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"^(https?)://(\[[0-9a-fA-F:.]+\]|[A-Za-z0-9.-]+)(?::(\d{1,5}))?(/[A-Za-z0-9._~/-]*)?$",
        )
        .unwrap()
    });
    let caps = re.captures(v).ok_or_else(|| {
        invalid(
            what,
            v,
            "must be http(s)://host[:port][/path] without credentials, query or spaces",
        )
    })?;
    let scheme = caps[1].to_string();
    let raw_host = &caps[2];
    let bracketed = raw_host.starts_with('[');
    let host = if bracketed {
        raw_host[1..raw_host.len() - 1].to_ascii_lowercase()
    } else {
        raw_host.to_ascii_lowercase()
    };
    let parsed_ip = parse_ip(&host);
    if bracketed && parsed_ip.map(|p| p.version) != Some(IpVersion::V6) {
        return Err(invalid(what, v, "bracketed host must be IPv6"));
    }
    if !bracketed && parsed_ip.map(|p| p.version) == Some(IpVersion::V6) {
        return Err(invalid(what, v, "IPv6 hosts must be bracketed"));
    }
    if parsed_ip.map(|p| p.version) == Some(IpVersion::V4)
        && host.split('.').any(|o| o.len() > 1 && o.starts_with('0'))
    {
        return Err(invalid(what, v, "IPv4 octets must not have leading zeros"));
    }
    if parsed_ip.is_none() && host != "localhost" && !is_domain_name(&host) {
        return Err(invalid(what, v, "host is not a valid name"));
    }
    let port: u16 = match caps.get(3) {
        None => {
            if scheme == "https" {
                443
            } else {
                80
            }
        }
        Some(m) => {
            let p: u32 = m
                .as_str()
                .parse()
                .map_err(|_| invalid(what, v, "invalid port"))?;
            if !(1..=65535).contains(&p) {
                return Err(invalid(what, v, "port must be within 1..65535"));
            }
            p as u16
        }
    };
    let path = caps.get(4).map(|m| m.as_str()).unwrap_or("").to_string();
    if path.split('/').any(|seg| seg == "." || seg == "..") {
        return Err(invalid(what, v, "path must not contain dot segments"));
    }
    let host_literal = if parsed_ip.map(|p| p.version) == Some(IpVersion::V6) {
        format!("[{host}]")
    } else {
        host.clone()
    };
    let (host_kind, address_class) = if host == "localhost" {
        (UpstreamHostKind::Ip, UpstreamAddressClass::Loopback)
    } else if parsed_ip.is_some() {
        let cls = match classify_ip(&host) {
            AddressClass::Loopback => UpstreamAddressClass::Loopback,
            AddressClass::Private => UpstreamAddressClass::Private,
            AddressClass::Forbidden => UpstreamAddressClass::Forbidden,
            AddressClass::Public => UpstreamAddressClass::Public,
        };
        (UpstreamHostKind::Ip, cls)
    } else {
        (UpstreamHostKind::Name, UpstreamAddressClass::Name)
    };
    let url = format!("{scheme}://{host_literal}:{port}{path}");
    Ok(Upstream {
        scheme,
        host,
        host_literal,
        port,
        path,
        url,
        host_kind,
        address_class,
    })
}

/// Loopback ports no site may proxy to: the panel, the server's own services and the ports of
/// the server settings (`backendPort`, `backendTlsPort`, `panelPort`, `sshPort`).
pub fn reserved_loopback_ports(of_settings: [u16; 4]) -> BTreeSet<u16> {
    [
        MANAGEMENT_PUBLIC_PORTS,
        MANAGEMENT_BACKEND_PORTS,
        LOCAL_SERVICE_PORTS,
        &of_settings,
    ]
    .concat()
    .into_iter()
    .collect()
}

/// The address an application or proxy site passes its requests to.
pub fn assert_site_upstream(
    site_type: SiteType,
    raw: &str,
    reserved: &BTreeSet<u16>,
) -> Result<Upstream> {
    let refuse = |why: &str| Err(invalid("upstream", raw, why).on_field("upstream"));
    let u = parse_upstream(raw, "upstream").map_err(|e| e.on_field("upstream"))?;
    match u.address_class {
        UpstreamAddressClass::Forbidden => return refuse("targets a forbidden address range"),
        UpstreamAddressClass::Private => return refuse("targets a private address range"),
        UpstreamAddressClass::Loopback if reserved.contains(&u.port) => {
            return refuse("targets a reserved local port");
        }
        UpstreamAddressClass::Loopback if u.port < 1024 => {
            return refuse("loopback apps must use an unprivileged port");
        }
        UpstreamAddressClass::Loopback => {}
        _ if site_type != SiteType::Proxy => return refuse("applications listen on loopback"),
        _ => {}
    }
    Ok(u)
}

pub fn assert_site_redirect(r: &DomainRedirect) -> Result<()> {
    let keeps_scheme = r.to.starts_with("//");
    let whole = match keeps_scheme {
        true => format!("https:{}", r.to),
        false => r.to.clone(),
    };
    let checked = assert_redirect_url(&whole, "redirect target").and_then(|to| {
        if keeps_scheme && !r.keep_path {
            return Err(invalid(
                "redirect target",
                &r.to,
                "a target without http: or https: is for a redirect that keeps the path",
            ));
        }
        if r.keep_path && to.contains(['?', '#', '%', '$']) {
            return Err(invalid(
                "redirect target",
                to,
                "a redirect that keeps the path takes no query, fragment, \"%\" or \"$\"",
            ));
        }
        if r.code != 301 && r.code != 302 {
            return Err(invalid(
                "redirect code",
                &r.code.to_string(),
                "must be 301 or 302",
            ));
        }
        Ok(())
    });
    checked.map_err(|e| e.on_field("redirect"))
}

pub fn assert_redirect_url<'a>(v: &'a str, what: &str) -> Result<&'a str> {
    assert_str_max(what, v, 2048)?;
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^https?://(?:\[[0-9a-fA-F:.]+\]|[A-Za-z0-9.-]+)(?::\d{1,5})?(?:[/?#][A-Za-z0-9._~:/?#\[\]@!&'()*+,;=%-]*)?$").unwrap()
    });
    if !re.is_match(v) {
        return Err(invalid(
            what,
            v,
            "must be an absolute http(s) URL of URL-safe characters",
        ));
    }
    static HOST_RE: OnceLock<Regex> = OnceLock::new();
    let hre = HOST_RE.get_or_init(|| Regex::new(r"^https?://(\[[^\]]+\]|[^/:?#]+)").unwrap());
    let host = hre
        .captures(v)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str())
        .unwrap_or("");
    let bare = if host.starts_with('[') && host.ends_with(']') {
        &host[1..host.len() - 1]
    } else {
        host
    };
    if parse_ip(bare).is_none() && !is_domain_name(&bare.to_ascii_lowercase()) {
        return Err(invalid(what, v, "host is not a valid name"));
    }
    Ok(v)
}

// ---- PCRE / Nginx Regex -------------------------------------------------------------------------

fn starts_with_quantifier_brace(s: &str, open_only: bool) -> bool {
    if !s.starts_with('{') {
        return false;
    }
    let Some(close) = s.find('}') else {
        return false;
    };
    let inner = &s[1..close];
    let Some((min_p, max_p)) = inner.split_once(',') else {
        return false;
    };
    if min_p.is_empty() || !min_p.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if open_only {
        max_p.is_empty()
    } else {
        max_p.bytes().all(|b| b.is_ascii_digit())
    }
}

fn has_nested_quantifier(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut stack: Vec<bool> = Vec::new();
    let mut unbounded = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'\\' {
            i += 2;
            continue;
        } else if c == b'[' {
            i += 1;
            while i < bytes.len() && bytes[i] != b']' {
                if bytes[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
        } else if c == b'(' {
            stack.push(unbounded);
            unbounded = false;
        } else if c == b')' {
            let inner = unbounded;
            let next_repeats = i + 1 < bytes.len()
                && (bytes[i + 1] == b'+'
                    || bytes[i + 1] == b'*'
                    || starts_with_quantifier_brace(&s[i + 1..], false));
            if inner && next_repeats {
                return true;
            }
            unbounded = stack.pop().unwrap_or(false) || inner;
        } else if c == b'+' || c == b'*' || starts_with_quantifier_brace(&s[i..], true) {
            unbounded = true;
        }
        i += 1;
    }
    false
}

pub fn assert_regex<'a>(v: &'a str, what: &str) -> Result<&'a str> {
    assert_str_max(what, v, 256)?;
    if v.is_empty() {
        return Err(invalid(what, v, "is empty"));
    }
    if has_control(v) {
        return Err(invalid(what, v, "contains control characters or newlines"));
    }
    if v.contains('"') || v.contains('\'') || v.contains('`') {
        return Err(invalid(what, v, "must not contain quotes"));
    }
    let trailing_slashes = v.bytes().rev().take_while(|&b| b == b'\\').count();
    if trailing_slashes % 2 == 1 {
        return Err(invalid(what, v, "ends with a dangling backslash"));
    }
    static VAR_RE: OnceLock<Regex> = OnceLock::new();
    if VAR_RE
        .get_or_init(|| Regex::new(r"\$\{\$|\$\{|\$[A-Za-z_]").unwrap())
        .is_match(v)
    {
        return Err(invalid(what, v, "must not reference nginx variables"));
    }
    // Check group prefixes: allow (?:, (?=, (?!, (?<, (?i)
    let vb = v.as_bytes();
    for i in 0..vb.len() {
        if vb[i] == b'(' && i + 1 < vb.len() && vb[i + 1] == b'?' {
            let valid_ext = matches!(
                vb.get(i + 2).copied(),
                Some(b':' | b'=' | b'!' | b'<' | b'i')
            );
            if !valid_ext {
                return Err(invalid(
                    what,
                    v,
                    "only (?:, (?=, (?!, (?<, (?i) groups are allowed",
                ));
            }
        }
    }
    // Validate regex compilation (strip (?i) for standard regex check)
    let normalized = v.replace("(?i)", "");
    if Regex::new(&normalized).is_err() {
        return Err(invalid(what, v, "does not compile"));
    }
    if has_nested_quantifier(v) {
        return Err(invalid(
            what,
            v,
            "nests quantifiers (catastrophic backtracking)",
        ));
    }
    Ok(v)
}

// ---- Quoting ------------------------------------------------------------------------------------

pub fn nginx_quote(s: &str, what: &str) -> Result<String> {
    if has_ascii_control(s) || has_control(s) {
        return Err(invalid(what, s, "contains control characters or newlines"));
    }
    if s.contains('$') {
        return Err(invalid(
            what,
            s,
            "must not contain \"$\" (nginx variable interpolation)",
        ));
    }
    Ok(format!(
        "\"{}\"",
        s.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

pub fn nginx_regex_quote(s: &str, what: &str) -> Result<String> {
    if has_ascii_control(s) || has_control(s) {
        return Err(invalid(what, s, "contains control characters or newlines"));
    }
    Ok(format!(
        "\"{}\"",
        s.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

pub fn apache_quote(s: &str, what: &str) -> Result<String> {
    if has_ascii_control(s) || has_control(s) {
        return Err(invalid(what, s, "contains control characters or newlines"));
    }
    if s.contains('"') || s.contains('\\') || s.contains('$') {
        return Err(invalid(
            what,
            s,
            "must not contain quotes, backslashes or \"$\"",
        ));
    }
    Ok(format!("\"{s}\""))
}

pub fn ini_value(v: &str, what: &str) -> Result<String> {
    if v.len() > 4096 {
        return Err(invalid(what, v, "is too long"));
    }
    static BARE_RE: OnceLock<Regex> = OnceLock::new();
    if BARE_RE
        .get_or_init(|| Regex::new(r"^[A-Za-z0-9_.:/@+%*,-]+$").unwrap())
        .is_match(v)
    {
        return Ok(v.to_string());
    }
    static EXPR_RE: OnceLock<Regex> = OnceLock::new();
    if EXPR_RE
        .get_or_init(|| Regex::new(r"^[A-Z0-9_ ~&|^!()]+$").unwrap())
        .is_match(v)
        && v.bytes().any(|b| b"~&|^!".contains(&b))
    {
        return Ok(v.to_string());
    }
    if !v.bytes().all(|b| (0x20..=0x7e).contains(&b))
        || v.contains('"')
        || v.contains('\\')
        || v.contains('$')
    {
        return Err(invalid(
            what,
            v,
            "must not contain quotes, backslashes, \"$\" or control characters",
        ));
    }
    Ok(format!("\"{v}\""))
}

pub fn ols_value(s: &str, what: &str) -> Result<String> {
    if has_ascii_control(s) || has_control(s) {
        return Err(invalid(what, s, "contains control characters or newlines"));
    }
    if s.contains('{') || s.contains('}') {
        return Err(invalid(what, s, "must not contain braces"));
    }
    Ok(s.to_string())
}

// ---- PHP version / handlers / INI / FPM ---------------------------------------------------------

pub fn is_php_version(v: &str) -> bool {
    SUPPORTED_PHP_VERSIONS.contains(&v)
}

pub fn assert_php_version(v: &str) -> Result<&'static str> {
    SUPPORTED_PHP_VERSIONS
        .iter()
        .copied()
        .find(|&s| s == v)
        .ok_or_else(|| {
            validation_with(
                "unsupported PHP version",
                vec![("version", serde_json::Value::String(preview_str(v)))],
            )
        })
}

/// `(major, minor)` of a version written as `8.3`, for ordering versions by number.
pub fn php_version_number(v: &str) -> Option<(u8, u8)> {
    let (major, minor) = v.split_once('.')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// Whether a PHP version builds a module in, so that the module has no package of its own:
/// `json` from PHP 8.0, `opcache` from 8.5, both `json` and `xml` in the build of 5.4.
pub fn php_module_built_in(version: &str, module: &str) -> bool {
    let number = php_version_number(version).unwrap_or_default();
    match module {
        "json" | "xml" if version == PHP_FROM_SOURCE => true,
        "json" => number >= (8, 0),
        "opcache" => number >= (8, 5),
        _ => false,
    }
}

/// ionCube's Loader as a PHP module, by the name of its file here and in Remi's package. `php -m` prints
/// it as `ionCube Loader`.
pub const IONCUBE_LOADER: &str = "ioncube_loader";

/// The release that `scripts/ioncube-loader.sh` fetches.
pub const IONCUBE_LOADER_VERSION: &str = "15.5.1";

/// Whether ionCube makes its Loader for a PHP version of the package sources. It left 8.0 out.
pub fn ioncube_loader_made_for(version: &str) -> bool {
    php_version_number(version).is_some_and(|n| n != (8, 0) && ((5, 6)..=(8, 5)).contains(&n))
}

/// Whether every server with PHP `version` has `module`, named as `php -m` prints it in lower case:
/// it is part of PHP, or of the packages each version is installed with.
pub fn php_module_standard(version: &str, module: &str) -> bool {
    let number = php_version_number(version).unwrap_or_default();
    match module {
        "ereg" | "mysql" => number < (7, 0),
        "wddx" => number < (7, 4),
        "sodium" => number >= (7, 2),
        _ => [
            "bcmath",
            "calendar",
            "core",
            "ctype",
            "curl",
            "date",
            "dom",
            "exif",
            "fileinfo",
            "filter",
            "ftp",
            "gd",
            "gettext",
            "hash",
            "iconv",
            "intl",
            "json",
            "lexbor",
            "libxml",
            "mbstring",
            "mhash",
            "mysqli",
            "mysqlnd",
            "openssl",
            "pcntl",
            "pcre",
            "pdo",
            "pdo_mysql",
            "pdo_sqlite",
            "phar",
            "posix",
            "random",
            "readline",
            "reflection",
            "session",
            "shmop",
            "simplexml",
            "soap",
            "sockets",
            "spl",
            "sqlite3",
            "standard",
            "sysvmsg",
            "sysvsem",
            "sysvshm",
            "tokenizer",
            "uri",
            "xml",
            "xmlreader",
            "xmlwriter",
            "xsl",
            "zip",
            "zlib",
        ]
        .contains(&module),
    }
}

/// Remi's package suffix of the zip module: a PECL build below PHP 8.6, part of PHP from 8.6.
pub fn remi_zip_module(version: &str) -> &'static str {
    if php_version_number(version).unwrap_or_default() >= (8, 6) {
        "zip"
    } else {
        "pecl-zip"
    }
}

/// Remi's package suffix of `json`: a PECL build for PHP 5.6, part of PHP from 7.0.
pub fn remi_json_module(version: &str) -> &'static str {
    if php_version_number(version).unwrap_or_default() >= (7, 0) {
        "json"
    } else {
        "pecl-jsonc"
    }
}

/// Remi's package suffix of `sodium`: a PECL build below PHP 7.2, part of PHP from 7.2.
pub fn remi_sodium_module(version: &str) -> &'static str {
    if php_version_number(version).unwrap_or_default() >= (7, 2) {
        "sodium"
    } else {
        "pecl-libsodium"
    }
}

/// Where a version stands upstream on `today` (`YYYY-MM-DD`): `active`, `security-only` or
/// `end-of-life`, with the last day of each of the first two.
pub fn upstream_support(
    active_until: &str,
    security_until: &str,
    today: &str,
) -> serde_json::Value {
    let state = if today <= active_until {
        "active"
    } else if today <= security_until {
        "security-only"
    } else {
        "end-of-life"
    };
    serde_json::json!({
        "state": state, "activeUntil": active_until, "securityUntil": security_until,
    })
}

/// [`upstream_support`] of a PHP version; `None` for one the product does not know.
pub fn php_lifecycle(version: &str, today: &str) -> Option<serde_json::Value> {
    let (_, active_until, security_until) =
        PHP_SUPPORT_ENDS.iter().find(|(v, _, _)| *v == version)?;
    Some(upstream_support(active_until, security_until, today))
}

/// Every known PHP version with where it stands upstream on `today`, oldest first.
pub fn php_versions_with_lifecycle(today: &str) -> Vec<serde_json::Value> {
    SUPPORTED_PHP_VERSIONS
        .iter()
        .map(|v| serde_json::json!({ "version": v, "lifecycle": php_lifecycle(v, today) }))
        .collect()
}

/// The version a site that asks for `wanted` runs on when only `installed` exist: `wanted`
/// itself, else the nearest one above it, else the highest one below it. The one built from
/// source, which gets no fixes of its own, stands in for nothing newer than itself.
pub fn nearest_php_version<'a>(
    wanted: &str,
    installed: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let want = php_version_number(wanted)?;
    let mut all: Vec<((u8, u8), &str)> = installed
        .into_iter()
        .filter(|v| *v != PHP_FROM_SOURCE || Some(want) <= php_version_number(PHP_FROM_SOURCE))
        .filter_map(|v| Some((php_version_number(v)?, v)))
        .collect();
    all.sort();
    all.iter()
        .find(|(n, _)| *n >= want)
        .or(all.last())
        .map(|(_, v)| *v)
}

/// What a site that asked for `wanted` can have instead, where of the versions in `here` it gets
/// the one without fixes from its makers.
pub fn php_other_choice<'a>(
    wanted: &str,
    here: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let mut here: Vec<&str> = here.into_iter().collect();
    if nearest_php_version(wanted, here.iter().copied()) != Some(PHP_FROM_SOURCE) {
        return None;
    }
    here.retain(|v| *v != PHP_FROM_SOURCE);
    nearest_php_version(PHP_FROM_SOURCE, here)
}

pub fn assert_php_version_loose(v: &str) -> Result<&str> {
    static RE: OnceLock<Regex> = OnceLock::new();
    if RE
        .get_or_init(|| Regex::new(r"^[5-9]\.[0-9]{1,2}$").unwrap())
        .is_match(v)
    {
        Ok(v)
    } else {
        Err(validation_err("php version must look like 8.3"))
    }
}

pub fn php_compact(v: &str) -> Result<String> {
    Ok(assert_php_version(v)?.replace('.', ""))
}

pub fn assert_php_version_list(list: &[String]) -> Result<Vec<String>> {
    if list.len() > SUPPORTED_PHP_VERSIONS.len() {
        return Err(validation_err("too many PHP versions"));
    }
    let mut out = Vec::with_capacity(list.len());
    let mut seen = BTreeSet::new();
    for v in list {
        let valid = assert_php_version(v)?;
        if !seen.insert(valid) {
            return Err(validation_err("duplicate PHP version"));
        }
        out.push(valid.to_string());
    }
    Ok(out)
}

pub const PREFORK_REFUSED_MSG: &str = "settings.apacheMpm \"prefork\" is refused: xPanel serves accounts only with mpm_itk, because the shared prefork Apache user cannot read account document roots or be confined to one account. Set settings.apacheMpm to \"itk\" in the server.json state file.";

pub fn refuse_prefork() -> XpanelError {
    let mut detail = BTreeMap::new();
    detail.insert(
        "field".to_string(),
        serde_json::Value::String("settings.apacheMpm".to_string()),
    );
    detail.insert(
        "value".to_string(),
        serde_json::Value::String("prefork".to_string()),
    );
    detail.insert(
        "fix".to_string(),
        serde_json::Value::String("itk".to_string()),
    );
    detail.insert(
        "reason".to_string(),
        serde_json::Value::String("prefork_refused".to_string()),
    );
    XpanelError::with_detail(ErrorCode::EngineUnavailable, PREFORK_REFUSED_MSG, detail)
}

pub fn assert_handler_available(
    handler: PhpHandler,
    engine: Engine,
    mpm: ApacheMpm,
    itk_available: bool,
) -> Result<()> {
    match engine {
        Engine::Openlitespeed => {
            if handler == PhpHandler::Lsphp {
                Ok(())
            } else {
                Err(XpanelError::new(
                    ErrorCode::EngineUnavailable,
                    "Apache handlers are unavailable while OpenLiteSpeed is the engine",
                ))
            }
        }
        Engine::Apache => {
            if mpm == ApacheMpm::Prefork {
                return Err(refuse_prefork());
            }
            if !itk_available {
                return Err(XpanelError::new(
                    ErrorCode::EngineUnavailable,
                    "mpm_itk is not available on this host; refusing to serve accounts as the shared web server user",
                ));
            }
            match handler {
                PhpHandler::Fpm => Ok(()),
                PhpHandler::Lsphp => Err(XpanelError::new(
                    ErrorCode::EngineUnavailable,
                    "lsphp requires the OpenLiteSpeed engine",
                )),
            }
        }
    }
}

fn is_function_name(name: &str) -> bool {
    static FN_RE: OnceLock<Regex> = OnceLock::new();
    FN_RE
        .get_or_init(|| Regex::new(r"^[a-z_][a-z0-9_]{0,63}$").unwrap())
        .is_match(name)
}

pub fn assert_function_names(names: &[String]) -> Result<()> {
    match names.iter().find(|n| !is_function_name(n)) {
        Some(n) => Err(validation_err(format!("invalid function name: {n}"))),
        None => Ok(()),
    }
}

/// The functions a `disable_functions` of another server names beside those no site here may ever
/// call. PHP takes no other sign in a function's name, so any other word names none.
pub fn site_disabled_functions(value: &str) -> Vec<String> {
    let never = |f: &str| DANGEROUS_FUNCTIONS.contains(&f) && php_function_switch(f).is_none();
    let names: BTreeSet<String> = value
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(str::to_ascii_lowercase)
        .filter(|f| is_function_name(f) && !never(f))
        .collect();
    names.into_iter().collect()
}

/// Refuses a name that is none of [`DANGEROUS_FUNCTIONS`].
pub fn assert_disabled_functions(names: &[String]) -> Result<()> {
    match names
        .iter()
        .find(|n| !DANGEROUS_FUNCTIONS.contains(&n.as_str()))
    {
        Some(n) => Err(validation_err(format!(
            "\"{n}\" is not a disabled function"
        ))),
        None => Ok(()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhpIniScope {
    User,
    Pool,
}

pub fn php_ini_scope(name: &str) -> Option<PhpIniScope> {
    match name {
        "memory_limit"
        | "upload_max_filesize"
        | "post_max_size"
        | "max_execution_time"
        | "max_input_time"
        | "max_input_vars"
        | "max_input_nesting_level"
        | "max_file_uploads"
        | "default_socket_timeout"
        | "display_errors"
        | "display_startup_errors"
        | "log_errors"
        | "html_errors"
        | "error_reporting"
        | "date.timezone"
        | "short_open_tag"
        | "output_buffering"
        | "zlib.output_compression"
        | "default_charset"
        | "session.gc_maxlifetime"
        | "session.cookie_lifetime"
        | "session.cookie_secure"
        | "session.cookie_httponly"
        | "session.use_strict_mode"
        | "session.use_only_cookies"
        | "session.cookie_samesite" => Some(PhpIniScope::User),
        "allow_url_fopen" | "file_uploads" => Some(PhpIniScope::Pool),
        _ => None,
    }
}

pub fn parse_ini_size(v: &str) -> Option<u64> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let caps = RE
        .get_or_init(|| Regex::new(r"^(?i)(\d{1,12})([KMG]?)$").unwrap())
        .captures(v)?;
    let num: u64 = caps[1].parse().ok()?;
    let mult: u64 = match caps[2].to_ascii_uppercase().as_str() {
        "" => 1,
        "K" => 1024,
        "M" => 1024 * 1024,
        "G" => 1024 * 1024 * 1024,
        _ => return None,
    };
    num.checked_mul(mult)
}

fn canonical_ini_size(v: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    if let Some(caps) = RE
        .get_or_init(|| Regex::new(r"^(?i)(\d{1,12})([KMG]?)$").unwrap())
        .captures(v)
    {
        let num: u64 = caps[1].parse().unwrap_or(0);
        let unit = caps[2].to_ascii_uppercase();
        format!("{num}{unit}")
    } else {
        v.to_string()
    }
}

fn normalize_ini_bool(v: &str) -> Option<String> {
    match v.to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some("On".to_string()),
        "0" | "off" | "false" | "no" => Some("Off".to_string()),
        _ => None,
    }
}

fn normalize_ini_int(v: &str, min: i64, max: i64) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    if !RE
        .get_or_init(|| Regex::new(r"^-?\d{1,10}$").unwrap())
        .is_match(v)
    {
        return None;
    }
    let n: i64 = v.parse().ok()?;
    if (min..=max).contains(&n) {
        Some(n.to_string())
    } else {
        None
    }
}

fn normalize_ini_size(v: &str, min: u64, max: u64) -> Option<String> {
    let bytes = parse_ini_size(v)?;
    if (min..=max).contains(&bytes) {
        Some(canonical_ini_size(v))
    } else {
        None
    }
}

fn normalize_error_level(v: &str) -> Option<String> {
    let s = v.trim();
    static NUM_RE: OnceLock<Regex> = OnceLock::new();
    if NUM_RE
        .get_or_init(|| Regex::new(r"^-?\d{1,6}$").unwrap())
        .is_match(s)
    {
        let n: i64 = s.parse().ok()?;
        return Some(n.to_string());
    }
    static EXPR_RE: OnceLock<Regex> = OnceLock::new();
    if !EXPR_RE
        .get_or_init(|| {
            Regex::new(r"^~?\s*(?:E_[A-Z_]+|\d{1,6})(?:\s*[&|^]\s*~?\s*(?:E_[A-Z_]+|\d{1,6}))*$")
                .unwrap()
        })
        .is_match(s)
    {
        return None;
    }
    const E_CONSTANTS: &[&str] = &[
        "E_ERROR",
        "E_WARNING",
        "E_PARSE",
        "E_NOTICE",
        "E_CORE_ERROR",
        "E_CORE_WARNING",
        "E_COMPILE_ERROR",
        "E_COMPILE_WARNING",
        "E_USER_ERROR",
        "E_USER_WARNING",
        "E_USER_NOTICE",
        "E_STRICT",
        "E_RECOVERABLE_ERROR",
        "E_DEPRECATED",
        "E_USER_DEPRECATED",
        "E_ALL",
    ];
    static CONST_RE: OnceLock<Regex> = OnceLock::new();
    for m in CONST_RE
        .get_or_init(|| Regex::new(r"E_[A-Z_]+").unwrap())
        .find_iter(s)
    {
        if !E_CONSTANTS.contains(&m.as_str()) {
            return None;
        }
    }
    static OP_RE: OnceLock<Regex> = OnceLock::new();
    let step1 = OP_RE
        .get_or_init(|| Regex::new(r"\s*([&|^])\s*").unwrap())
        .replace_all(s, " $1 ");
    static TILDE_RE: OnceLock<Regex> = OnceLock::new();
    let step2 = TILDE_RE
        .get_or_init(|| Regex::new(r"~\s+").unwrap())
        .replace_all(&step1, "~");
    Some(step2.into_owned())
}

pub fn sanitize_php_ini(
    ini: &BTreeMap<String, String>,
    max_memory_mb: Option<Limit>,
) -> Result<BTreeMap<String, String>> {
    if let Some(Limit::Bounded(0)) = max_memory_mb {
        return Err(validation_err(
            "maxMemoryMb must be a positive integer or \"unlimited\"",
        ));
    }
    if ini.len() > MAX_INI_ENTRIES {
        return Err(validation_err(format!(
            "at most {MAX_INI_ENTRIES} php.ini directives may be set"
        )));
    }
    let mut errors: Vec<String> = Vec::new();
    let mut out = BTreeMap::new();
    const GIB: u64 = 1024 * 1024 * 1024;
    for (name, raw) in ini {
        let shown: String = name.chars().take(64).collect();
        if FORBIDDEN_PHP_DIRECTIVES.contains(&name.as_str())
            || name.starts_with("cgi.")
            || name.starts_with("fastcgi.")
        {
            errors.push(format!(
                "{shown} is managed by the server and cannot be set per site"
            ));
            continue;
        }
        if php_ini_scope(name).is_none() {
            errors.push(format!("{shown} is not an allowed directive"));
            continue;
        }
        // Without a character set of its own PHP names none, and the browser takes the page's.
        let may_be_empty = name == "default_charset";
        if (raw.is_empty() && !may_be_empty) || raw.len() > 256 || has_ascii_control(raw) {
            errors.push(format!("{name} needs a valid value"));
            continue;
        }
        let trimmed = raw.trim();
        let val = match name.as_str() {
            "memory_limit" => {
                let bytes = parse_ini_size(trimmed);
                match bytes {
                    Some(b) if (16 * 1024 * 1024..=64 * GIB).contains(&b) => {
                        let within_cap = match max_memory_mb {
                            Some(Limit::Bounded(mb)) => b <= mb.saturating_mul(1024 * 1024),
                            _ => true,
                        };
                        if within_cap {
                            Some(canonical_ini_size(trimmed))
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            }
            "upload_max_filesize" | "post_max_size" => normalize_ini_size(trimmed, 1024, 64 * GIB),
            "max_execution_time" => normalize_ini_int(trimmed, 1, 86_400),
            "max_input_time" => normalize_ini_int(trimmed, -1, 86_400),
            "max_input_vars" => normalize_ini_int(trimmed, 1, 100_000),
            "max_input_nesting_level" => normalize_ini_int(trimmed, 1, 1024),
            "max_file_uploads" => normalize_ini_int(trimmed, 1, 1000),
            "default_socket_timeout" => normalize_ini_int(trimmed, 1, 3600),
            "display_errors"
            | "display_startup_errors"
            | "log_errors"
            | "html_errors"
            | "short_open_tag"
            | "zlib.output_compression"
            | "session.cookie_secure"
            | "session.cookie_httponly"
            | "session.use_strict_mode"
            | "session.use_only_cookies"
            | "allow_url_fopen"
            | "file_uploads" => normalize_ini_bool(trimmed),
            "error_reporting" => normalize_error_level(trimmed),
            "date.timezone" => {
                static TZ_RE: OnceLock<Regex> = OnceLock::new();
                if TZ_RE
                    .get_or_init(|| {
                        Regex::new(r"^[A-Za-z][A-Za-z0-9_+-]*(?:/[A-Za-z0-9_+-]+){0,2}$").unwrap()
                    })
                    .is_match(trimmed)
                {
                    Some(trimmed.to_string())
                } else {
                    None
                }
            }
            "output_buffering" => normalize_ini_bool(trimmed)
                .or_else(|| normalize_ini_int(trimmed, 0, 16 * 1024 * 1024)),
            "default_charset" => {
                static CS_RE: OnceLock<Regex> = OnceLock::new();
                if CS_RE
                    .get_or_init(|| Regex::new(r"^(?:[A-Za-z0-9][A-Za-z0-9_.:-]{0,31})?$").unwrap())
                    .is_match(trimmed)
                {
                    Some(trimmed.to_string())
                } else {
                    None
                }
            }
            "session.gc_maxlifetime" => normalize_ini_int(trimmed, 1, 2_592_000),
            "session.cookie_lifetime" => normalize_ini_int(trimmed, 0, 31_536_000),
            "session.cookie_samesite" => match trimmed.to_ascii_lowercase().as_str() {
                "strict" => Some("Strict".to_string()),
                "lax" => Some("Lax".to_string()),
                "none" => Some("None".to_string()),
                _ => None,
            },
            _ => None,
        };
        match val {
            Some(v) => {
                out.insert(name.clone(), v);
            }
            None => errors.push(format!("{name}: invalid value")),
        }
    }
    if let (Some(u), Some(p)) = (
        out.get("upload_max_filesize")
            .and_then(|v| parse_ini_size(v)),
        out.get("post_max_size").and_then(|v| parse_ini_size(v)),
    ) && u > p
    {
        errors.push("upload_max_filesize must not exceed post_max_size".to_string());
    }
    if !errors.is_empty() {
        return Err(validation_err(format!(
            "invalid php.ini settings: {}",
            errors.join("; ")
        )));
    }
    Ok(out)
}

/// Refuses a site's own upload size above the server's largest upload, which nginx enforces.
pub fn assert_upload_sizes(ini: &BTreeMap<String, String>, limit_mb: u64) -> Result<()> {
    for key in UPLOAD_SIZE_DIRECTIVES {
        if let Some(value) = ini.get(key)
            && parse_ini_size(value).is_some_and(|bytes| bytes > limit_mb * BYTES_PER_MB)
        {
            return Err(validation_err(format!(
                "{key} {value} is above this server's upload limit of {limit_mb} MiB"
            ))
            .on_field(key));
        }
    }
    Ok(())
}

/// The upload sizes PHP runs a site with: its own where lower, else the server's largest upload.
pub fn limit_upload_sizes(ini: &mut BTreeMap<String, String>, limit_mb: u64) {
    let mut most = (limit_mb * BYTES_PER_MB, format!("{limit_mb}M"));
    for key in UPLOAD_SIZE_DIRECTIVES {
        let own = ini.get(key).and_then(|v| Some((parse_ini_size(v)?, v)));
        if let Some((bytes, value)) = own
            && bytes < most.0
        {
            most = (bytes, value.clone());
        }
        ini.insert(key.to_owned(), most.1.clone());
    }
}

pub fn validate_fpm(fpm: &FpmSettings, php_workers_cap: Limit) -> Result<FpmSettings> {
    if let Limit::Bounded(0) = php_workers_cap {
        return Err(validation_err("plan phpWorkers cap is invalid"));
    }
    let mut errors = Vec::new();
    if fpm.max_children < 1 || fpm.max_children > FPM_MAX_CHILDREN {
        errors.push(format!(
            "maxChildren must be an integer between 1 and {FPM_MAX_CHILDREN}"
        ));
    }
    if fpm.start_servers > FPM_MAX_CHILDREN {
        errors.push(format!(
            "startServers must be an integer between 0 and {FPM_MAX_CHILDREN}"
        ));
    }
    if fpm.min_spare_servers > FPM_MAX_CHILDREN {
        errors.push(format!(
            "minSpareServers must be an integer between 0 and {FPM_MAX_CHILDREN}"
        ));
    }
    if fpm.max_spare_servers > FPM_MAX_CHILDREN {
        errors.push(format!(
            "maxSpareServers must be an integer between 0 and {FPM_MAX_CHILDREN}"
        ));
    }
    if fpm.max_requests > 10_000_000 {
        errors.push("maxRequests must be an integer between 0 and 10000000".to_string());
    }
    if fpm.process_idle_timeout_sec > 86_400 {
        errors.push("processIdleTimeoutSec must be an integer between 0 and 86400".to_string());
    }
    if errors.is_empty() {
        if fpm.mode == FpmMode::Dynamic {
            if fpm.min_spare_servers < 1 {
                errors.push("dynamic: minSpareServers must be at least 1".to_string());
            }
            if fpm.min_spare_servers > fpm.start_servers {
                errors.push("dynamic: minSpareServers must not exceed startServers".to_string());
            }
            if fpm.start_servers > fpm.max_spare_servers {
                errors.push("dynamic: startServers must not exceed maxSpareServers".to_string());
            }
            if fpm.max_spare_servers > fpm.max_children {
                errors.push("dynamic: maxSpareServers must not exceed maxChildren".to_string());
            }
        }
        if fpm.mode == FpmMode::Ondemand && fpm.process_idle_timeout_sec == 0 {
            errors.push("ondemand: processIdleTimeoutSec must be greater than 0".to_string());
        }
    }
    if !errors.is_empty() {
        return Err(validation_err(format!(
            "invalid PHP-FPM pool: {}",
            errors.join("; ")
        )));
    }
    if let Limit::Bounded(cap) = php_workers_cap
        && (fpm.max_children as u64) > cap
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

// ---- Server workers & web directives ------------------------------------------------------------

pub fn validate_nginx_workers(n: &NginxWorkers) -> Result<NginxWorkers> {
    let mut errors = Vec::new();
    match &n.worker_processes {
        WorkerProcesses::Auto(s) if s == "auto" => {}
        WorkerProcesses::Count(c) if (1..=NGINX_WORKER_PROCESSES_MAX).contains(c) => {}
        _ => errors.push(format!(
            "workerProcesses must be \"auto\" or an integer between 1 and {NGINX_WORKER_PROCESSES_MAX}"
        )),
    }
    if n.worker_connections < 64 || n.worker_connections > NOFILE_MAX {
        errors.push(format!(
            "workerConnections must be an integer between 64 and {NOFILE_MAX}"
        ));
    }
    if n.worker_rlimit_nofile < 1 || n.worker_rlimit_nofile > NOFILE_MAX {
        errors.push(format!(
            "workerRlimitNofile must be an integer between 1 and {NOFILE_MAX}"
        ));
    } else if n.worker_rlimit_nofile < n.worker_connections.saturating_mul(2) {
        errors.push(
            "workerRlimitNofile must be at least twice workerConnections (client + upstream descriptor per request)".to_string(),
        );
    }
    if n.keepalive_timeout_sec > 3600 {
        errors.push("keepaliveTimeoutSec must be an integer between 0 and 3600".to_string());
    }
    if !errors.is_empty() {
        return Err(validation_err(format!(
            "invalid nginx workers: {}",
            errors.join("; ")
        )));
    }
    Ok(n.clone())
}

pub fn validate_apache_workers(a: &ApacheWorkers) -> Result<ApacheWorkers> {
    let mut errors = Vec::new();
    for (name, val, min, max) in [
        ("startServers", a.start_servers, 1, APACHE_SERVER_LIMIT_MAX),
        (
            "minSpareServers",
            a.min_spare_servers,
            1,
            APACHE_SERVER_LIMIT_MAX,
        ),
        (
            "maxSpareServers",
            a.max_spare_servers,
            1,
            APACHE_SERVER_LIMIT_MAX,
        ),
        (
            "maxRequestWorkers",
            a.max_request_workers,
            1,
            APACHE_SERVER_LIMIT_MAX,
        ),
        (
            "maxConnectionsPerChild",
            a.max_connections_per_child,
            0,
            100_000_000,
        ),
        ("serverLimit", a.server_limit, 1, APACHE_SERVER_LIMIT_MAX),
    ] {
        if val < min || val > max {
            errors.push(format!("{name} must be an integer between {min} and {max}"));
        }
    }
    if errors.is_empty() {
        if a.min_spare_servers >= a.max_spare_servers {
            errors.push("minSpareServers must be below maxSpareServers".to_string());
        }
        if a.start_servers < a.min_spare_servers || a.start_servers > a.max_spare_servers {
            errors.push(
                "startServers must be between minSpareServers and maxSpareServers".to_string(),
            );
        }
        if a.max_spare_servers > a.max_request_workers {
            errors.push("maxSpareServers must not exceed maxRequestWorkers".to_string());
        }
        if a.start_servers > a.max_request_workers {
            errors.push("startServers must not exceed maxRequestWorkers".to_string());
        }
        if a.server_limit < a.max_request_workers {
            errors.push("serverLimit must be at least maxRequestWorkers".to_string());
        }
    }
    if !errors.is_empty() {
        return Err(validation_err(format!(
            "invalid Apache workers: {}",
            errors.join("; ")
        )));
    }
    Ok(a.clone())
}

pub fn validate_domain_index_files(raw: &[String]) -> Result<Vec<String>> {
    let safe = |name: &String| {
        let b = name.as_bytes();
        !b.is_empty()
            && b.len() <= 64
            && b[0].is_ascii_alphanumeric()
            && b.iter()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
            && !name.contains("..")
            && !name.eq_ignore_ascii_case("disabled")
    };
    let mut seen = BTreeSet::new();
    if raw.is_empty() || raw.len() > 16 || !raw.iter().all(|n| safe(n) && seen.insert(n)) {
        return Err(validation_err(
            "index files must be 1 through 16 unique safe basenames, each at most 64 ASCII characters",
        )
        .on_field("indexFiles"));
    }
    Ok(raw.to_vec())
}

pub fn validate_server_web_settings(w: &ServerWebSettings) -> Result<ServerWebSettings> {
    if !(1..=3600).contains(&w.timeout_sec) {
        return Err(validation_err(
            "timeoutSec must be an integer from 1 to 3600",
        ));
    }
    if !(1..=MAX_UPLOAD_MB).contains(&w.client_max_body_mb) {
        return Err(validation_err(
            "clientMaxBodyMb must be an integer from 1 to 10240",
        ));
    }
    if w.tls_protocols.is_empty() {
        return Err(validation_err(
            "tlsProtocols must be distinct values from TLSv1.2 and TLSv1.3",
        ));
    }
    let mut seen_proto = BTreeSet::new();
    for &p in &w.tls_protocols {
        if !seen_proto.insert(p.as_str()) {
            return Err(validation_err(
                "tlsProtocols must be distinct values from TLSv1.2 and TLSv1.3",
            ));
        }
    }
    static CIPHER_RE: OnceLock<Regex> = OnceLock::new();
    if !CIPHER_RE
        .get_or_init(|| Regex::new(r"^[A-Za-z0-9:+!@=_-]{1,1024}$").unwrap())
        .is_match(&w.tls_ciphers)
    {
        return Err(validation_err("tlsCiphers must be an OpenSSL cipher list"));
    }
    if !(1..=9).contains(&w.gzip.level) {
        return Err(validation_err("gzip.level must be an integer from 1 to 9"));
    }
    let directory_index = validate_domain_index_files(&w.directory_index)?;
    if let Some(m) = w.rlimit_mem_mb
        && !(1..=1_048_576).contains(&m)
    {
        return Err(validation_err(
            "rlimitMemMb must be an integer from 1 to 1048576",
        ));
    }
    if let Some(c) = w.rlimit_cpu_sec
        && !(1..=86_400).contains(&c)
    {
        return Err(validation_err(
            "rlimitCpuSec must be an integer from 1 to 86400",
        ));
    }
    for text in [
        &w.includes.apache_pre_main,
        &w.includes.apache_pre_vhost,
        &w.includes.apache_post_vhost,
        &w.includes.nginx_http,
    ] {
        if text.chars().count() > 65_536 || text.contains('\0') {
            return Err(validation_err(
                "includes must be text of at most 65536 characters",
            ));
        }
    }
    let mut ordered_protos = Vec::new();
    if w.tls_protocols.contains(&TlsProtocol::TlsV1_2) {
        ordered_protos.push(TlsProtocol::TlsV1_2);
    }
    if w.tls_protocols.contains(&TlsProtocol::TlsV1_3) {
        ordered_protos.push(TlsProtocol::TlsV1_3);
    }
    let mut out = w.clone();
    out.tls_protocols = ordered_protos;
    out.directory_index = directory_index;
    Ok(out)
}

pub fn assert_web_directives(s: &ServerSettings) -> Result<ServerWebSettings> {
    match &s.web {
        None => Ok(ServerWebSettings::default()),
        Some(w) => validate_server_web_settings(w),
    }
}

pub fn include_lines(label: &str, text: &str) -> Vec<String> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim_end_matches('\n');
    let mut out = vec![format!("# Include Editor: {label}")];
    out.extend(trimmed.split('\n').map(|s| s.to_string()));
    out.push(String::new());
    out
}

pub fn assert_backend_port(s: &ServerSettings) -> Result<u16> {
    let p = s.backend_port;
    if p < 1024 {
        return Err(invalid(
            "backendPort",
            &p.to_string(),
            "must be within 1024..65535",
        ));
    }
    if p == s.panel_port
        || p == s.ssh_port
        || MANAGEMENT_PUBLIC_PORTS.contains(&p)
        || MANAGEMENT_BACKEND_PORTS.contains(&p)
    {
        return Err(invalid(
            "backendPort",
            &p.to_string(),
            "collides with a management or SSH port",
        ));
    }
    Ok(p)
}

pub fn assert_proxy_options(opts: &ProxyOptions) -> Result<ProxyOptions> {
    let refuse = |message: String| Err(validation_err(message).on_field("proxy"));
    if let HostHeaderMode::Other(word) = &opts.host_header {
        return refuse(format!(
            "the host header of a proxy is \"client\" or \"upstream\", not \"{word}\""
        ));
    }
    if opts.headers.len() > 32 {
        return refuse("proxy options allow at most 32 headers".to_owned());
    }
    static HEADER_NAME_RE: OnceLock<Regex> = OnceLock::new();
    let hre = HEADER_NAME_RE.get_or_init(|| Regex::new(r"^[A-Za-z][A-Za-z0-9-]{0,63}$").unwrap());
    const FORBIDDEN_PROXY_HEADERS: &[&str] = &[
        "host",
        "x-real-ip",
        "x-forwarded-for",
        "forwarded",
        "x-forwarded-proto",
        "x-forwarded-host",
        "x-forwarded-port",
        "proxy",
        "upgrade",
        "connection",
        "content-length",
        "transfer-encoding",
    ];
    for h in &opts.headers {
        if !hre.is_match(&h.name) {
            return refuse(format!("invalid proxy header name: {}", h.name));
        }
        if FORBIDDEN_PROXY_HEADERS.contains(&h.name.to_ascii_lowercase().as_str()) {
            return refuse(format!("proxy header {} is reserved", h.name));
        }
        assert_line("proxy header value", &h.value, 512).map_err(|e| e.on_field("proxy"))?;
        if h.value.contains('$') {
            return refuse("proxy header value must not contain \"$\"".to_owned());
        }
    }
    Ok(opts.clone())
}

/// Text inside a page nginx returns from its configuration: no markup and no nginx variable.
pub fn page_text_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' | '<' | '>' | '"' | '\'' | '$' | '\\' => {
                out.push_str(&format!("&#{};", c as u32));
            }
            _ => out.push(c),
        }
    }
    out
}

/// The options of one site, in the form its configuration is written from.
pub fn assert_site_options(site: &SiteOptions) -> Result<SiteOptions> {
    static NAME_RE: OnceLock<Regex> = OnceLock::new();
    static RUN_DIR_RE: OnceLock<Regex> = OnceLock::new();
    static DENY_DIR_RE: OnceLock<Regex> = OnceLock::new();
    static EXT_RE: OnceLock<Regex> = OnceLock::new();
    let name_re = NAME_RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_-]{1,32}$").unwrap());
    let run_re = RUN_DIR_RE.get_or_init(|| {
        Regex::new(r"^[A-Za-z0-9_-][A-Za-z0-9._~-]*(?:/[A-Za-z0-9_-][A-Za-z0-9._~-]*)*$").unwrap()
    });
    let deny_re = DENY_DIR_RE.get_or_init(|| {
        Regex::new(r"^/(?:[A-Za-z0-9_-][A-Za-z0-9._~-]*(?:/[A-Za-z0-9_-][A-Za-z0-9._~-]*)*)?$")
            .unwrap()
    });
    let ext_re = EXT_RE.get_or_init(|| Regex::new(r"^[a-z0-9]{1,16}$").unwrap());

    if let Some(rd) = &site.run_directory
        && (rd.len() > 128 || !run_re.is_match(rd))
    {
        return Err(
            validation_err("the run directory is a subfolder of the document root")
                .on_field("runDirectory"),
        );
    }
    let mut out = site.clone();
    if let Some(rules) = &mut out.deny_rules {
        let refuse = |message: String| Err(validation_err(message).on_field("denyRules"));
        if rules.is_empty() || rules.len() > SITE_DENY_RULES_MAX {
            return refuse(format!(
                "a site keeps 1 to {SITE_DENY_RULES_MAX} deny rules"
            ));
        }
        let mut names = BTreeSet::new();
        for r in rules {
            let name = preview_str(&r.name);
            if !name_re.is_match(&r.name) {
                return refuse(format!(
                    "the deny rule name \"{name}\" is not valid: use up to 32 letters, digits, \"-\" and \"_\""
                ));
            }
            if !names.insert(r.name.clone()) {
                return refuse(format!("two deny rules have the name \"{name}\""));
            }
            if r.directory.len() > 256 || !deny_re.is_match(&r.directory) {
                return refuse(format!(
                    "the directory of the deny rule \"{name}\" is a site path such as /uploads, without \"/\" at its end"
                ));
            }
            if r.extensions.is_empty() || r.extensions.len() > 16 {
                return refuse(format!("the deny rule \"{name}\" lists 1 to 16 extensions"));
            }
            let mut seen = BTreeSet::new();
            for e in &mut r.extensions {
                e.make_ascii_lowercase();
                if !ext_re.is_match(e) {
                    return refuse(format!(
                        "an extension of the deny rule \"{name}\" is 1 to 16 letters and digits"
                    ));
                }
            }
            r.extensions.retain(|e| seen.insert(e.clone()));
        }
    }
    if let Some(msg) = &site.stopped_message {
        let refuse = |message: String| Err(validation_err(message).on_field("stoppedMessage"));
        if msg.trim().is_empty()
            || msg.chars().count() > SITE_STOPPED_MESSAGE_MAX
            || has_control(msg)
        {
            return refuse(format!(
                "the stopped page message is one line of up to {SITE_STOPPED_MESSAGE_MAX} characters"
            ));
        }
        if page_text_escape(msg).len() > SITE_STOPPED_TEXT_MAX_BYTES {
            return refuse(
                "the stopped page message is too long for its symbols; shorten it or use fewer of & < > \" ' $ \\ and emoji"
                    .to_owned(),
            );
        }
    }
    if let Some(t) = &site.traffic {
        let refuse = |message: String| Err(validation_err(message).on_field("traffic"));
        for (what, value, max) in [
            ("siteConnections", t.site_connections, NGINX_CONNECTIONS_MAX),
            ("ipConnections", t.ip_connections, NGINX_CONNECTIONS_MAX),
            ("rateKbPerConnection", t.rate_kb_per_connection, 10_485_760),
        ] {
            if value.is_some_and(|v| !(1..=max).contains(&v)) {
                return refuse(format!("{what} is a number from 1 to {max}"));
            }
        }
        if t == &SiteTraffic::default() {
            return refuse("set at least one limit, or remove traffic control".to_owned());
        }
    }
    if let Some(r) = &site.expiry_reminder {
        xpanel_core::validation::assert_email(&r.address, "expiry reminder address")
            .map_err(|e| e.on_field("expiryReminder"))?;
        if !(1..=365).contains(&r.days) {
            return Err(validation_err(
                "the expiry reminder is sent 1 to 365 days before the expiry",
            )
            .on_field("expiryReminder"));
        }
    }
    Ok(out)
}

pub const SITE_RESPONSE_HEADERS_MAX: usize = 32;
/// The largest number nginx reads in `limit_conn`.
const NGINX_CONNECTIONS_MAX: u64 = 65_535;
pub const SITE_CACHE_BYPASS_PATHS_MAX: usize = 64;

/// Headers the web server, the connection or the page itself decides.
const RESERVED_RESPONSE_HEADERS: [&str; 18] = [
    "connection",
    "content-encoding",
    "content-length",
    "content-range",
    "content-type",
    "date",
    "host",
    "keep-alive",
    "location",
    "server",
    "set-cookie",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "vary",
    "www-authenticate",
    "x-cache-status",
];

/// The headers and cache paths a site saves: nginx writes each value between double quotes, where
/// `$` starts a variable.
pub fn assert_site_responses(site: &SiteResponses) -> Result<()> {
    let refuse = |message: String| Err(validation_err(message).on_field("customHeaders"));
    if site.custom_headers.len() > SITE_RESPONSE_HEADERS_MAX {
        return refuse(format!(
            "at most {SITE_RESPONSE_HEADERS_MAX} custom headers are allowed"
        ));
    }
    let mut names = BTreeSet::new();
    for (name, value) in &site.custom_headers {
        let shown = preview_str(name);
        let lower = name.to_ascii_lowercase();
        let known = name.len() <= 64
            && name.starts_with(|c: char| c.is_ascii_alphanumeric())
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if !known || RESERVED_RESPONSE_HEADERS.contains(&lower.as_str()) {
            return refuse(format!("invalid or reserved HTTP header name \"{shown}\""));
        }
        if !names.insert(lower) {
            return refuse(format!("the header \"{shown}\" is set twice"));
        }
        if value.is_empty()
            || value.len() > 1024
            || has_control(value)
            || value.contains(['"', '\\', '$'])
        {
            return refuse(format!(
                "the value of the header \"{shown}\" is one line of up to 1024 bytes without \", \\ and $"
            ));
        }
    }
    let refuse = |message: String| Err(validation_err(message).on_field("cacheBypassPaths"));
    if site.cache_bypass_paths.len() > SITE_CACHE_BYPASS_PATHS_MAX {
        return refuse(format!(
            "at most {SITE_CACHE_BYPASS_PATHS_MAX} cache bypass paths are allowed"
        ));
    }
    for path in &site.cache_bypass_paths {
        if !path.starts_with('/')
            || path.len() > 256
            || has_control(path)
            || path.contains(|c: char| c.is_whitespace() || "\"'\\;$".contains(c))
        {
            return refuse(format!(
                "the cache path \"{}\" starts with / and has up to 256 bytes without spaces, quotes, ;, \\ and $",
                preview_str(path)
            ));
        }
    }
    Ok(())
}

pub fn assert_domain_belongs(account: &xpanel_core::Account, d: &Domain) -> Result<()> {
    assert_domain_name(&d.name, "domain")?;
    if d.account_id != account.id {
        return Err(invalid(
            "domain",
            &d.name,
            &format!("does not belong to account {}", account.username),
        ));
    }
    for root in std::iter::once(&d.doc_root).chain(&d.wildcard_doc_root) {
        if validate_doc_root(&account.home, root)? != *root {
            return Err(invalid(
                "document root",
                root,
                "must be the absolute path inside the home",
            ));
        }
    }
    assert_php_version_loose(&d.php.version)?;
    if let Some(redirect) = &d.redirect {
        assert_site_redirect(redirect)?;
    }
    if let Some(cid) = &d.certificate_id {
        assert_id(cid, "certificate id")?;
    }
    Ok(())
}

pub fn to_systemd_io_device(d: &str) -> Result<String> {
    static MM_RE: OnceLock<Regex> = OnceLock::new();
    if let Some(caps) = MM_RE
        .get_or_init(|| Regex::new(r"^([0-9]{1,4}):([0-9]{1,7})$").unwrap())
        .captures(d)
    {
        let maj: u32 = caps[1].parse().unwrap_or(0);
        let min: u32 = caps[2].parse().unwrap_or(0);
        return Ok(format!("/dev/block/{maj}:{min}"));
    }
    if d.starts_with("/dev/") && d.len() > 5 && d.len() <= 255 {
        let segs_ok = d[1..].split('/').all(|s| {
            !s.is_empty()
                && s != "."
                && s != ".."
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_+.:-".contains(&b))
        });
        if segs_ok {
            return Ok(d.to_string());
        }
    }
    Err(validation_err(
        "io device must be a /dev path or major:minor",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outbound_addresses_exclude_every_reserved_network() {
        for net in xpanel_core::validation::networks_not_public() {
            assert!(!is_public_address(&net.network()), "{net}");
        }
        for address in [
            "192.0.0.8",
            "192.88.99.17",
            "2001:1::1",
            "100::a",
            "5f00::1",
            "::ffff:8.8.8.8",
        ] {
            assert!(!is_public_address(&address.parse().unwrap()), "{address}");
        }
    }

    #[test]
    fn a_site_may_send_its_pages_without_a_character_set() {
        let ini = |key: &str| BTreeMap::from([(key.to_owned(), String::new())]);
        let clean = sanitize_php_ini(&ini("default_charset"), None).unwrap();
        assert_eq!(clean["default_charset"], "");
        assert_eq!(
            ini_value("", "PHP setting default_charset").unwrap(),
            "\"\""
        );
        assert!(sanitize_php_ini(&ini("date.timezone"), None).is_err());
    }

    #[test]
    fn a_punycode_label_may_hold_a_hyphen() {
        for name in [
            "xn----1mc0a4ab5cuyy.test",
            "xn-----dtdec5ccg8d1drl8bzb.test",
            "xn--bcher-laden-thb.test",
            "xn--bcher-kva.test",
        ] {
            assert!(is_domain_name(name), "{name}");
        }
        for bad in ["xn--shop-", "xn--99999", "-shop", "shop-"] {
            assert!(!is_domain_name(&format!("{bad}.test")), "{bad}");
        }
    }

    #[test]
    fn a_site_uploads_within_the_servers_limit_and_never_a_file_above_its_request() {
        let sized = |own: &[(&str, &str)]| {
            let mut ini: BTreeMap<String, String> = own
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            limit_upload_sizes(&mut ini, 128);
            assert!(sanitize_php_ini(&ini, None).is_ok(), "{ini:?}");
            (
                ini["upload_max_filesize"].clone(),
                ini["post_max_size"].clone(),
            )
        };
        let pair = |upload: &str, post: &str| (upload.to_owned(), post.to_owned());
        assert_eq!(sized(&[]), pair("128M", "128M"));
        assert_eq!(
            sized(&[("upload_max_filesize", "32M")]),
            pair("32M", "128M")
        );
        assert_eq!(sized(&[("post_max_size", "16m")]), pair("16m", "16m"));
        assert_eq!(
            sized(&[("upload_max_filesize", "1G"), ("post_max_size", "2G")]),
            pair("128M", "128M")
        );

        let own = |v: &str| BTreeMap::from([("upload_max_filesize".to_owned(), v.to_owned())]);
        assert!(assert_upload_sizes(&own("128M"), 128).is_ok());
        let refused = assert_upload_sizes(&own("129M"), 128).unwrap_err();
        assert_eq!(
            refused.message,
            "upload_max_filesize 129M is above this server's upload limit of 128 MiB"
        );
        assert_eq!(refused.detail["field"], "upload_max_filesize");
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
        assert!(assert_mariadb_user_name("xpsso-1-ab").is_err());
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
        // The statements take a name as it is written, with no trimming.
        assert!(crate::db::assert_database_name(" wordpress").is_err());
        assert!(crate::db::assert_db_user("wp ").is_err());
        assert_eq!(
            crate::db::assert_db_user("event_scheduler").unwrap(),
            "event_scheduler"
        );
    }

    #[test]
    fn a_php_version_is_marked_by_where_it_stands_upstream_on_the_day() {
        for v in SUPPORTED_PHP_VERSIONS {
            assert!(php_lifecycle(v, "2026-12-21").is_some(), "{v}");
        }
        let state = |v: &str, day: &str| php_lifecycle(v, day).unwrap()["state"].clone();
        assert_eq!(state("5.6", "2026-12-21"), "end-of-life");
        assert_eq!(state("8.1", "2026-12-21"), "end-of-life");
        assert_eq!(state("8.2", "2026-12-21"), "security-only");
        assert_eq!(state("8.2", "2027-01-01"), "end-of-life");
        assert_eq!(state("8.4", "2026-12-31"), "active");
        assert_eq!(state("8.4", "2027-01-01"), "security-only");
        assert_eq!(state("8.6", "2026-12-21"), "active");
        assert_eq!(
            php_lifecycle("8.3", "2026-12-21").unwrap()["securityUntil"],
            "2027-12-31"
        );
        assert!(php_lifecycle("9.0", "2026-12-21").is_none());
        let listed = php_versions_with_lifecycle("2026-12-21");
        assert_eq!(listed.len(), SUPPORTED_PHP_VERSIONS.len());
        assert_eq!(listed[0]["version"], "5.4");
        assert_eq!(listed[0]["lifecycle"]["state"], "end-of-life");
    }

    #[test]
    fn a_missing_php_version_runs_on_the_nearest_one_above_then_below() {
        let installed = ["7.4", "8.1", "8.3"];
        let on = |wanted: &str| nearest_php_version(wanted, installed);
        assert_eq!(on("8.1"), Some("8.1"));
        assert_eq!(on("5.6"), Some("7.4"));
        assert_eq!(on("8.0"), Some("8.1"));
        assert_eq!(on("8.2"), Some("8.3"));
        assert_eq!(on("8.6"), Some("8.3"));
        // ordered by number, not as text
        assert_eq!(nearest_php_version("8.9", ["8.10", "8.2"]), Some("8.10"));
        assert_eq!(nearest_php_version("8.3", []), None);
        assert_eq!(nearest_php_version("latest", installed), None);
    }

    #[test]
    fn the_version_built_from_source_serves_only_what_asks_for_it_or_for_an_older_one() {
        let on = |wanted: &str| nearest_php_version(wanted, ["5.4", "5.6", "8.3"]);
        assert_eq!(on("5.4"), Some("5.4"));
        assert_eq!(on("5.3"), Some("5.4"));
        assert_eq!(on("5.2"), Some("5.4"));
        assert_eq!(on("5.5"), Some("5.6"));
        assert_eq!(on("8.4"), Some("8.3"));
        // Not even where nothing else is installed.
        assert_eq!(nearest_php_version("5.6", ["5.4"]), None);
        assert_eq!(nearest_php_version("8.3", ["5.4"]), None);
        assert_eq!(nearest_php_version("5.3", ["5.6", "8.3"]), Some("5.6"));

        // A server installs it for a site that asks for it or for an older one, and for no other.
        let other =
            |wanted: &str, here: &'static [&str]| php_other_choice(wanted, here.iter().copied());
        assert_eq!(other("5.3", &["8.3", "5.4", "5.6"]), Some("5.6"));
        assert_eq!(other("5.4", &["5.4", "7.4", "8.3"]), Some("7.4"));
        assert_eq!(other("5.5", &["5.4", "5.6"]), None);
        assert_eq!(other("5.4", &["5.6"]), None);
        assert_eq!(other("5.4", &["5.4"]), None);
    }

    #[test]
    fn every_reason_a_php_setting_is_refused_for_has_arabic() {
        let arabic = xpanel_core::i18n::translator(xpanel_core::i18n::Locale::Ar);
        for (ini, reason) in [
            (
                vec![("extension_dir", "/opt/alt")],
                "يدير الخادم الإعداد extension_dir ولا يمكن ضبطه لكل موقع",
            ),
            (vec![("other", "1")], "الإعداد other غير مسموح به"),
            (
                vec![("memory_limit", "")],
                "يحتاج الإعداد memory_limit إلى قيمة صالحة",
            ),
            (
                vec![("max_input_vars", "many"), ("other", "1")],
                "قيمة الإعداد max_input_vars غير صالحة؛ الإعداد other غير مسموح به",
            ),
            (
                vec![("upload_max_filesize", "64M"), ("post_max_size", "8M")],
                "يجب ألا يتجاوز upload_max_filesize قيمة post_max_size",
            ),
        ] {
            let map = ini
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            let refused = sanitize_php_ini(&map, None).unwrap_err().message;
            assert_eq!(
                arabic.translation(&refused).as_deref(),
                Some(format!("إعدادات php.ini غير صالحة: {reason}").as_str())
            );
        }
    }

    #[test]
    fn the_panel_tools_and_lsphp_ranges_are_known_versions() {
        for v in PANEL_TOOL_PHP_VERSIONS.iter().chain(LSPHP_VERSIONS) {
            assert!(is_php_version(v), "{v}");
        }
    }
}
