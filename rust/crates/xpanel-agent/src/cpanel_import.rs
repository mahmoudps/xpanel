//! cPanel account import. Reads a cPanel full backup (`cpmove-<user>.tar.gz` or
//! `backup-<date>_<user>.tar.gz`) by its publicly documented layout in one streaming pass and
//! turns it into a reviewable plan. Nothing from the archive is executed and no password is kept.
//!
//! Inspect reads the archive and writes nothing. Restore reads it again into a root-owned staging
//! folder outside `/var/lib/xpanel` and `/run/xpanel` (accounts cannot traverse those): the home
//! becomes a sanitized tar that the account user extracts into its own home, and each SQL dump is
//! loaded by a MariaDB user confined to its one database.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tar::EntryType;
use xpanel_core::{ErrorCode, Result, file_names as names};
use xpanel_lifecycle::inplace::model::{Feature, Limit};
use xpanel_lifecycle::safe_path;
use xpanel_os::service_password;
use xpanel_os::validate as v;

use crate::error::xpanel_err;
use crate::executor::{HostAction, LinuxHostExecutor, command_failed};
use crate::ports::{AccountRecord, DatabaseRecord};

mod aapanel;
mod applications;
pub(crate) mod beside;
pub mod check;
mod cleanup;
pub(crate) mod cloudpanel;
mod cyberpanel;
mod db_names;
mod directadmin;
mod filters;
mod formats;
pub(crate) mod generic;
mod hestia;
pub(crate) mod home_list;
pub(crate) mod host_lines;
mod inbox;
pub mod live;
pub(crate) mod mail_route;
mod mail_store;
mod mailing_lists;
pub(crate) mod php_directives;
mod php_handlers;
mod plesk;
pub(crate) mod proof;
mod recorded;
mod server_facts;
pub(crate) mod source_php;
mod tar_links;
pub(crate) mod virtualmin;
mod web_config;
pub(crate) mod webmail;

pub use db_names::ServerNames;
pub(crate) use formats::{Rehomed, rehome_file, rewrite_file};

/// Root-owned parent of the per-import staging folders; 0711 so an account reaches only its own.
pub const IMPORT_STAGING_DIR: &str = "/var/lib/xpanel-import-staging";
/// Far above a real account: they stop an archive that never ends. What an account may really
/// take is the free space of this server, checked before each copy of it.
pub const MAX_ENTRIES: u64 = 10_000_000;
pub const MAX_TOTAL_BYTES: u64 = 1 << 40;
/// Kept free on a disk an account is copied to: a full disk stops the sites already here.
const DISK_RESERVE: u64 = 1 << 30;
const META_CAP: u64 = 4 * 1024 * 1024;
/// All settings, zones, keys and certificates of one source, which the review holds together.
const TEXTS_CAP: u64 = 256 * 1024 * 1024;
/// Code of a site is read whole for its opening tags; no real file of code comes near this.
const SITE_CODE_CAP: u64 = 64 * 1024 * 1024;
/// The longest statement MariaDB takes (`max_allowed_packet`).
const STATEMENT_CAP: u64 = 1 << 30;
/// How often the room on the disk is looked at while a dump is written.
const ROOM_STEP: u64 = 64 * 1024 * 1024;
const GRANTS_CAP: u64 = 32 * 1024 * 1024;
const PEM_CAP: u64 = 256 * 1024;
const HTACCESS_CAP: u64 = 64 * 1024;
/// The `.user.ini` files held to be written once with the PHP settings their folder carries.
const USER_INI_HELD_CAP: u64 = 16 * 1024 * 1024;
/// The files one notice about `.htaccess` PHP lines names.
const PHP_NAMED: usize = 40;
const LEECH_CONF_CAP: u64 = 4 * 1024;
const QUOTA_CAP: u64 = 4096;
/// An autoresponder message with its headers; the message itself may be 64 KiB here.
const RESPONDER_CAP: u64 = 96 * 1024;
const MAX_RESPONDER_FILES: usize = 2000;
const MAX_WARNINGS: usize = 1000;
const MAX_CRON_JOBS: usize = 200;
const LEECH_MAX_FOLDERS: usize = 100;
const MB: u64 = 1024 * 1024;

/// Top-level pkgacct items that carry nothing an xPanel account uses.
const IGNORED_TOP: &[&str] = &[
    "logs",
    "bandwidth",
    "bandwidth_db",
    "counters",
    "meta",
    "version",
    "pds",
    "interchange",
    "fp",
    "httpfiles",
    "locale",
    "resellerconfig",
    "resellerfeatures",
    "resellerpackages",
    "nobodyfiles",
    "mysql-timestamps",
    "sds",
    "sds2",
    "ssldomain",
    "suspended",
    "suspendinfo",
    "customizations",
    "homedir_paths",
    "pkgacct.version",
    "cpuser",
    "dnslink",
    "has_sitejet",
    "mailman",
    "webcalls",
    "ftp_shell",
    "cpbandwidth",
    "bandwidth_db.json",
    "bandwidth_db_data.json",
    "has_sslstorage",
    "packaged_in_version",
    "digestshadow",
    "autossl.json",
    "mysql_host_notes.json",
    // Addon domains are read from userdata; this list repeats them.
    "addons",
];

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_entries: u64,
    pub max_total_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_entries: MAX_ENTRIES,
            max_total_bytes: MAX_TOTAL_BYTES,
        }
    }
}

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("static regex"))
}

fn invalid(message: impl Into<String>) -> xpanel_core::XpanelError {
    xpanel_err(ErrorCode::Validation, message)
}

fn clip(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// What a notice says, with the commands or settings it speaks of as lines to copy.
struct Notice {
    text: String,
    snippet: String,
}

impl Notice {
    /// At most `max` characters of `lines`; a comment tells how many are left out.
    fn with(text: impl Into<String>, lines: &[impl AsRef<str>], max: usize) -> Self {
        let mut snippet = String::new();
        for (at, line) in lines.iter().enumerate() {
            let line = clip(line.as_ref(), max);
            if at > 0 {
                if snippet.chars().count() + line.chars().count() >= max {
                    snippet.push_str(&format!("\n# +{}", lines.len() - at));
                    break;
                }
                snippet.push('\n');
            }
            snippet.push_str(&line);
        }
        Self {
            text: text.into(),
            snippet,
        }
    }

    fn json(&self, code: &str) -> Value {
        let mut notice = json!({ "code": code, "message": names::shown(&self.text) });
        if !self.snippet.is_empty() {
            notice["snippet"] = json!(names::shown(&self.snippet));
        }
        notice
    }
}

/// The words of a notice and the lines it gives to copy.
#[cfg(test)]
fn whole(notice: &Value) -> String {
    let text = |key: &str| notice[key].as_str().unwrap_or_default();
    let whole = format!("{}\n{}", text("message"), text("snippet"));
    whole.trim_end().to_owned()
}

impl<T: Into<String>> From<T> for Notice {
    fn from(text: T) -> Self {
        Self {
            text: text.into(),
            snippet: String::new(),
        }
    }
}

/// The notice for the settings a site's PHP-FPM pool had at the source.
fn pool_notice(site: &str, settings: &[impl AsRef<str>]) -> Notice {
    let text = format!(
        "the PHP-FPM pool of {} had settings of its own, which are not imported; set here those the site needs:",
        clip(site, 100)
    );
    Notice::with(text, settings, 600)
}

/// The notice for the `commands` of tasks that were switched off at the source.
fn off_notice(commands: &[impl AsRef<str>]) -> Notice {
    Notice::with(
        "these scheduled tasks were switched off at the source; leave them paused:",
        commands,
        800,
    )
}

/// `names` with `between` them in at most `max` characters, and the number of the ones left out.
fn listed<T: AsRef<str>>(names: &[T], between: &str, max: usize) -> String {
    let mut out = String::new();
    for (at, name) in names.iter().enumerate() {
        let name = clip(name.as_ref(), max);
        if at > 0 {
            if out.chars().count() + between.len() + name.chars().count() > max {
                return format!("{out} (+{})", names.len() - at);
            }
            out.push_str(between);
        }
        out.push_str(&name);
    }
    out
}

/// A command without the words that can hold a secret: its variables, and what follows the first
/// option.
fn program_of(command: &str) -> String {
    let mut words = command
        .split_whitespace()
        .skip_while(|w| w.contains('='))
        .peekable();
    let mut out: Vec<&str> = Vec::new();
    while let Some(word) = words.next_if(|w| !w.starts_with('-') && !w.contains('=')) {
        out.push(word);
    }
    if words.peek().is_some() {
        out.push("…");
    }
    out.join(" ")
}

fn has_control(s: &str) -> bool {
    s.chars().any(char::is_control)
}

fn is_domain(name: &str) -> bool {
    v::is_domain_name(name) && name == name.to_ascii_lowercase()
}

fn is_address(a: &str) -> bool {
    v::normalize_email(a, "address").is_ok()
}

fn is_hosted_address(a: &str) -> bool {
    v::normalize_hosted_email(a, "address").is_ok()
}

fn is_local_part(l: &str) -> bool {
    v::validate_email_local_part(l).is_ok() && l == l.to_ascii_lowercase()
}

fn is_username_syntax(u: &str) -> bool {
    let b = u.as_bytes();
    !b.is_empty()
        && b.len() <= 16
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

// --- Parsers: all input is untrusted text; odd lines are skipped, never fatal -------------------

/// `cp/<user>`: KEY=VALUE lines (PLAN, DNS, DNS1.., CONTACTEMAIL, MXCHECK-<domain>, ...).
pub fn parse_cp_user_file(text: &str) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for line in text.lines() {
        let Some(eq) = line.find('=').filter(|&e| e > 0) else {
            continue;
        };
        let key = line[..eq].trim();
        let ok_key = !key.is_empty()
            && key.len() <= 300
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
        let value = &line[eq + 1..];
        if ok_key && value.len() <= 4096 && !has_control(value) {
            m.insert(key.to_owned(), value.trim().to_owned());
        }
    }
    m
}

/// Domains listed in DNS, DNS1, DNS2, ... in numeric order.
pub fn cp_domains(cp: &BTreeMap<String, String>) -> Vec<String> {
    let mut list: Vec<(i64, String)> = cp
        .iter()
        .filter_map(|(k, val)| {
            let n = k.strip_prefix("DNS")?;
            if n.is_empty() {
                Some((-1, val.to_ascii_lowercase()))
            } else {
                n.parse::<i64>().ok().map(|n| (n, val.to_ascii_lowercase()))
            }
        })
        .collect();
    list.sort_by_key(|(n, _)| *n);
    list.into_iter().map(|(_, d)| d).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Yaml {
    Str(String),
    List(Vec<String>),
    Map(Vec<(String, String)>),
}

fn yaml_unquote(s: &str) -> String {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() >= 2 && b[0] == b'\'' && b[b.len() - 1] == b'\'' {
        return s[1..s.len() - 1].replace("''", "'");
    }
    if b.len() >= 2 && b[0] == b'"' && b[b.len() - 1] == b'"' {
        return s[1..s.len() - 1]
            .replace("\\\"", "\"")
            .replace("\\\\", "\\");
    }
    s.to_owned()
}

fn yaml_kv(line: &str) -> Option<(String, &str)> {
    let t = line.trim_start();
    let (key, rest) = if let Some(q @ (b'\'' | b'"')) = t.bytes().next() {
        let end = t[1..].find(q as char)? + 1;
        (
            t[1..end].to_owned(),
            t[end + 1..].trim_start().strip_prefix(':')?,
        )
    } else {
        let at = t
            .char_indices()
            .find(|&(i, c)| c == ':' && t[i + 1..].chars().next().is_none_or(|n| n == ' '))?
            .0;
        (t[..at].trim().to_owned(), &t[at + 1..])
    };
    Some((key, rest))
}

/// The block YAML subset cPanel writes for `userdata/*`: top-level scalars, lists of scalars and
/// one-level mappings of scalars. Every scalar stays a string (no tags, anchors or types); nested
/// structures this import does not read are skipped.
fn parse_yaml(text: &str) -> std::result::Result<BTreeMap<String, Yaml>, &'static str> {
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with('#') && t != "---"
        })
        .collect();
    let mut out = BTreeMap::new();
    let nested = |l: &str| l.starts_with(' ') || l.starts_with('-');
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        if nested(line) {
            continue;
        }
        let Some((key, rest)) = yaml_kv(line) else {
            continue;
        };
        let rest = rest.trim();
        if !rest.is_empty() {
            let value = match rest {
                "[]" => Yaml::List(Vec::new()),
                "{}" => Yaml::Map(Vec::new()),
                _ => Yaml::Str(yaml_unquote(rest)),
            };
            out.insert(key, value);
            continue;
        }
        let (mut list, mut map, mut indent) = (Vec::new(), Vec::new(), None);
        while i < lines.len() && nested(lines[i]) {
            let l = lines[i];
            i += 1;
            let ind = l.len() - l.trim_start().len();
            if *indent.get_or_insert(ind) != ind {
                continue;
            }
            let t = l.trim_start();
            if let Some(item) = t.strip_prefix("- ") {
                list.push(yaml_unquote(item));
            } else if let Some((k, val)) = yaml_kv(t) {
                map.push((k, yaml_unquote(val)));
            }
        }
        out.insert(
            key,
            if list.is_empty() {
                Yaml::Map(map)
            } else {
                Yaml::List(list)
            },
        );
    }
    if out.is_empty() && !lines.is_empty() {
        return Err("the file is not a mapping");
    }
    Ok(out)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserdataMain {
    pub main_domain: Option<String>,
    /// addon domain -> backing subdomain
    pub addon_domains: Vec<(String, String)>,
    pub parked_domains: Vec<String>,
    pub sub_domains: Vec<String>,
}

pub fn parse_userdata_main(text: &str) -> std::result::Result<UserdataMain, &'static str> {
    let y = parse_yaml(text)?;
    let list = |k: &str| match y.get(k) {
        Some(Yaml::List(l)) => l.iter().map(|d| d.to_ascii_lowercase()).collect(),
        _ => Vec::new(),
    };
    Ok(UserdataMain {
        main_domain: match y.get("main_domain") {
            Some(Yaml::Str(s)) => Some(s.to_ascii_lowercase()),
            _ => None,
        },
        addon_domains: match y.get("addon_domains") {
            Some(Yaml::Map(m)) => m
                .iter()
                .map(|(a, s)| (a.to_ascii_lowercase(), s.to_ascii_lowercase()))
                .collect(),
            _ => Vec::new(),
        },
        parked_domains: list("parked_domains"),
        sub_domains: list("sub_domains"),
    })
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserdataDomain {
    pub documentroot: Option<String>,
    pub homedir: Option<String>,
    pub serveralias: Vec<String>,
    pub phpversion: Option<String>,
    /// "Force HTTPS Redirect", which cPanel writes as `1`.
    pub ssl_redirect: bool,
}

pub fn parse_userdata_domain(text: &str) -> std::result::Result<UserdataDomain, &'static str> {
    let y = parse_yaml(text)?;
    let s = |k: &str| match y.get(k) {
        Some(Yaml::Str(s)) if !has_control(s) => Some(s.clone()),
        _ => None,
    };
    Ok(UserdataDomain {
        documentroot: s("documentroot"),
        homedir: s("homedir"),
        serveralias: s("serveralias")
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_ascii_lowercase)
            .collect(),
        phpversion: s("phpversion"),
        ssl_redirect: s("ssl_redirect").as_deref() == Some("1"),
    })
}

/// ea-php81 / alt-php74 / php8.2 -> "8.1" / "7.4" / "8.2"; anything else -> None.
pub fn php_version_hint(raw: Option<&str>) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let c = re(&RE, r"^(?:ea-php|alt-php|php)(\d)\.?(\d)$").captures(raw?.trim())?;
    Some(format!("{}.{}", &c[1], &c[2]))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Dest {
    Address(String),
    LocalUser,
    Fail,
    Blackhole,
    Pipe,
    /// cPanel's own autoresponder program behind a pipe.
    Autoresponder,
    File,
    Invalid,
}

impl Dest {
    fn kind(&self) -> &'static str {
        match self {
            Dest::Address(_) => "address",
            Dest::LocalUser => "local-user",
            Dest::Fail => "fail",
            Dest::Blackhole => "blackhole",
            Dest::Pipe => "pipe",
            Dest::Autoresponder => "autoresponder",
            Dest::File => "file",
            Dest::Invalid => "invalid",
        }
    }
}

fn parse_dest(raw: &str) -> Dest {
    let t = raw.trim();
    let d = t
        .strip_prefix('"')
        .and_then(|x| x.strip_suffix('"'))
        .unwrap_or(t);
    let lower = d.to_ascii_lowercase();
    if let Some(command) = d.strip_prefix('|') {
        match command.trim_start().split(' ').next() {
            Some("/usr/local/cpanel/bin/autorespond") => Dest::Autoresponder,
            _ => Dest::Pipe,
        }
    } else if d.starts_with('/') {
        Dest::File
    } else if d == ":blackhole:" {
        Dest::Blackhole
    } else if is_address(&lower) {
        Dest::Address(lower)
    } else if is_username_syntax(&lower) {
        Dest::LocalUser
    } else {
        Dest::Invalid
    }
}

/// `va/<domain>`: "src: dest, dest" lines; `:fail:` takes the rest of the line as its message.
fn parse_valiases(text: &str) -> Vec<(String, Vec<Dest>)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let Some(colon) = t.find(':').filter(|&c| c > 0) else {
            continue;
        };
        let source = t[..colon].trim();
        if source.contains(char::is_whitespace) {
            continue;
        }
        let rest = t[colon + 1..].trim();
        let dests = if rest
            .get(..6)
            .is_some_and(|s| s.eq_ignore_ascii_case(":fail:"))
        {
            vec![Dest::Fail]
        } else {
            rest.split(',')
                .filter(|x| !x.trim().is_empty())
                .map(parse_dest)
                .collect()
        };
        out.push((source.to_ascii_lowercase(), dests));
    }
    out
}

/// `homedir/etc/<domain>/passwd`: local:x:uid:gid:gecos:maildir:home; usable local parts only.
pub fn parse_mail_passwd(text: &str) -> (Vec<String>, Vec<String>) {
    let (mut locals, mut rejected) = (Vec::new(), Vec::new());
    for line in text.lines() {
        let local = line.split(':').next().unwrap_or("").trim();
        if local.is_empty() {
            continue;
        }
        if is_local_part(local) {
            if !locals.iter().any(|l| l == local) {
                locals.push(local.to_owned());
            }
        } else {
            rejected.push(clip(local, 64));
        }
    }
    (locals, rejected)
}

/// `homedir/etc/<domain>/quota`: local:bytes.
pub fn parse_mail_quota(text: &str) -> BTreeMap<String, u64> {
    let mut m = BTreeMap::new();
    for line in text.lines() {
        let mut parts = line.split(':');
        if let (Some(local), Some(bytes)) = (parts.next(), parts.next()) {
            let bytes = bytes.trim();
            if !local.trim().is_empty()
                && bytes.len() <= 15
                && let Ok(n) = bytes.parse::<u64>()
            {
                m.insert(local.trim().to_ascii_lowercase(), n);
            }
        }
    }
    m
}

/// A folder `.htaccess` that cPanel Leech Protection wrote, with its condition and rule removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeechHtaccess {
    None,
    Unreadable,
    Rule {
        max_logins: u32,
        redirect_url: String,
        content: Vec<u8>,
    },
}

pub fn parse_leech_htaccess(text: &[u8]) -> LeechHtaccess {
    static COND: OnceLock<regex::bytes::Regex> = OnceLock::new();
    static RULE: OnceLock<regex::bytes::Regex> = OnceLock::new();
    let has = |l: &[u8]| l.windows(12).any(|w| w == b"LeechProtect");
    if !has(text) {
        return LeechHtaccess::None;
    }
    let cond = COND.get_or_init(|| regex::bytes::Regex::new(r"^\s*RewriteCond\s+\$\{LeechProtect:[^:}]+:%\{REMOTE_USER\}:%\{REMOTE_ADDR\}:([0-9]{1,6})(?::[^}\s]*)?\}\s+leech\s*$").expect("static regex"));
    let rule = RULE.get_or_init(|| {
        regex::bytes::Regex::new(r"^\s*RewriteRule\s+\.\*\s+(\S+)(?:\s+\[[A-Za-z0-9=,]*\])?\s*$")
            .expect("static regex")
    });
    let lines: Vec<&[u8]> = text.split(|&b| b == b'\n').collect();
    let at = lines.iter().position(|l| has(l)).unwrap_or(0);
    let c = cond.captures(lines[at]);
    let r = lines.get(at + 1).and_then(|l| rule.captures(l));
    let (Some(c), Some(r)) = (c, r) else {
        return LeechHtaccess::Unreadable;
    };
    if lines[at + 1..].iter().any(|l| has(l)) {
        return LeechHtaccess::Unreadable;
    }
    let max_logins = std::str::from_utf8(&c[1])
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    let redirect_url = String::from_utf8_lossy(&r[1]).into_owned();
    let kept: Vec<&[u8]> = lines[..at]
        .iter()
        .chain(&lines[at + 2..])
        .copied()
        .collect();
    LeechHtaccess::Rule {
        max_logins,
        redirect_url,
        content: kept.join(&b'\n'),
    }
}

/// `<folder>/.leechprotect-conf`: email= and kill= lines.
pub fn parse_leech_conf(text: &str) -> (Option<String>, bool) {
    let value = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{key}=")))
            .map(str::trim)
            .unwrap_or("")
            .to_owned()
    };
    let email = value("email");
    ((!email.is_empty()).then_some(email), value("kill") == "1")
}

// --- GRANT parser: password material is recognised only to be discarded; nothing is executed ---

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedGrant {
    pub user: String,
    pub host: String,
    pub privileges: Vec<String>,
    /// Unescaped database name, `*` for global, or None for a wildcard pattern.
    pub database: Option<String>,
    pub pattern: String,
    pub table: String,
    pub with_grant_option: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GrantParse {
    pub grants: Vec<ParsedGrant>,
    pub users: Vec<(String, String)>,
    pub ignored: usize,
}

/// Splits on `;` outside quotes, backticks and comments.
pub fn split_sql(sql: &str) -> Vec<String> {
    let chars: Vec<char> = sql.chars().collect();
    let (mut out, mut cur, mut quote) = (Vec::new(), String::new(), None::<char>);
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            cur.push(c);
            if c == '\\' && q != '`' && i + 1 < chars.len() {
                cur.push(chars[i + 1]);
                i += 1;
            } else if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        let next = chars.get(i + 1).copied();
        if (c == '-' && next == Some('-')) || c == '#' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && next == Some('*') {
            let mut j = i + 2;
            while j + 1 < chars.len() && !(chars[j] == '*' && chars[j + 1] == '/') {
                j += 1;
            }
            i = j + 2;
            continue;
        }
        if matches!(c, '\'' | '"' | '`') {
            quote = Some(c);
        }
        if c == ';' {
            if !cur.trim().is_empty() {
                out.push(cur.trim().to_owned());
            }
            cur.clear();
        } else {
            cur.push(c);
        }
        i += 1;
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_owned());
    }
    out
}

fn sql_unquote(s: &str) -> Option<String> {
    let t = s.trim();
    let first = t.chars().next()?;
    if matches!(first, '\'' | '"' | '`') && t.len() >= 2 && t.ends_with(first) {
        let body = &t[1..t.len() - 1];
        if first == '`' {
            return Some(body.replace("``", "`"));
        }
        let mut out = String::new();
        let mut it = body.chars();
        while let Some(c) = it.next() {
            if c == '\\' {
                out.extend(it.next());
            } else {
                out.push(c);
            }
        }
        let qq: String = [first, first].iter().collect();
        return Some(out.replace(&qq, &first.to_string()));
    }
    t.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"_.%-".contains(&b))
        .then(|| t.to_owned())
}

/// `'user'@'host'` at the start of `s`, and the rest.
fn parse_sql_account(s: &str) -> Option<(String, String, String)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let c = re(
        &RE,
        r#"(?s)^\s*('(?:[^'\\]|\\.|'')*'|`(?:[^`]|``)*`|"(?:[^"\\]|\\.|"")*"|[A-Za-z0-9_]+)\s*@\s*('(?:[^'\\]|\\.|'')*'|`(?:[^`]|``)*`|"(?:[^"\\]|\\.|"")*"|[A-Za-z0-9_.%-]+)(.*)$"#,
    )
    .captures(s)?;
    Some((sql_unquote(&c[1])?, sql_unquote(&c[2])?, c[3].to_owned()))
}

/// MySQL grant database patterns escape `_` and `%` with a backslash; a bare `%` is a wildcard.
pub fn unescape_db_pattern(p: &str) -> Option<String> {
    let mut out = String::new();
    let mut it = p.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\\' && matches!(it.peek(), Some('_' | '%' | '\\')) {
            out.extend(it.next());
            continue;
        }
        if c == '%' {
            return None;
        }
        out.push(c);
    }
    Some(out)
}

fn split_privileges(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut depth) = (Vec::new(), String::new(), 0i32);
    for c in s.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    out.push(cur);
    out.iter()
        .map(|p| {
            p.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_uppercase()
        })
        .filter(|p| !p.is_empty())
        .collect()
}

fn parse_grant_target(t: &str) -> Option<(String, String)> {
    static PROC: OnceLock<Regex> = OnceLock::new();
    static RE: OnceLock<Regex> = OnceLock::new();
    let s = t.trim();
    if re(&PROC, r"(?i)^(PROCEDURE|FUNCTION)\s").is_match(s) {
        return None;
    }
    let c = re(
        &RE,
        r"^(`(?:[^`]|``)*`|\*|[A-Za-z0-9_$\\%]+)\s*\.\s*(`(?:[^`]|``)*`|\*|[A-Za-z0-9_$]+)$",
    )
    .captures(s)?;
    let unbacktick = |x: &str| {
        x.strip_prefix('`')
            .and_then(|x| x.strip_suffix('`'))
            .map_or_else(|| x.to_owned(), |x| x.replace("``", "`"))
    };
    Some((unbacktick(&c[1]), unbacktick(&c[2])))
}

/// GRANT and CREATE USER statements of cPanel's `mysql.sql`; every other statement is counted
/// as ignored.
pub fn parse_grants(sql: &str) -> GrantParse {
    static GRANT: OnceLock<Regex> = OnceLock::new();
    static CREATE: OnceLock<Regex> = OnceLock::new();
    static OPTION: OnceLock<Regex> = OnceLock::new();
    let mut out = GrantParse::default();
    let add_user = |users: &mut Vec<(String, String)>, u: &str, h: &str| {
        if !users.iter().any(|(a, b)| a == u && b == h) {
            users.push((u.to_owned(), h.to_owned()));
        }
    };
    for st in split_sql(sql) {
        if let Some(g) = re(&GRANT, r"(?is)^GRANT\s+(.+?)\s+ON\s+(.+?)\s+TO\s+(.+)$").captures(&st)
        {
            let (Some((pattern, table)), Some((user, host, rest))) =
                (parse_grant_target(&g[2]), parse_sql_account(&g[3]))
            else {
                out.ignored += 1;
                continue;
            };
            let database = if pattern == "*" {
                Some("*".to_owned())
            } else {
                unescape_db_pattern(&pattern)
            };
            add_user(&mut out.users, &user, &host);
            out.grants.push(ParsedGrant {
                privileges: split_privileges(&g[1]),
                with_grant_option: re(&OPTION, r"(?i)\bWITH\s+GRANT\s+OPTION\b").is_match(&rest),
                user,
                host,
                database,
                pattern,
                table,
            });
            continue;
        }
        let acct = re(
            &CREATE,
            r"(?is)^CREATE\s+USER\s+(?:IF\s+NOT\s+EXISTS\s+)?(.+)$",
        )
        .captures(&st)
        .and_then(|c| parse_sql_account(&c[1]));
        match acct {
            Some((u, h, _)) => add_user(&mut out.users, &u, &h),
            None => out.ignored += 1,
        }
    }
    out
}

// --- Streaming read -----------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct SqlRef {
    archive_path: String,
    size: u64,
    sha256: String,
    /// The dump creates scheduled events, which fire only while the event scheduler is on.
    events: bool,
    /// An in-place read lists the database where it lies instead of a dump: what the running
    /// server says of it.
    live: Option<Value>,
}

#[derive(Default)]
struct ReadState {
    spam: SpamPrefs,
    applications: applications::Found,
    /// The folders of the home that hold a Git repository.
    repositories: BTreeSet<String>,
    top: String,
    format: &'static str,
    source_user: String,
    target: String,
    cp: Option<BTreeMap<String, String>>,
    main: Option<UserdataMain>,
    userdata: BTreeMap<String, UserdataDomain>,
    zones: BTreeMap<String, String>,
    grants: Option<String>,
    db_auth: Option<String>,
    /// Each database the source began to dump, whether or not the dump is here.
    dumped: BTreeSet<String>,
    /// The databases that the sites of another account of the source use too.
    shared_databases: BTreeSet<String>,
    sql: BTreeMap<String, SqlRef>,
    mail_passwd: BTreeMap<String, Vec<String>>,
    mail_quota: BTreeMap<String, BTreeMap<String, u64>>,
    /// Mailbox password hashes by domain and local part, from `etc/<domain>/shadow`.
    mail_shadow: BTreeMap<String, BTreeMap<String, String>>,
    /// The `proftpdpasswd` file: the account's FTP logins.
    ftp: Option<String>,
    /// DKIM selector and private key by domain, from `domainkeys/private/<domain>`.
    dkim: BTreeMap<String, (String, String)>,
    /// The source server's own name, from `meta/hostname`.
    source_hostname: Option<String>,
    maildirs: BTreeSet<String>,
    /// The entries that cPanel's calendar server keeps in `.caldav/<user>/`, by its webmail user; how many files are
    /// attached to them; and whether a user shares a calendar with another.
    calendars: BTreeMap<String, u64>,
    calendar_attachments: u64,
    calendar_shares: bool,
    inbox_messages: u64,
    /// The account's own inbox is an mdbox store, whose messages only Dovecot can count.
    inbox_store: bool,
    /// The pages cPanel shows for an error, `<code>.shtml`, by the folder they lie in.
    error_pages: BTreeMap<String, BTreeSet<u16>>,
    inbox_bytes: u64,
    cleanup: Vec<Value>,
    cleanup_index: BTreeMap<(String, String), usize>,
    cgi_dir: bool,
    cgi_used: bool,
    valiases: BTreeMap<String, String>,
    vfilters: BTreeMap<String, usize>,
    /// The domain that takes the mail of each domain forwarded as a whole, from `vad/<domain>`.
    domain_forwards: BTreeMap<String, String>,
    /// The account's PostgreSQL databases, which are not moved.
    postgresql: BTreeSet<String>,
    certs: BTreeMap<String, String>,
    keys: BTreeMap<String, String>,
    /// The home folder at the source, by each absolute path it may have there.
    old_homes: Vec<String>,
    /// The folder of the home here that the one at the source becomes; empty for the home itself.
    old_home_place: String,
    /// The source server's public addresses, when it sits behind an address mapping.
    related_ips: Vec<String>,
    home_seen: bool,
    /// The path in the home each link of the home leads to.
    home_links: BTreeMap<String, String>,
    quota: Option<String>,
    /// The account password's crypt hash, from `shadow`.
    account_shadow: Option<String>,
    /// The account was suspended at the source and arrives suspended.
    suspended: bool,
    /// cPanel's `.autorespond/` files by name: a message, or its `.json` schedule.
    responder_files: BTreeMap<String, String>,
    /// The autoresponders of the plan.
    autoresponders: Vec<Value>,
    /// The filter files of the mailboxes, and the mail filters of the plan.
    filter_files: filters::Files,
    mail_filters: Vec<Value>,
    /// The mailing lists of the plan, in the fields a new list takes.
    mailing_lists: Vec<Value>,
    /// Mailman's lists by the name of their folder; None for one whose file is not readable.
    mailman: BTreeMap<String, Option<mailing_lists::List>>,
    cron: Option<String>,
    /// The lines of `cron` a conversion leaves paused, and why.
    cron_held: HashMap<String, &'static str>,
    leech_rules: BTreeMap<String, (u32, String)>,
    leech_conf: BTreeMap<String, (Option<String>, bool)>,
    /// Home paths (relative to it) that were not stored: a hardlink to one is skipped too.
    unstored: HashSet<String>,
    /// The `.user.ini` of each home folder whose `.htaccess` carried PHP settings to it.
    php_ini: BTreeMap<String, FolderIni>,
    /// The PHP-FPM pool each site ran in at the source.
    php_pools: BTreeMap<String, PhpPool>,
    /// The PHP settings a restore gives single sites: folder of the home, setting and value.
    site_php: Vec<(String, String, String)>,
    /// The PHP settings of single sites that no `.user.ini` holds, by domain, for the plan.
    system_php: BTreeMap<String, BTreeMap<String, String>>,
    /// What the server gives every site of each PHP version, as [`source_php::server_wide`] reads it.
    server_php: Value,
    user_ini_bytes: u64,
    /// The `.htaccess` files whose PHP lines were guarded, those left as they are because their
    /// sections do not pair up, and the settings `.user.ini` cannot hold.
    php_guarded: Vec<String>,
    php_unread: Vec<String>,
    php_not_carried: Vec<String>,
    /// The folders with PHP code that opens with `<?`, each with the newest such file's time.
    php_short_tags: BTreeMap<String, u64>,
    /// The number of encoded PHP files, by encoder and folder.
    php_encoded: BTreeMap<(&'static str, String), u64>,
    /// The number of `.phtml` files, by folder, as `php_encoded` has its own.
    phtml: BTreeMap<(&'static str, String), u64>,
    /// The folders whose PHP code signs in to MySQL, and whether it names a character set for that.
    php_connects: BTreeMap<String, (bool, bool)>,
    /// The site of each virtual host of the source, by cPanel's name for it.
    host_sites: BTreeMap<String, String>,
    /// The folders whose `.htaccess` is a link or too large to be rewritten.
    closed_htaccess: BTreeSet<String>,
    /// The folders whose `.htaccess` holds a `Satisfy`, and those where it has an access rule that
    /// Apache reads after Directory Privacy's own.
    satisfy: BTreeSet<String>,
    late_access: BTreeSet<String>,
    /// The folders that ask for a password by their `.htaccess`.
    password_folders: BTreeSet<String>,
    /// The folders whose `.htaccess` has rewrite rules of its own: those of a folder above do not
    /// count there.
    own_rewrites: BTreeSet<String>,
    /// The entries of a folder read where it lies that were passed by: why, the first and how many.
    refused: BTreeMap<&'static str, (&'static str, String, u64)>,
    /// The files that named the old home by its full path.
    home_named: Vec<String>,
    /// The files that still do, since the new path would spoil them.
    home_left: Vec<String>,
    /// The lines a restore puts before the `.htaccess` of a folder: what the administrator of the
    /// source wrote for its site.
    site_lines: BTreeMap<String, String>,
    /// Bytes of text kept so far.
    texts: u64,
    /// Archive paths of links: an entry below one would be written through it.
    links: HashSet<String>,
    files: u64,
    directories: u64,
    symlinks: u64,
    bytes: u64,
    /// The 4 KiB blocks these files and folders take, which a disk quota counts.
    blocks: u64,
    skipped: u64,
    warnings: Vec<Value>,
    warning_count: usize,
    reported_once: HashSet<String>,
    /// The domains whose folder cannot keep its name here.
    renamed_roots: HashSet<String>,
    /// The folder the account's home lies in here; `/home` when None.
    home_base: Option<String>,
    /// The account's login shell at the source, as its records name it.
    shell: Option<String>,
    /// Where the account's crontab mailed its output (`MAILTO`).
    cron_mailto: Vec<String>,
    /// Each limit of the source panel as it names it: `{sourceName, sourceValue, xpanelName}`.
    source_limits: Vec<Limit>,
    /// Each feature or permission of the source panel: `{sourceName, enabled, xpanelName}`.
    source_features: Vec<Feature>,
    /// The reseller or customer that owns the account at the source.
    source_owner: Option<String>,
    /// An in-place read: what each entry of the home needs where it lies. None for an archive.
    recorder: Option<live::Recording>,
    php: source_php::SourcePhp,
}

impl ReadState {
    /// Counts text this state keeps, and ends the read of a source that has too much of it.
    fn holds(&mut self, bytes: usize) -> Result<()> {
        self.texts += bytes as u64;
        if self.texts > TEXTS_CAP {
            return Err(xpanel_err(
                ErrorCode::LimitExceeded,
                format!(
                    "the settings, zones and certificates of the source exceed {} MB",
                    TEXTS_CAP >> 20
                ),
            ));
        }
        Ok(())
    }

    fn warn(&mut self, code: &str, said: impl Into<Notice>, path: Option<&str>) {
        self.warning_count += 1;
        if self.warnings.len() < MAX_WARNINGS {
            let mut w = said.into().json(code);
            if let Some(p) = path {
                w["path"] = json!(clip(&names::shown(p), 512));
            }
            self.warnings.push(w);
        }
    }

    fn warn_once(&mut self, key: &str, code: &str, said: impl Into<Notice>, path: Option<&str>) {
        if self.reported_once.insert(key.to_owned()) {
            self.warn(code, said, path);
        }
    }

    /// A refused entry; inside the home it is remembered so a later hardlink cannot bring it back.
    fn skip(&mut self, path: &str, code: &str, reason: &str) {
        if let Some(rel) = path.strip_prefix(&format!("{}/homedir/", self.top)) {
            self.unstored.insert(rel.to_owned());
            self.skipped += 1;
        }
        self.recorded(|r| r.skip(path, code));
        self.warn(code, reason, Some(path));
    }

    /// Whether the account comes from cPanel. A server without a panel is packed in the same
    /// layout and names itself in the account's record.
    fn of_cpanel(&self) -> bool {
        matches!(self.format, "cpmove" | "backup" | "account")
            && self.cp.as_ref().is_none_or(|cp| cp.get("SOURCE").is_none())
    }

    /// Notes what the `.htaccess` of `folder` says of who gets in.
    fn note_access(&mut self, folder: &str, text: &str) {
        let doc = crate::htaccess_blocks::Htaccess::parse(text);
        for (found, folders) in [
            (doc.satisfy > 0, &mut self.satisfy),
            (doc.conditional_access > 0, &mut self.late_access),
            (doc.asks_password, &mut self.password_folders),
        ] {
            if found {
                folders.insert(folder.to_owned());
            }
        }
    }

    /// Whether the site of `folder`, the nearest one above it, runs on PHP-FPM.
    fn on_fpm(&self, folder: &str) -> bool {
        let root = |d: &UserdataDomain| {
            let root = d.documentroot.as_deref()?;
            self.old_homes
                .iter()
                .find_map(|h| formats::home_rel(root, h))
        };
        self.userdata
            .iter()
            .filter_map(|(site, d)| Some((root(d)?, site)))
            .filter(|(root, _)| root == folder || formats::under(folder, root).is_some())
            .max_by_key(|(root, _)| root.len())
            .is_some_and(|(_, site)| self.php.fpm.contains(site))
    }

    /// The account's home here.
    fn new_home(&self) -> String {
        format!(
            "{}/{}",
            self.home_base.as_deref().unwrap_or("/home"),
            self.target
        )
    }
}

/// What a home folder's `.user.ini` gets from the PHP lines of its `.htaccess`.
#[derive(Default)]
struct FolderIni {
    carried: Vec<(String, String)>,
    /// The `.htaccess` file's time: a `.user.ini` made for it gets the same.
    mtime: u64,
    /// The folder's own `.user.ini`, held to be written once: mode, time and body.
    held: Option<(u32, u64, Vec<u8>)>,
    /// Its `.user.ini` is larger than the import merges, and was written as it is.
    unmerged: bool,
}

/// A `.user.ini` the restore writes at the end of the home: one the archive holds, with the PHP
/// settings its folder's `.htaccess` carried, or a new one for them. Or an `.htaccess` for the lines
/// of a site that had none ([`host_lines`]).
#[derive(Debug, Clone)]
pub struct UserIniFile {
    rel: String,
    mode: u32,
    mtime: u64,
    body: Vec<u8>,
    /// The archive has no such file in the folder, and nobody knows whether the home here has one.
    made: bool,
}

/// Where restore writes: the sanitized home tar and the root-only SQL dumps.
pub struct Sink {
    home: tar::Builder<flate2::write::GzEncoder<std::fs::File>>,
    sql_dir: PathBuf,
    cleanup: cleanup::Selection,
    inbox: Option<inbox::Inbox>,
    /// The lines for the `.htaccess` of each folder, as [`ReadState`] takes them.
    site_lines: BTreeMap<String, String>,
    trash: Option<String>,
    old_trash: String,
    /// The account's home here and its uid. A sync reads there what the source did not send.
    home_here: Option<(PathBuf, u32)>,
    /// Set for a list of names: where each one goes, and nothing is written.
    placed: Option<Vec<home_list::Placed>>,
    /// The PHP settings of single sites, as [`ReadState`] takes them.
    site_php: Vec<(String, String, String)>,
}

impl Sink {
    pub fn new(home_tar: std::fs::File, sql_dir: PathBuf) -> Self {
        let mut home = tar::Builder::new(flate2::write::GzEncoder::new(
            home_tar,
            flate2::Compression::fast(),
        ));
        home.mode(tar::HeaderMode::Complete);
        Self {
            home,
            sql_dir,
            cleanup: cleanup::Selection::default(),
            inbox: None,
            site_lines: BTreeMap::new(),
            trash: None,
            old_trash: format!(".source-trash-{}", uuid::Uuid::new_v4().simple()),
            home_here: None,
            placed: None,
            site_php: Vec::new(),
        }
    }

    /// Writes each `.user.ini` the read held back or made. A sync that brings only changed files
    /// makes none: the folder's own `.user.ini` may be one of the files it left out.
    fn store_user_ini(&mut self, files: &[UserIniFile]) -> Result<()> {
        for f in files.iter().filter(|f| !(f.made && self.cleanup.delta)) {
            let mut h = tar::Header::new_gnu();
            h.set_mode(f.mode);
            h.set_mtime(f.mtime);
            h.set_size(f.body.len() as u64);
            h.set_entry_type(EntryType::Regular);
            self.home
                .append_data(&mut h, names::on_disk(&f.rel), f.body.as_slice())
                .map_err(io_err)?;
        }
        Ok(())
    }

    pub fn finish(self) -> Result<()> {
        let gz = self.home.into_inner().map_err(io_err)?;
        gz.finish().map_err(io_err)?.sync_all().map_err(io_err)
    }
}

fn io_err(e: std::io::Error) -> xpanel_core::XpanelError {
    xpanel_err(
        ErrorCode::ServiceUnavailable,
        format!("staging the import failed: {e}"),
    )
}

/// Why an archive cannot be read. The words of the tar reader stay out: they quote the bytes it
/// could not take.
fn unreadable(e: std::io::Error) -> xpanel_core::XpanelError {
    if e.raw_os_error().is_some() {
        invalid(format!("the archive could not be read: {e}"))
    } else if e.kind() == std::io::ErrorKind::UnexpectedEof {
        invalid("the archive ends too early: it was not copied in full")
    } else {
        invalid("the archive is damaged")
    }
}

fn read_capped(r: &mut impl Read, cap: u64) -> Result<Option<Vec<u8>>> {
    let mut buf = Vec::new();
    r.take(cap + 1).read_to_end(&mut buf).map_err(unreadable)?;
    Ok((buf.len() as u64 <= cap).then_some(buf))
}

/// The code of a file of settings over its limit, by the service its name belongs to.
fn too_large(path: &str) -> &'static str {
    let part = |names: &[&str]| path.split('/').any(|p| names.contains(&p));
    let ends = |ends: &[&str]| ends.iter().any(|end| path.ends_with(end));
    if part(&["va", "vad", "vf", "mail", "imap", "email", "quotas"]) || ends(&[".sieve"]) {
        "mail-file-too-large"
    } else if part(&["mysql", "db"]) || ends(&[".sql", "-auth.json"]) {
        "database-file-too-large"
    } else if part(&["dnszones", "dns", "domainkeys"]) || ends(&[".db"]) {
        "dns-file-too-large"
    } else if part(&["cron", "crontab.conf"]) {
        "cron-file-too-large"
    } else if ends(&["proftpdpasswd", "ftp.passwd", "ftp.conf"]) {
        "ftp-file-too-large"
    } else if part(&[
        "userdata",
        "web",
        "directives",
        "home",
        "homedir",
        "domains",
    ]) {
        "web-file-too-large"
    } else {
        "file-too-large"
    }
}

fn text_of(s: &mut ReadState, r: &mut impl Read, cap: u64, path: &str) -> Result<Option<String>> {
    match read_capped(r, cap)? {
        Some(b) => {
            s.holds(b.len())?;
            Ok(Some(String::from_utf8_lossy(&b).into_owned()))
        }
        None => {
            s.warn(
                too_large(path),
                format!("{path} exceeds {cap} bytes and was ignored"),
                Some(path),
            );
            Ok(None)
        }
    }
}

/// Relative archive path without `.` and empty segments, as [`names::text`] writes it; `Ok(None)`
/// for the archive's own root. An absolute name or `..` refuses the archive.
fn clean_path(raw: &[u8]) -> Result<Option<String>> {
    let text = names::text(raw);
    if text.starts_with('/') || text.split('/').any(|seg| seg == "..") {
        return Err(invalid(format!(
            "archive entry {} is outside the archive; nothing was imported",
            clip(&names::shown(&text), 200)
        )));
    }
    let segs: Vec<&str> = text
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect();
    Ok((!segs.is_empty()).then(|| segs.join("/")))
}

/// `dir` + a relative link target, or None when it climbs above the archive root.
/// An absolute `target` into one of the source's home folders, written relative to `dir` (the
/// link's folder below the home): the link then reaches the same file in the home here.
fn link_into_home(target: &str, s: &ReadState, dir: &str) -> Option<String> {
    let tail = s
        .old_homes
        .iter()
        .map(|h| h.trim_end_matches('/'))
        .filter(|h| !h.is_empty())
        .find_map(|h| {
            let t = target.strip_prefix(h)?;
            (t.is_empty() || t.starts_with('/')).then(|| t.trim_start_matches('/'))
        })?;
    let up = dir.split('/').filter(|s| !s.is_empty()).count();
    let rel = format!(
        "{}{}",
        "../".repeat(up),
        formats::join(&s.old_home_place, tail)
    );
    let rel = rel.trim_end_matches('/');
    Some(if rel.is_empty() {
        ".".to_owned()
    } else {
        rel.to_owned()
    })
}

fn resolve_link(dir: &str, target: &str) -> Option<String> {
    let mut parts: Vec<&str> = dir.split('/').filter(|s| !s.is_empty()).collect();
    for seg in target.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    Some(parts.join("/"))
}

/// The top folder of an account archive, the account it names and the archive's form: a
/// transfer archive, a backup the account made, or (`account`) one of WHM's own backups.
fn detect_top(path: &str) -> Result<(String, String, &'static str)> {
    static CPMOVE: OnceLock<Regex> = OnceLock::new();
    static BACKUP: OnceLock<Regex> = OnceLock::new();
    static ACCOUNT: OnceLock<Regex> = OnceLock::new();
    let top = path.split('/').next().unwrap_or("");
    if re(&ACCOUNT, r"^[a-z][a-z0-9]{0,15}$").is_match(top) {
        return Ok((top.to_owned(), top.to_owned(), "account"));
    }
    if let Some(c) = re(&CPMOVE, r"^cpmove-([a-z][a-z0-9]{0,15})$").captures(top) {
        return Ok((top.to_owned(), c[1].to_owned(), "cpmove"));
    }
    if let Some(c) = re(
        &BACKUP,
        r"^backup-\d{1,2}\.\d{1,2}\.\d{4}_\d{1,2}-\d{1,2}-\d{1,2}_([a-z][a-z0-9]{0,15})$",
    )
    .captures(top)
    {
        return Ok((top.to_owned(), c[1].to_owned(), "backup"));
    }
    Err(invalid(format!(
        "not a cPanel account backup: unexpected top directory {}",
        clip(top, 80)
    )))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Dir,
    Symlink,
    Hardlink,
}

/// cPanel internals and credentials that never reach the new home.
fn home_exclusion(rel: &str) -> Option<(&'static str, &'static str)> {
    static AUTH: OnceLock<Regex> = OnceLock::new();
    if re(
        &AUTH,
        r"^etc/[^/]+/(?:passwd|shadow|quota|@pwcache(?:/.*)?|_privs\.json)$",
    )
    .is_match(rel)
    {
        return Some((
            "mail-auth-file",
            "cPanel mail auth files are rebuilt, not copied",
        ));
    }
    if rel == ".my.cnf" {
        return Some((
            "credentials-file-skipped",
            "~/.my.cnf holds the old MySQL password and was not copied",
        ));
    }
    if rel == ".cpanel" || rel.starts_with(".cpanel/") {
        return Some(("cpanel-internal", "cPanel internal data is not imported"));
    }
    if rel == ".cagefs" || rel.starts_with(".cagefs/") {
        return Some(("cagefs-internal", "CloudLinux CageFS data is not imported"));
    }
    if rel == "access-logs" {
        return Some((
            "access-logs-skipped",
            "the access-logs link to the old server's web logs is not moved",
        ));
    }
    None
}

/// What the account chose for its spam filter: SpamAssassin's own file, and the two empty files
/// that switch cPanel's filter and its spam folder on.
#[derive(Default)]
struct SpamPrefs {
    allow: BTreeSet<String>,
    block: BTreeSet<String>,
    /// Rules with no counterpart here, as written.
    left: Vec<String>,
    on: bool,
    folder_on: bool,
}

impl SpamPrefs {
    fn read(&mut self, text: &str) {
        for line in text.lines().map(str::trim) {
            let mut words = line.split_whitespace();
            let list = match words.next().unwrap_or_default() {
                "whitelist_from" | "welcomelist_from" | "whitelist_auth" | "welcomelist_auth" => {
                    &mut self.allow
                }
                "blacklist_from" | "blocklist_from" => &mut self.block,
                "" => continue,
                word if word.starts_with('#') => continue,
                _ => {
                    self.left.push(clip(line, 100));
                    continue;
                }
            };
            for sender in words {
                let sender = sender.to_ascii_lowercase();
                let entry = sender.strip_prefix("*@").unwrap_or(&sender);
                if is_address(entry) || is_domain(entry) {
                    list.insert(entry.to_owned());
                } else {
                    self.left.push(clip(line, 100));
                }
            }
        }
    }

    /// The change Spam Filters saves, or null when the account chose nothing.
    fn plan(&self) -> Value {
        let mut change = serde_json::Map::new();
        if self.on || self.folder_on {
            change.insert("enabled".to_owned(), json!(self.on));
            change.insert("spamBoxEnabled".to_owned(), json!(self.folder_on));
        }
        for (key, list) in [("allowlist", &self.allow), ("blocklist", &self.block)] {
            if !list.is_empty() {
                change.insert(key.to_owned(), json!(list));
            }
        }
        if change.is_empty() {
            Value::Null
        } else {
            Value::Object(change)
        }
    }
}

/// The folder a home file shows to be a Git repository. One a package manager keeps for itself, or
/// one in the trash, is nobody's to deploy from.
fn repository_of(rel: &str) -> Option<&str> {
    let folder = rel.strip_suffix("/.git/HEAD")?;
    folder
        .split('/')
        .all(|part| !matches!(part, "vendor" | "node_modules" | ".trash" | "mail" | ".git"))
        .then_some(folder)
}

/// `mail/<domain>/<local>/...` is a mailbox store; `mail/cur|new|tmp` is the default inbox.
fn note_mail_store(s: &mut ReadState, home_rel: &str) {
    let mut seg = home_rel.split('/');
    let (Some("mail"), Some(domain), Some(local)) = (seg.next(), seg.next(), seg.next()) else {
        return;
    };
    if matches!(domain, "cur" | "new" | "tmp") {
        return;
    }
    let address = format!(
        "{}@{}",
        local.to_ascii_lowercase(),
        domain.to_ascii_lowercase()
    );
    if is_hosted_address(&address) {
        s.maildirs.insert(address);
    }
}

/// Counts a calendar entry, task (`.ics`) or contact (`.vcf`) of cPanel's calendar server.
fn note_calendar(s: &mut ReadState, e: &HomeEntry<'_>) -> Result<()> {
    let Some(rel) = e.rel.strip_prefix(".caldav/").filter(|_| s.of_cpanel()) else {
        return Ok(());
    };
    if e.kind != Kind::File || e.size == 0 {
        return Ok(());
    }
    s.calendar_shares |= rel == ".sharing";
    let (user, file) = match rel.split('/').collect::<Vec<_>>()[..] {
        [user, _, file] => (user, file),
        [_, _, of, ..] => {
            s.calendar_attachments += u64::from(of.ends_with(".cpd"));
            return Ok(());
        }
        _ => return Ok(()),
    };
    if !(file.ends_with(".ics") || file.ends_with(".vcf")) {
        return Ok(());
    }
    if !s.calendars.contains_key(user) {
        s.holds(user.len())?;
    }
    *s.calendars.entry(user.to_owned()).or_default() += 1;
    Ok(())
}

/// `rel` with each Maildir++ folder (`mail/.<name>`, `mail/<domain>/<local>/.<name>`) named as
/// Dovecot names it on disk here: in IMAP modified UTF-7. A source whose Dovecot keeps names in
/// UTF-8 (Plesk's does) would leave a folder Dovecot lists but cannot open.
fn maildir_on_disk(rel: &str) -> String {
    if !rel.starts_with("mail/") {
        return rel.to_owned();
    }
    let segs: Vec<&str> = rel.split('/').collect();
    let at = if segs.get(1).is_some_and(|s| s.starts_with('.')) {
        1
    } else {
        3
    };
    match segs.get(at).and_then(|s| s.strip_prefix('.')) {
        Some(name) if modified_utf7_text(name).is_none() => {
            let mut segs: Vec<String> = segs.iter().map(|s| (*s).to_owned()).collect();
            segs[at] = format!(".{}", modified_utf7(name));
            segs.join("/")
        }
        _ => rel.to_owned(),
    }
}

/// `name` in IMAP modified UTF-7 (RFC 3501 5.1.3).
pub(crate) fn modified_utf7(name: &str) -> String {
    use base64::Engine as _;
    fn shift(out: &mut String, wide: &mut Vec<u8>) {
        if !wide.is_empty() {
            let run = base64::engine::general_purpose::STANDARD_NO_PAD.encode(&*wide);
            out.push('&');
            out.push_str(&run.replace('/', ","));
            out.push('-');
            wide.clear();
        }
    }
    let (mut out, mut wide) = (String::new(), Vec::new());
    for c in name.chars() {
        if (' '..='~').contains(&c) {
            shift(&mut out, &mut wide);
            if c == '&' {
                out.push_str("&-");
            } else {
                out.push(c);
            }
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                wide.extend(unit.to_be_bytes());
            }
        }
    }
    shift(&mut out, &mut wide);
    out
}

/// The text of a name in IMAP modified UTF-7, or None when Dovecot would not read it as one.
pub(crate) fn modified_utf7_text(name: &str) -> Option<String> {
    use base64::Engine as _;
    let mut out = String::new();
    let mut rest = name;
    while let Some((plain, after)) = rest.split_once('&') {
        if !plain.bytes().all(|b| (0x20..0x7f).contains(&b)) {
            return None;
        }
        out.push_str(plain);
        let (run, after) = after.split_once('-')?;
        rest = after;
        if run.is_empty() {
            out.push('&');
            continue;
        }
        let bytes = base64::engine::general_purpose::STANDARD_NO_PAD
            .decode(run.replace(',', "/"))
            .ok()?;
        let (pairs, odd) = bytes.as_chunks::<2>();
        if !odd.is_empty() {
            return None;
        }
        for c in char::decode_utf16(pairs.iter().map(|p| u16::from_be_bytes(*p))) {
            let c = c.ok()?;
            if (' '..='~').contains(&c) {
                return None;
            }
            out.push(c);
        }
    }
    rest.bytes()
        .all(|b| (0x20..0x7f).contains(&b))
        .then(|| out + rest)
}

/// A Maildir root's `subscriptions` (`mail/subscriptions`, `mail/<domain>/<local>/subscriptions`)
/// naming each folder as [`maildir_on_disk`] names it, which is how Dovecot reads the file here.
/// One that is too large or not UTF-8 stays as it is.
fn subscriptions_on_disk(
    e: &HomeEntry<'_>,
    replaced: Option<Vec<u8>>,
    body: &mut impl Read,
) -> Result<Option<Vec<u8>>> {
    let root = match e.rel.strip_suffix("/subscriptions") {
        Some("mail") => true,
        Some(dir) => dir.starts_with("mail/") && dir.split('/').count() == 3,
        None => false,
    };
    if e.kind != Kind::File || !root || replaced.is_some() || e.size > HTACCESS_CAP {
        return Ok(replaced);
    }
    let mut bytes = Vec::new();
    body.read_to_end(&mut bytes).map_err(unreadable)?;
    Ok(Some(match String::from_utf8(bytes) {
        Ok(text) => subscribed_on_disk(&text).into_bytes(),
        Err(raw) => raw.into_bytes(),
    }))
}

/// Each name of a `subscriptions` text in IMAP modified UTF-7. Dovecot separates the levels of a
/// name with a tab and escapes a control character, which is kept as it is.
pub(crate) fn subscribed_on_disk(text: &str) -> String {
    let name = |level: &str| {
        if level.bytes().any(|b| b < 0x20 || b == 0x7f) || modified_utf7_text(level).is_some() {
            level.to_owned()
        } else {
            modified_utf7(level)
        }
    };
    text.split('\n')
        .map(|line| line.split('\t').map(name).collect::<Vec<_>>().join("\t"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn parent_dir(rel: &str) -> String {
    rel.rsplit_once('/')
        .map_or_else(|| ".".to_owned(), |(d, _)| d.to_owned())
}

struct HomeEntry<'a> {
    kind: Kind,
    path: &'a str,
    rel: &'a str,
    mode: u32,
    mtime: u64,
    size: u64,
    link: Option<String>,
}

fn on_home(
    s: &mut ReadState,
    e: HomeEntry<'_>,
    body: &mut impl Read,
    mut sink: Option<&mut Sink>,
) -> Result<()> {
    static AUTH: OnceLock<Regex> = OnceLock::new();
    let rel = e.rel;
    if let Some(c) = re(&AUTH, r"^etc/([^/]+)/(passwd|quota|shadow)$").captures(rel)
        && e.kind == Kind::File
    {
        s.unstored.insert(rel.to_owned());
        s.recorded(|r| r.excluded(e.path, "mail-auth-file"));
        let domain = c[1].to_ascii_lowercase();
        let Some(t) = text_of(s, body, META_CAP, e.path)? else {
            return Ok(());
        };
        if &c[2] == "shadow" {
            s.mail_shadow.insert(domain, mail_hashes(&t));
            return Ok(());
        }
        if &c[2] == "passwd" {
            let (locals, rejected) = parse_mail_passwd(&t);
            s.mail_passwd.insert(domain.clone(), locals);
            for r in rejected.iter().take(20) {
                s.warn(
                    "mailbox-skipped",
                    format!(
                        "mailbox {r}@{} has a name xPanel does not allow",
                        clip(&domain, 100)
                    ),
                    None,
                );
            }
        } else {
            s.mail_quota.insert(domain, parse_mail_quota(&t));
        }
        return Ok(());
    }
    if let Some((code, message)) = home_exclusion(rel)
        && !matches!(code, "cpanel-internal" | "cagefs-internal")
    {
        s.unstored.insert(rel.to_owned());
        s.recorded(|r| r.excluded(e.path, code));
        if matches!(rel, ".my.cnf" | "access-logs") {
            s.warn_once(code, code, message, Some(e.path));
        }
        return Ok(());
    }
    let prefix = format!("{}/homedir/", s.top);
    let linked = match (&e.kind, &e.link) {
        (Kind::Hardlink, Some(t)) => t.strip_prefix(&prefix).map(str::to_owned),
        _ => None,
    };
    if e.kind == Kind::Hardlink && linked.as_ref().is_none_or(|l| s.unstored.contains(l)) {
        // The target was excluded or skipped: linking to it would recreate it.
        s.unstored.insert(rel.to_owned());
        s.skipped += 1;
        s.warn(
            "hardlink-skipped",
            "hardlink to content that is not imported",
            Some(e.path),
        );
        return Ok(());
    }
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let folder = parent_dir(rel);
    if e.kind == Kind::File && name == ".leechprotect-conf" && !rel.starts_with("mail/") {
        // cPanel's settings for the folder move into the xPanel Leech Protection record.
        s.unstored.insert(rel.to_owned());
        s.recorded(|r| r.excluded(e.path, "leech-protection-settings"));
        if let Some(t) = text_of(s, body, LEECH_CONF_CAP, e.path)? {
            s.leech_conf.insert(folder, parse_leech_conf(&t));
        }
        return Ok(());
    }
    let mut replaced = if rel.starts_with("mail/") {
        None
    } else {
        s.panel_home(&e, body, sink.as_deref_mut())?
    };
    let filter = filters::cpanel_file(rel);
    if (filter.is_some()
        || (folder == ".autorespond" && s.responder_files.len() < MAX_RESPONDER_FILES))
        && e.kind == Kind::File
        && e.size <= RESPONDER_CAP
    {
        // cPanel's filters and autoresponders are read into the plan; their files stay in the home.
        let bytes = match replaced.take() {
            Some(bytes) => bytes,
            None => {
                let mut bytes = Vec::new();
                body.read_to_end(&mut bytes).map_err(unreadable)?;
                bytes
            }
        };
        if let Ok(text) = std::str::from_utf8(&bytes) {
            match filter {
                Some(mailbox) => s.filter_files.add_cpanel(mailbox, text),
                None => {
                    s.responder_files.insert(name.to_owned(), text.to_owned());
                }
            }
        }
        replaced = Some(bytes);
    }
    if name == ".htaccess"
        && let Some(read) = replaced.take()
    {
        match parse_leech_htaccess(&read) {
            LeechHtaccess::Unreadable => {
                s.warn("leech-protection-unreadable", format!("{folder} has a Leech Protection rule in a form this import does not read; set Leech Protection again after the import"), Some(e.path));
                replaced = Some(read);
            }
            LeechHtaccess::Rule {
                max_logins,
                redirect_url,
                content,
            } => {
                s.leech_rules
                    .insert(folder.clone(), (max_logins, redirect_url));
                replaced = Some(content);
            }
            LeechHtaccess::None => replaced = Some(read),
        }
    }
    if folder == source_php::SELECTOR_DIR && e.kind == Kind::File && e.size <= HTACCESS_CAP {
        let bytes = read_capped(body, HTACCESS_CAP)?.unwrap_or_default();
        s.php.note(name, &String::from_utf8_lossy(&bytes));
        replaced = Some(bytes);
    }
    if let Some(code) = error_page(&e).filter(|_| s.error_pages.len() < MAX_ERROR_PAGE_FOLDERS) {
        s.error_pages
            .entry(folder.clone())
            .or_default()
            .insert(code);
    }
    if e.kind == Kind::File {
        match rel {
            ".spamassassinenable" => s.spam.on = true,
            ".spamassassinboxenable" => s.spam.folder_on = true,
            ".spamassassin/user_prefs" if e.size <= RESPONDER_CAP => {
                let mut bytes = Vec::new();
                match replaced.take() {
                    Some(read) => bytes = read,
                    None => {
                        body.read_to_end(&mut bytes).map_err(unreadable)?;
                    }
                }
                s.spam.read(&String::from_utf8_lossy(&bytes));
                replaced = Some(bytes);
            }
            _ => {}
        }
        if let Some(folder) = repository_of(rel).filter(|_| s.repositories.len() < MAX_CRON_JOBS) {
            s.repositories.insert(folder.to_owned());
        }
    }
    s.note_inbox(&e);
    note_mail_store(s, rel);
    note_calendar(s, &e)?;
    let link = linked.or_else(|| e.link.clone());
    store_home(s, &e, link, replaced, body, sink)
}

const MAX_ERROR_PAGE_FOLDERS: usize = 2_000;

/// The status a file is cPanel's page for: `404.shtml` in a site's folder.
fn error_page(e: &HomeEntry<'_>) -> Option<u16> {
    let name = e.rel.rsplit('/').next()?.strip_suffix(".shtml")?;
    let code = name.parse().ok().filter(|c| (400..600).contains(c))?;
    (e.kind == Kind::File && name.len() == 3 && !e.rel.starts_with("mail/")).then_some(code)
}

/// Whether PHP reads a home path's settings: not in the mail store or the old panel's trash.
fn php_settings_apply(rel: &str) -> bool {
    !rel.starts_with("mail/") && !rel.starts_with(".trash/")
}

/// An `.htaccess` with its Passenger lines guarded. Apache here has no Passenger, and one unknown
/// line fails every page of the folder.
fn passenger_guarded(bytes: &[u8]) -> Option<Vec<u8>> {
    let is_line = |line: &[u8]| {
        line.trim_ascii_start()
            .get(..9)
            .is_some_and(|w| w.eq_ignore_ascii_case(b"Passenger"))
    };
    let mut out = Vec::with_capacity(bytes.len() + 64);
    let mut open = false;
    for line in bytes.split_inclusive(|b| *b == b'\n') {
        if is_line(line) != open {
            open = !open;
            if open {
                out.extend_from_slice(b"<IfModule mod_passenger.c>\n");
            } else {
                out.extend_from_slice(b"</IfModule>\n");
            }
        }
        out.extend_from_slice(line);
        if open && !line.ends_with(b"\n") {
            out.push(b'\n');
        }
    }
    if open {
        out.extend_from_slice(b"</IfModule>\n");
    }
    (out.len() != bytes.len()).then_some(out)
}

/// The body of an `.htaccess` as this server takes it: a full path of the source home names the
/// new one (a password file or an include it points at moved with the home), and PHP lines
/// Apache does not know here are guarded, their settings carried to the folder's `.user.ini`.
fn htaccess_for_here(
    s: &mut ReadState,
    e: &HomeEntry<'_>,
    replaced: Option<Vec<u8>>,
    body: &mut impl Read,
) -> Result<Option<Vec<u8>>> {
    let named = e.rel == ".htaccess" || e.rel.ends_with("/.htaccess");
    if !named || e.kind == Kind::Dir {
        return Ok(replaced);
    }
    let folder = e.rel.rsplit_once('/').map_or("", |(folder, _)| folder);
    if e.kind != Kind::File || e.size > HTACCESS_CAP {
        s.site_lines.remove(folder);
        s.closed_htaccess.insert(folder.to_owned());
        return Ok(replaced);
    }
    let mut bytes = match replaced {
        Some(bytes) => bytes,
        None => {
            let mut bytes = Vec::new();
            body.read_to_end(&mut bytes).map_err(unreadable)?;
            bytes
        }
    };
    for line in String::from_utf8_lossy(&bytes).lines() {
        let line = line.trim();
        let (name, value) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let value = value.trim().trim_matches('"');
        if name.eq_ignore_ascii_case("rewriteengine") && value.eq_ignore_ascii_case("on") {
            s.own_rewrites.insert(folder.to_owned());
        }
        if name.eq_ignore_ascii_case("authuserfile") {
            live::name_lost_passwords(s, folder, value);
        }
    }
    bytes = host_lines::prepend(s, folder, bytes);
    let new_home = formats::join(&s.new_home(), &s.old_home_place);
    if let Some(text) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|t| formats::rehome(t, &s.old_homes, &new_home))
    {
        s.warn_once(
            "htaccess-home",
            "htaccess-home-path",
            "the .htaccess files that named the old home folder by its full path name the new one here",
            None,
        );
        bytes = text.into_bytes();
    }
    if !php_settings_apply(e.rel) {
        return Ok(Some(bytes));
    }
    s.applications
        .htaccess(folder, &String::from_utf8_lossy(&bytes));
    if let Some(guarded) = passenger_guarded(&bytes) {
        bytes = guarded;
    }
    let named = |list: &mut Vec<String>, item: String| {
        if list.len() < PHP_NAMED {
            list.push(item);
        }
    };
    if s.of_cpanel() {
        bytes = php_handlers::note(s, folder, bytes);
    }
    match php_directives::guard(&bytes) {
        php_directives::Outcome::Unchanged => {}
        php_directives::Outcome::Ambiguous => named(&mut s.php_unread, e.rel.to_owned()),
        php_directives::Outcome::Guarded(g) => {
            bytes = g.content;
            if !g.carried.is_empty() || !g.not_carried.is_empty() {
                named(&mut s.php_guarded, e.rel.to_owned());
            }
            for line in g.not_carried {
                named(&mut s.php_not_carried, format!("{line} ({})", e.rel));
            }
            if !g.carried.is_empty() {
                let ini = s.php_ini.entry(parent_dir(e.rel)).or_default();
                ini.carried = g.carried;
                ini.mtime = e.mtime;
            }
        }
    }
    s.note_access(folder, &String::from_utf8_lossy(&bytes));
    Ok(Some(bytes))
}

/// The body of a text file of the home as this server takes it: a full path of the source home
/// names the new one, as after the conversion of a server.
fn text_for_here(
    s: &mut ReadState,
    e: &HomeEntry<'_>,
    replaced: Option<Vec<u8>>,
    body: &mut impl Read,
) -> Result<Option<Vec<u8>>> {
    let new_home = formats::join(&s.new_home(), &s.old_home_place);
    if e.kind != Kind::File
        || e.size >= live::TEXT_CAP
        || e.rel.starts_with("mail/")
        || s.old_homes.iter().all(|old| *old == new_home)
    {
        return Ok(replaced);
    }
    let mut bytes = match replaced {
        Some(bytes) => bytes,
        None => {
            let mut bytes = Vec::new();
            body.read_to_end(&mut bytes).map_err(unreadable)?;
            bytes
        }
    };
    let named = match rehome_file(&bytes, &s.old_homes, &new_home) {
        Rehomed::Same => return Ok(Some(bytes)),
        Rehomed::New(new) => {
            bytes = new;
            &mut s.home_named
        }
        Rehomed::Unsure => &mut s.home_left,
    };
    // The old panel's own data and statistics are no site's: their many names would hide the rest.
    let of_panel = [".cpanel/", "tmp/"].iter().any(|p| e.rel.starts_with(p));
    if !of_panel && named.len() < PHP_NAMED {
        named.push(e.rel.to_owned());
    }
    Ok(Some(bytes))
}

/// Stores a home entry and notes the folder of PHP code that opens with `<?`: with
/// `short_open_tag` off, which is PHP's own advice and this server's default, PHP sends such
/// code to the visitor as text, passwords in it included.
fn store_home(
    s: &mut ReadState,
    e: &HomeEntry<'_>,
    link: Option<String>,
    replaced: Option<Vec<u8>>,
    body: &mut impl Read,
    sink: Option<&mut Sink>,
) -> Result<()> {
    if e.kind == Kind::File
        && replaced.is_none()
        && e.size <= HTACCESS_CAP
        && e.rel.rsplit('/').next() == Some("config.php")
    {
        let mut own = Vec::new();
        body.read_to_end(&mut own).map_err(unreadable)?;
        let here = php_directives::moodle_folders(&own).unwrap_or_else(|| own.clone());
        return store_home(s, e, link, Some(here), &mut own.as_slice(), sink);
    }
    if e.kind == Kind::File && e.rel.ends_with(source_php::PHTML) {
        let folder = (source_php::PHTML, parent_dir(e.rel));
        *s.phtml.entry(folder).or_default() += 1;
    }
    if e.kind == Kind::File {
        s.applications.file(e.rel);
    }
    if e.kind == Kind::File
        && replaced.is_none()
        && e.size <= META_CAP
        && applications::is_wsgi(e.rel)
    {
        let mut own = Vec::new();
        body.read_to_end(&mut own).map_err(unreadable)?;
        s.applications.wsgi(e.rel, &String::from_utf8_lossy(&own));
        return store_entry(s, e, link, None, &mut own.as_slice(), sink);
    }
    if e.kind != Kind::File || e.size > SITE_CODE_CAP || !php_directives::is_site_code(e.rel) {
        return store_entry(s, e, link, replaced, body, sink);
    }
    let mut body = php_directives::PhpScan::new(body);
    store_entry(s, e, link, replaced, &mut body, sink)?;
    // A review stores nothing, so nobody has read the file yet.
    std::io::copy(&mut body, &mut std::io::sink()).map_err(unreadable)?;
    if let Some(encoder) = body.encoder() {
        *s.php_encoded
            .entry((encoder, parent_dir(e.rel)))
            .or_default() += 1;
    }
    let (connects, names_charset) = body.connection();
    if connects || names_charset {
        let seen = s.php_connects.entry(parent_dir(e.rel)).or_default();
        *seen = (seen.0 || connects, seen.1 || names_charset);
    }
    if body.short_tags() {
        let newest = s.php_short_tags.entry(parent_dir(e.rel)).or_default();
        *newest = e.mtime.max(*newest);
    }
    Ok(())
}

/// Counts a home entry and, when restoring, writes it into the staged home tar. `link` is a
/// symlink's target or a hardlink's path in the new home; `replaced` is a rewritten file body.
fn store_entry(
    s: &mut ReadState,
    e: &HomeEntry<'_>,
    link: Option<String>,
    replaced: Option<Vec<u8>>,
    body: &mut impl Read,
    sink: Option<&mut Sink>,
) -> Result<()> {
    s.blocks += match e.kind {
        Kind::Dir => 1,
        _ => e.size.div_ceil(4096),
    };
    match e.kind {
        Kind::Dir => s.directories += 1,
        Kind::Symlink => {
            s.symlinks += 1;
            let dir = e.rel.rsplit_once('/').map_or("", |(dir, _)| dir);
            if let Some(to) = link.as_deref().and_then(|to| resolve_link(dir, to)) {
                s.home_links.insert(e.rel.to_owned(), to);
            }
        }
        _ => s.files += 1,
    }
    s.bytes += e.size;
    let replaced = htaccess_for_here(s, e, replaced, body)?;
    let mut replaced = subscriptions_on_disk(e, replaced, body)?;
    let user_ini = e.kind == Kind::File
        && (e.rel == ".user.ini" || e.rel.ends_with("/.user.ini"))
        && php_settings_apply(e.rel);
    if user_ini {
        s.user_ini_bytes += e.size;
    }
    let merged = user_ini && e.size <= HTACCESS_CAP && s.user_ini_bytes <= USER_INI_HELD_CAP;
    if user_ini && !merged {
        s.php_ini.entry(parent_dir(e.rel)).or_default().unmerged = true;
    }
    if let Some(r) = s.recorder.clone() {
        let link = link.as_deref();
        if merged {
            // What the folder's own file sets stays when settings are added to it.
            let mut own = Vec::new();
            body.read_to_end(&mut own).map_err(unreadable)?;
            s.php_ini.entry(parent_dir(e.rel)).or_default().held =
                Some((e.mode & 0o777, e.mtime, own.clone()));
            return live::lock(&r).stored(s, e, link, replaced.as_deref(), &mut own.as_slice());
        }
        return live::lock(&r).stored(s, e, link, replaced.as_deref(), body);
    }
    replaced = text_for_here(s, e, replaced, body)?;
    // Named at the review already, when nothing is written yet.
    if e.mode & 0o7000 != 0 {
        s.warn_once(
            "special-mode-bits",
            "special-mode-bits",
            "files or folders with setuid, setgid or sticky bits are imported without those bits",
            None,
        );
    }
    let Some(sink) = sink else {
        return Ok(());
    };
    let (dest, mode) = match sink.inbox_path(s, e) {
        Some(destination) if e.kind == Kind::Dir => (destination, 0o700),
        Some(destination) => (destination, 0o600),
        None => (sink.destination(s, e.rel)?, e.mode & 0o777),
    };
    if let Some(placed) = &mut sink.placed {
        placed.push(home_list::Placed {
            place: e.mtime,
            dest,
            link,
        });
        return Ok(());
    }
    if merged && dest == e.rel {
        // Written once, at the end of the home, with what the folder's `.htaccess` carried.
        let bytes = match replaced.take() {
            Some(bytes) => bytes,
            None => {
                let mut bytes = Vec::new();
                body.read_to_end(&mut bytes).map_err(unreadable)?;
                bytes
            }
        };
        s.unstored.insert(e.rel.to_owned());
        s.php_ini.entry(parent_dir(e.rel)).or_default().held = Some((mode, e.mtime, bytes));
        return Ok(());
    }
    let rel = names::on_disk(&dest);
    let link = match (e.kind, link) {
        (Kind::Hardlink, Some(path)) => Some(sink.destination(s, &path)?),
        (_, link) => link,
    };
    let mut h = tar::Header::new_gnu();
    h.set_mode(mode);
    h.set_mtime(e.mtime);
    h.set_size(0);
    let w = &mut sink.home;
    match e.kind {
        Kind::Dir => {
            h.set_entry_type(EntryType::Directory);
            // As tar itself writes it: its messages then tell a folder from a file.
            w.append_data(
                &mut h,
                names::on_disk(&format!("{dest}/")),
                std::io::empty(),
            )
        }
        Kind::Symlink | Kind::Hardlink => {
            let target = link.unwrap_or_default();
            h.set_entry_type(if e.kind == Kind::Symlink {
                EntryType::Symlink
            } else {
                EntryType::Link
            });
            w.append_link(&mut h, rel, names::on_disk(&target))
        }
        Kind::File => {
            h.set_entry_type(EntryType::Regular);
            match replaced {
                Some(bytes) => {
                    h.set_size(bytes.len() as u64);
                    w.append_data(&mut h, rel, bytes.as_slice())
                }
                None => {
                    h.set_size(e.size);
                    w.append_data(&mut h, rel, body)
                }
            }
        }
    }
    .map_err(io_err)
}

fn on_meta_file(
    s: &mut ReadState,
    rel: &str,
    path: &str,
    body: &mut impl Read,
    sink: Option<&mut Sink>,
) -> Result<()> {
    let seg: Vec<&str> = rel.split('/').collect();
    let (dir, name) = (seg[0], seg.get(1).copied().unwrap_or(""));
    let flat = seg.len() == 2;
    if rel == "mysql.sql" {
        s.grants = text_of(s, body, GRANTS_CAP, path)?;
        return Ok(());
    }
    if rel == "mysql.sql-auth.json" {
        s.db_auth = text_of(s, body, GRANTS_CAP, path)?;
        return Ok(());
    }
    if dir == "mysql" && flat {
        let Some(db) = name.strip_suffix(".sql") else {
            // cPanel writes this file first, then the dump.
            if let Some(db) = name.strip_suffix(".create") {
                s.dumped.insert(db.to_owned());
            }
            return Ok(());
        };
        if !formats::is_db_name(db) {
            s.warn(
                "database-skipped",
                format!("database dump {} has an unsupported name", clip(name, 80)),
                Some(path),
            );
            return Ok(());
        }
        return stage_dump(s, db, path, body, sink);
    }
    if dir == "dnszones" && flat {
        if let Some(zone) = name.strip_suffix(".db")
            && let Some(t) = text_of(s, body, META_CAP, path)?
        {
            s.zones.insert(zone.to_ascii_lowercase(), t);
        }
        return Ok(());
    }
    if dir == "userdata" && flat {
        let n = name.to_ascii_lowercase();
        // cPanel names the file of `*.<domain>` either way.
        let n = match n.strip_prefix("_wildcard_.") {
            Some(base) => format!("*.{base}"),
            None => n,
        };
        if let Some(site) = n.strip_suffix(".php-fpm.yaml") {
            let text = text_of(s, body, META_CAP, path)?.unwrap_or_default();
            let limits = s.php.note_pool(site, &text);
            if !limits.is_empty() {
                s.warn("php-settings-not-carried", pool_notice(site, &limits), None);
            }
            return Ok(());
        }
        let domain_file = is_domain(n.strip_prefix("*.").unwrap_or(&n));
        if name != "main" && !domain_file {
            return Ok(());
        }
        let Some(t) = text_of(s, body, META_CAP, path)? else {
            return Ok(());
        };
        if name == "applications.json" {
            s.applications.registered(&t);
            return Ok(());
        }
        // cPanel's own cache of the files beside it, and what its Rails applications answered to:
        // the web server files it made say the same.
        if matches!(name, "cache.json" | "ruby-on-rails-rewrites.db") {
            return Ok(());
        }
        let parsed = if name == "main" {
            parse_userdata_main(&t).map(|m| s.main = Some(m))
        } else {
            parse_userdata_domain(&t).map(|d| {
                // Wherever the home lies: a path of it may stand in a task or a link.
                if let Some(home) = &d.homedir
                    && home.starts_with('/')
                    && home.ends_with(&format!("/{}", s.source_user))
                    && !s.old_homes.contains(home)
                {
                    s.old_homes.push(home.clone());
                }
                s.userdata.insert(n, d);
            })
        };
        if let Err(e) = parsed {
            s.warn("userdata-unreadable", format!("{name}: {e}"), Some(path));
        }
        return Ok(());
    }
    if dir == "cp" && flat {
        if name != s.source_user {
            s.warn(
                "cp-file-ignored",
                format!("cp/{} does not match the account", clip(name, 32)),
                Some(path),
            );
            return Ok(());
        }
        if let Some(t) = text_of(s, body, META_CAP, path)? {
            s.cp = Some(parse_cp_user_file(&t));
        }
        return Ok(());
    }
    if (dir == "va" || dir == "vf") && flat {
        let Some(t) = text_of(s, body, META_CAP, path)? else {
            return Ok(());
        };
        if dir == "va" {
            s.valiases.insert(name.to_ascii_lowercase(), t);
        } else {
            let rules = t
                .lines()
                .filter(|l| !l.trim().is_empty() && !l.trim().starts_with('#'))
                .count();
            if rules > 0 {
                s.vfilters.insert(name.to_ascii_lowercase(), rules);
            }
        }
        return Ok(());
    }
    if dir == "apache_tls" && flat && is_domain(&name.to_ascii_lowercase()) {
        // The installed pair of a site: its key, then the certificate and its chain.
        match read_capped(body, PEM_CAP)? {
            Some(b) => {
                s.holds(b.len())?;
                let (key, chain) = installed_pair(&String::from_utf8_lossy(&b));
                s.keys.insert(format!("{rel}.key"), key);
                s.certs.insert(rel.to_owned(), chain);
            }
            None => s.warn(
                "ssl-file-too-large",
                format!("{rel} is too large for a PEM file"),
                Some(path),
            ),
        }
        return Ok(());
    }
    if rel == "ips/related_ips" {
        let text = text_of(s, body, META_CAP, path)?.unwrap_or_default();
        s.related_ips = text
            .lines()
            .filter_map(|l| {
                let l = l.trim();
                l.parse::<std::net::Ipv6Addr>()
                    .ok()
                    .and_then(|a| a.to_ipv4_mapped())
                    .or_else(|| l.parse().ok())
            })
            .map(|a| a.to_string())
            .take(16)
            .collect();
        return Ok(());
    }
    if dir == "apache_tls" || dir == "ips" {
        return Ok(());
    }
    if (dir == "sslcerts" || dir == "sslkeys") && flat {
        match read_capped(body, PEM_CAP)? {
            Some(b) => {
                s.holds(b.len())?;
                let pem = String::from_utf8_lossy(&b).into_owned();
                if dir == "sslcerts" {
                    s.certs.insert(rel.to_owned(), pem);
                } else {
                    s.keys.insert(rel.to_owned(), pem);
                }
            }
            None => s.warn(
                "ssl-file-too-large",
                format!("{rel} is too large for a PEM file"),
                Some(path),
            ),
        }
        return Ok(());
    }
    if rel == "quota" {
        s.quota = text_of(s, body, QUOTA_CAP, path)?;
        return Ok(());
    }
    if rel == "shadow" {
        s.account_shadow = text_of(s, body, META_CAP, path)?;
        return Ok(());
    }
    if dir == "cron" && flat && name == s.source_user {
        s.cron = text_of(s, body, META_CAP, path)?;
        return Ok(());
    }
    if dir == "cron" {
        s.warn_once(
            "cron",
            "cron-not-imported",
            format!(
                "{} does not belong to the account and was not imported",
                clip(rel, 80)
            ),
            Some(path),
        );
        return Ok(());
    }
    // Mailman's lists, those of a suspended account in `mms`; `mma` holds their old messages.
    if (dir == "mm" || dir == "mms") && seg.len() == 3 {
        let list = s.mailman.entry(name.to_owned()).or_default();
        if seg[2] == "config.pck" {
            let file = read_capped(body, META_CAP)?.unwrap_or_default();
            *list = mailing_lists::List::of_mailman(&file);
            s.holds(file.len())?;
        }
        return Ok(());
    }
    if matches!(dir, "mm" | "mms" | "mma") {
        return Ok(());
    }
    if rel == "proftpdpasswd" {
        s.ftp = text_of(s, body, META_CAP, path)?;
        return Ok(());
    }
    if dir == "ftp" {
        s.warn_once(
            "ftp",
            "ftp-accounts-not-imported",
            "FTP accounts are not imported; recreate them",
            Some(path),
        );
        return Ok(());
    }
    if let Some(domain) = rel.strip_prefix("domainkeys/private/")
        && crate::ports::is_valid_domain_name(domain).is_ok()
    {
        if let Some(pem) =
            text_of(s, body, META_CAP, path)?.filter(|t| t.contains("PRIVATE KEY-----"))
        {
            s.dkim.insert(
                domain.to_ascii_lowercase(),
                (CPANEL_DKIM_SELECTOR.to_owned(), pem),
            );
        }
        return Ok(());
    }
    if dir == "domainkeys" {
        return Ok(());
    }
    if rel == "shell" {
        s.shell = text_of(s, body, QUOTA_CAP, path)?.map(|t| clip(t.trim(), 200));
        return Ok(());
    }
    if rel == "meta/hostname" {
        s.source_hostname =
            text_of(s, body, META_CAP, path)?.map(|t| t.trim().to_ascii_lowercase());
        return Ok(());
    }
    if dir == "vad" && flat {
        if let Some((_, to)) = text_of(s, body, META_CAP, path)?
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once(':'))
            .find(|(from, _)| from.trim().eq_ignore_ascii_case(name))
        {
            s.domain_forwards.insert(
                name.to_ascii_lowercase(),
                to.trim().trim_start_matches('@').to_ascii_lowercase(),
            );
        }
        return Ok(());
    }
    if dir == "team" || dir == "authnlinks" {
        s.warn_once(
            dir,
            "logins-not-imported",
            if dir == "team" {
                "the account's team users are not imported; give each person a login again"
            } else {
                "the sign-in through another service that the account linked is not imported; link it again"
            },
            Some(path),
        );
        return Ok(());
    }
    if IGNORED_TOP.contains(&dir) {
        return Ok(());
    }
    s.warn_once(
        &format!("top:{dir}"),
        "unsupported-item",
        format!("{} is not imported", clip(dir, 80)),
        Some(path),
    );
    Ok(())
}

/// Streams one SQL dump: its size and digest go into the plan, and with a sink its bytes go to
/// the root-only dump folder as `<db>.sql`. `db` is a checked database name.
/// What the statements of a dump hold that is loaded differently here. Rows of data are not
/// read: a row may be far longer than any statement.
#[derive(Default)]
struct DumpScan {
    line: Vec<u8>,
    /// Bytes of the line so far, also of an overlong one.
    length: u64,
    overlong: bool,
    definers: bool,
    collations: bool,
    /// `SET NAMES` of a client that carries no 4-byte character, and a table that may hold some.
    narrow: bool,
    wide: bool,
    /// mysqldump's opening comment, which `--skip-comments` leaves out with the two below.
    header: bool,
    /// The comments `--routines` and `--events` write even for a database that has none.
    routines: bool,
    events: bool,
    /// The routines the login of the dump might not read, as mysqldump names them.
    unread: Vec<String>,
    /// A `CREATE EVENT`, as mysqldump writes it (`/*!50106 CREATE*/ ... EVENT ... ON SCHEDULE`).
    scheduled: bool,
}

impl DumpScan {
    const LINE_MAX: usize = 64 * 1024;

    fn statement(&mut self) {
        let line = std::mem::take(&mut self.line);
        if [&b"INSERT "[..], b"REPLACE ", b"("]
            .iter()
            .any(|row| line.starts_with(row))
        {
            return;
        }
        let has = |word: &[u8]| line.windows(word.len()).any(|w| w == word);
        self.definers |= has(b"DEFINER=") || has(b"DEFINER =");
        self.collations |= has(b"_uca1400_") || has(b"_0900_");
        self.narrow |= has(b" SET NAMES utf8 */") || has(b" SET NAMES utf8mb3 */");
        self.wide |= has(b" CHARSET=utf8mb4") || has(b" CHARACTER SET utf8mb4 ");
        self.header |= line.starts_with(b"-- MySQL dump ") || line.starts_with(b"-- MariaDB dump ");
        self.routines |= line.starts_with(b"-- Dumping routines for database ");
        self.events |= line.starts_with(b"-- Dumping events for database ");
        if let Some(name) = line.strip_prefix(b"-- insufficient privileges to SHOW CREATE ") {
            self.unread
                .push(String::from_utf8_lossy(name).replace('`', ""));
        }
        self.scheduled |= (line.starts_with(b"/*!50106 CREATE") || line.starts_with(b"CREATE "))
            && has(b" EVENT ")
            && has(b" ON SCHEDULE ");
    }

    fn feed(&mut self, mut chunk: &[u8]) {
        while let Some(end) = chunk.iter().position(|b| *b == b'\n') {
            self.length = 0;
            if !std::mem::take(&mut self.overlong) {
                self.line.extend_from_slice(&chunk[..end]);
                self.statement();
            }
            chunk = &chunk[end + 1..];
        }
        self.length += chunk.len() as u64;
        if !self.overlong {
            self.line.extend_from_slice(chunk);
            if self.line.len() > Self::LINE_MAX {
                self.statement();
                self.overlong = true;
            }
        }
    }
}

fn stage_dump(
    s: &mut ReadState,
    db: &str,
    path: &str,
    body: &mut impl Read,
    sink: Option<&mut Sink>,
) -> Result<()> {
    let mut out = match &sink {
        Some(k) => Some(
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(k.sql_dir.join(format!("{db}.sql")))
                .map_err(io_err)?,
        ),
        None => None,
    };
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    let mut scan = DumpScan::default();
    let mut look_at = 0;
    loop {
        let n = body.read(&mut buf).map_err(unreadable)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        scan.feed(&buf[..n]);
        // The load holds a statement whole.
        if scan.length > STATEMENT_CAP {
            return Err(invalid(format!(
                "the dump of {} has a line longer than MariaDB takes",
                clip(db, 100)
            )));
        }
        // The packed size of an archive says little about its dumps.
        if let Some(k) = sink.as_ref().filter(|_| total >= look_at) {
            needs_room(&k.sql_dir, ROOM_STEP)?;
            look_at = total + ROOM_STEP;
        }
        total += n as u64;
        if let Some(f) = out.as_mut() {
            std::io::Write::write_all(f, &buf[..n]).map_err(io_err)?;
        }
    }
    scan.feed(b"\n");
    if scan.definers {
        s.warn(
            "database-definers",
            format!("{db}: its views, routines, triggers and events run as this database's own definer user here, not as the user the source names"),
            Some(path),
        );
    }
    if scan.collations {
        s.warn(
            "database-collations",
            format!("{db}: it uses collations of a newer MariaDB or MySQL; where this server lacks one, the nearest it has is used"),
            Some(path),
        );
    }
    if scan.narrow && scan.wide {
        s.warn(
            "database-characters",
            format!("{db}: the source dumped it as utf8, which has no emoji or other 4-byte characters: any it held are question marks here. Dump it there again with --default-character-set=utf8mb4 and import that file"),
            Some(path),
        );
    }
    // Only a dump with its comments tells whether the source left these out.
    let lacks = match (scan.header, scan.routines, scan.events) {
        (false, ..) | (true, true, true) => None,
        (true, false, false) => Some(format!(
            "{db}: the source dumped it without its functions, procedures and events; if it had any, create them again here"
        )),
        (true, false, true) => Some(format!(
            "{db}: the source dumped it without its functions and procedures; if it had any, create them again here"
        )),
        (true, true, false) => Some(format!(
            "{db}: the source dumped it without its events; if it had any, create them again here"
        )),
    };
    if !scan.unread.is_empty() {
        let count = scan.unread.len();
        let names = clip(&scan.unread.join(", "), 400);
        s.warn(
            "database-objects-not-dumped",
            format!("{db}: the source's login may not read {count} of its functions and procedures: {names}; create them again here"),
            Some(path),
        );
    }
    if let Some(message) = lacks {
        s.warn("database-objects-not-dumped", message, Some(path));
    }
    s.sql.insert(
        db.to_owned(),
        SqlRef {
            archive_path: path.to_owned(),
            size: total,
            sha256: hex_lower(&hash.finalize()),
            events: scan.scheduled,
            live: None,
        },
    );
    Ok(())
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A chosen certificate: its archive paths and PEM text, kept only for restore.
#[derive(Debug, Clone)]
pub struct CertificateChoice {
    pub names: Vec<String>,
    /// The domain of the account it is installed on; None when it names none of them itself.
    pub domain: Option<String>,
    pub not_after: String,
    /// The authority that signed it, as its organisation or common name.
    pub issuer: Option<String>,
    /// Signed by an authority that renews through ACME (Let's Encrypt, ZeroSSL, Google Trust
    /// Services, Buypass, Sectigo's ACME): AutoSSL renews it here.
    pub acme: bool,
    pub cert_pem: String,
    pub key_pem: Option<String>,
}

/// The plan, and what restore needs beyond it.
#[derive(Debug, Clone)]
pub struct ReadResult {
    pub plan: Value,
    pub unmapped: Vec<Value>,
    pub certificates: Vec<CertificateChoice>,
    /// DKIM selector and private key of each of the account's domains; never part of the plan.
    pub dkim: BTreeMap<String, (String, String)>,
    /// Each `.user.ini` the restore writes after the home; never part of the plan.
    pub user_ini: Vec<UserIniFile>,
}

impl ReadResult {
    /// Adds a notice to a plan that is read already; `tag` says what became of the item.
    fn note(&mut self, tag: &str, code: &str, said: impl Into<Notice>) {
        let notice = said.into().json(code);
        let mut item = notice.clone();
        item["tag"] = json!(tag);
        self.unmapped.push(item);
        if let Some(warnings) = self.plan["warnings"].as_array_mut() {
            warnings.push(notice);
        }
    }
}

/// Streams a cPanel account archive once. Traversal, absolute names, writes through links and
/// hardlinks out of the home refuse the whole archive; symlinks leaving the home and device
/// nodes are skipped and reported. With a sink, the home and the SQL dumps are staged.
pub fn read_archive(
    source: impl Read,
    target_username: Option<&str>,
    limits: Limits,
    mut sink: Option<&mut Sink>,
    now_iso: &str,
) -> Result<ReadResult> {
    if let Some(t) = target_username {
        v::validate_username(t)?;
    }
    let (site_php, site_lines) = sink
        .as_mut()
        .map(|sink| {
            (
                std::mem::take(&mut sink.site_php),
                std::mem::take(&mut sink.site_lines),
            )
        })
        .unwrap_or_default();
    let mut s = ReadState {
        site_php,
        site_lines,
        ..ReadState::default()
    };
    // A fetched account is pkgacct's archive followed by its home as a second gzip part;
    // `pkgacct --nocompress` writes a plain tar.
    let mut decoded = tar_links::LinkSizes::new(formats::unpacked(source)?);
    let outer: &mut dyn Read = &mut decoded;
    let mut archive = tar::Archive::new(outer);
    archive.set_ignore_zeros(true);
    walk(
        &mut archive,
        false,
        &mut s,
        &mut (0, 0),
        limits,
        target_username,
        &mut sink,
    )?;
    if s.top.is_empty() {
        return Err(invalid("the archive is empty"));
    }
    let read = finalize(s, now_iso)?;
    if let Some(sink) = sink {
        sink.store_user_ini(&read.user_ini)?;
    }
    Ok(read)
}

/// The in-place read of an account in pkgacct's layout: `tree.settings` holds its records as
/// pkgacct lays them out, without the home or a dump; the home is walked where it lies and the
/// databases come from the running server. `server` holds what the server says of the account
/// outside its records: its PHP (`php`), its mail (`mail`) and the web server files its
/// administrator wrote (`webFiles`, each with its text).
fn read_live(
    mut s: ReadState,
    tree: &live::Tree,
    server: &Value,
    limits: Limits,
    now_iso: &str,
) -> Result<ReadResult> {
    // The administrator's lines go before the `.htaccess` of their sites, and only a whole read
    // knows which folder is whose: an account with such files is read twice.
    if server["webFiles"].as_array().is_some_and(|f| !f.is_empty()) {
        let first = ReadState {
            old_homes: s.old_homes.clone(),
            home_base: s.home_base.clone(),
            shell: s.shell.clone(),
            server_php: s.server_php.clone(),
            ..ReadState::default()
        };
        let mut read = walk_live(first, tree, limits, now_iso)?;
        host_lines::settle(&mut read, &server["webFiles"]);
        if let Some(lines) = read.plan["siteLines"].as_array() {
            s.site_lines = host_lines::parse(lines)?;
        }
    }
    let mut read = walk_live(s, tree, limits, now_iso)?;
    source_php::settle(&mut read, &server["php"]);
    mail_route::settle(&mut read, &server["mail"]);
    host_lines::settle(&mut read, &server["webFiles"]);
    Ok(read)
}

/// One walk over the records, the home and the databases of [`read_live`].
fn walk_live(
    mut s: ReadState,
    tree: &live::Tree,
    limits: Limits,
    now_iso: &str,
) -> Result<ReadResult> {
    let mut settings: &[u8] = &tree.settings;
    let outer: &mut dyn Read = &mut settings;
    walk(
        &mut tar::Archive::new(outer),
        false,
        &mut s,
        &mut (0, 0),
        limits,
        None,
        &mut None,
    )?;
    if s.top.is_empty() {
        return Err(invalid("the account has no records"));
    }
    s.home_seen = true;
    tree.walk(limits, &mut |e, body| {
        let Some(mut body) = body else {
            live::refuse(&mut s, e);
            return Ok(());
        };
        live::visit(&mut s, e);
        let link = match e.entry.kind {
            Kind::Symlink => {
                let raw = e.entry.link.clone().unwrap_or_default();
                match home_symlink(&mut s, &e.entry.path, &e.rel, raw) {
                    Some(target) => Some(target),
                    None => return Ok(()),
                }
            }
            _ => None,
        };
        let entry = HomeEntry {
            kind: e.entry.kind,
            path: &e.entry.path,
            rel: &e.rel,
            mode: e.entry.mode,
            mtime: e.entry.mtime,
            size: e.entry.size,
            link,
        };
        on_home(&mut s, entry, &mut body, None)
    })?;
    live::name_refused(&mut s);
    tree.lend_databases(&mut s);
    finalize(s, now_iso)
}

/// The name an entry of the nested home archive would have in an inline `homedir/`.
fn home_name(raw: &[u8], top: Option<&str>) -> Vec<u8> {
    match top {
        // An absolute name stays as it is, and is refused like any other.
        Some(top) if !raw.starts_with(b"/") => [format!("{top}/homedir/").as_bytes(), raw].concat(),
        _ => raw.to_vec(),
    }
}

/// One pass over a tar stream: the account archive, or (`home`) the `homedir.tar` inside it.
fn walk(
    archive: &mut tar::Archive<&mut dyn Read>,
    home: bool,
    s: &mut ReadState,
    seen: &mut (u64, u64),
    limits: Limits,
    target_username: Option<&str>,
    sink: &mut Option<&mut Sink>,
) -> Result<()> {
    for entry in archive.entries().map_err(unreadable)? {
        let mut entry = entry.map_err(unreadable)?;
        // A packed home is counted by its own entries, not by the tar that carries them.
        let packed_home = !home
            && !s.top.is_empty()
            && *entry.path_bytes() == *format!("{}/homedir.tar", s.top).as_bytes();
        seen.0 += 1;
        if !packed_home {
            seen.1 += entry.size();
        }
        if seen.0 > limits.max_entries || seen.1 > limits.max_total_bytes {
            return Err(xpanel_err(
                ErrorCode::LimitExceeded,
                format!(
                    "the archive exceeds the import limits of {} entries or {} bytes",
                    limits.max_entries, limits.max_total_bytes
                ),
            ));
        }
        let kind = match entry.header().entry_type() {
            EntryType::Regular | EntryType::Continuous => Kind::File,
            EntryType::Directory => Kind::Dir,
            EntryType::Symlink => Kind::Symlink,
            EntryType::Link => Kind::Hardlink,
            EntryType::XGlobalHeader => continue,
            other => {
                let raw = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
                let (code, reason) =
                    if matches!(other, EntryType::Char | EntryType::Block | EntryType::Fifo) {
                        ("special-file", "device and FIFO entries are never imported")
                    } else {
                        ("unsupported-type", "this tar entry type is not imported")
                    };
                s.skip(&raw, code, reason);
                continue;
            }
        };
        let named = home_name(&entry.path_bytes(), home.then_some(s.top.as_str()));
        let Some(path) = clean_path(&named)? else {
            continue;
        };
        if s.top.is_empty() {
            let (top, user, format) = detect_top(&path)?;
            // Named before the home streams: a name nobody can be given here fails first.
            s.target = formats::target_name(s, &user, target_username)?;
            // cPanel keeps homes below /home, or /home2 and on where the server has more disks.
            // The in-place read names the home where it lies, wherever that is.
            let live = std::mem::take(&mut s.old_homes);
            s.old_homes = std::iter::once(format!("/home/{user}"))
                .chain((2..=9).map(|n| format!("/home{n}/{user}")))
                .chain(live)
                .collect();
            s.top = top;
            s.source_user = user;
            s.format = format;
        }
        if kind == Kind::File {
            crate::job_progress::item(Some(&path));
        }
        let top = s.top.clone();
        if path != top && !path.starts_with(&format!("{top}/")) {
            return Err(invalid(format!(
                "archive entry {} is outside {top}/",
                clip(&path, 200)
            )));
        }
        let mut prefix = String::new();
        for seg in path.split('/') {
            if !prefix.is_empty() && s.links.contains(&prefix) {
                return Err(invalid(format!(
                    "archive entry {} is written through a link; nothing was imported",
                    clip(&path, 200)
                )));
            }
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(seg);
        }
        let rel = if path == top {
            String::new()
        } else {
            path[top.len() + 1..].to_owned()
        };
        let in_home = rel.starts_with("homedir/");
        let mut link = None;
        if matches!(kind, Kind::Symlink | Kind::Hardlink) {
            s.links.insert(path.clone());
            let target = entry.link_name_bytes().unwrap_or_default().into_owned();
            if kind == Kind::Hardlink {
                let t = home_name(&target, home.then_some(s.top.as_str()));
                let t = clean_path(&t)?.unwrap_or_default();
                if !t.starts_with(&format!("{top}/homedir/")) || !in_home {
                    return Err(invalid(format!(
                        "hardlink {} leaves the account home; nothing was imported",
                        clip(&path, 200)
                    )));
                }
                link = Some(t);
            } else if in_home {
                let home_rel = &rel["homedir/".len().min(rel.len())..];
                let Some(target) = home_symlink(s, &path, home_rel, names::text(&target)) else {
                    continue;
                };
                link = Some(target);
            }
        }
        // A home that is packed as a link holds nothing.
        s.home_seen |= (rel == "homedir" && kind == Kind::Dir) || in_home || packed_home;
        if rel.is_empty() || rel == "homedir" {
            continue;
        }
        if packed_home && kind == Kind::File {
            // pkgacct packs the home as a tar of its own: its entries are read as `homedir/`.
            let mut links = tar_links::LinkSizes::new(&mut entry);
            let inner: &mut dyn Read = &mut links;
            walk(
                &mut tar::Archive::new(inner),
                true,
                s,
                seen,
                limits,
                target_username,
                sink,
            )?;
            continue;
        }
        if in_home {
            let header = entry.header();
            let e = HomeEntry {
                kind,
                path: &path,
                rel: &rel["homedir/".len()..],
                mode: header.mode().unwrap_or(0o644),
                mtime: header.mtime().unwrap_or(0),
                size: entry.size(),
                link,
            };
            on_home(s, e, &mut entry, sink.as_deref_mut())?;
            continue;
        }
        if rel == "psql" || (rel.starts_with("psql/") && kind == Kind::Dir) {
            // An empty psql folder is in every archive; only a dump in it is a database.
            continue;
        }
        if let Some(name) = rel.strip_prefix("psql/") {
            s.postgresql
                .extend(name.strip_suffix(".tar").map(str::to_owned));
            continue;
        }
        match kind {
            Kind::Dir => continue,
            Kind::File => {}
            _ => {
                s.warn(
                    "link-ignored",
                    "links outside homedir are ignored",
                    Some(&path),
                );
                continue;
            }
        }
        on_meta_file(s, &rel, &path, &mut entry, sink.as_deref_mut())?;
    }
    Ok(())
}

/// The target a symlink below the home keeps here: one into a source home folder is written
/// relative to its folder. None when it is left out: excluded with its path, or pointing outside
/// the home (skipped and named). `path` is the link's archive path below `<top>/homedir`.
fn home_symlink(s: &mut ReadState, path: &str, home_rel: &str, target: String) -> Option<String> {
    let home_root = format!("{}/homedir", s.top);
    let link_dir = home_rel.rsplit_once('/').map_or("", |(d, _)| d);
    let target = link_into_home(&target, s, link_dir).unwrap_or(target);
    let resolved = (!target.starts_with('/') && !has_control(&target))
        .then(|| resolve_link(&parent_dir(path), &target))
        .flatten();
    if let Some((code, message)) = home_exclusion(home_rel) {
        // Excluded anyway: its target does not matter.
        s.unstored.insert(home_rel.to_owned());
        s.recorded(|r| r.excluded(path, code));
        s.warn_once(code, code, message, Some(path));
        return None;
    }
    if !resolved.is_some_and(|r| r == home_root || r.starts_with(&format!("{home_root}/"))) {
        s.skip(
            path,
            "symlink-escape",
            "the symlink points outside the account home",
        );
        return None;
    }
    Some(target)
}

// --- Plan ---------------------------------------------------------------------------------------

/// cPanel limit keys and the plan count each one sets here.
pub(crate) const CAPS: &[(&str, &str)] = &[
    ("MAXADDON", "addonDomains"),
    ("MAXPARK", "aliasDomains"),
    ("MAXSUB", "subdomains"),
    ("MAXPOP", "mailboxes"),
    ("MAXSQL", "databases"),
    ("MAXFTP", "ftpAccounts"),
    ("MAXLST", "mailingLists"),
];

pub(crate) fn limit_of(raw: Option<&str>) -> Option<Value> {
    let t = raw?.trim();
    if t.eq_ignore_ascii_case("unlimited") {
        return Some(json!("unlimited"));
    }
    (t.len() <= 12)
        .then(|| t.parse::<u64>().ok())
        .flatten()
        .map(|n| json!(n))
}

fn mb_of(bytes: u64) -> Value {
    if bytes == 0 {
        json!("unlimited")
    } else {
        json!(bytes.div_ceil(MB))
    }
}

pub(crate) fn is_plan_name(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 64
        && p.as_bytes()[0].is_ascii_alphanumeric()
        && p.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" _.-".contains(&b))
}

fn primary_domain_of(s: &ReadState) -> Result<String> {
    s.main
        .as_ref()
        .and_then(|m| m.main_domain.clone())
        .or_else(|| {
            s.cp.as_ref()
                .and_then(|cp| cp_domains(cp).into_iter().next())
        })
        .filter(|d| is_domain(d))
        .ok_or_else(|| invalid("the archive has no valid main domain"))
}

fn build_account(s: &mut ReadState, primary: &str) -> Value {
    let cp = s.cp.clone().unwrap_or_default();
    let mut values = cp.clone();
    if let Some(q) = &s.quota {
        values.insert("QUOTA".to_owned(), q.trim().to_owned());
    }
    formats::note_limits(
        s,
        &values,
        &[
            ("QUOTA", Some("diskMb")),
            ("BWLIMIT", Some("bandwidthMbMonth")),
            ("MAXADDON", Some("addonDomains")),
            ("MAXPARK", Some("aliasDomains")),
            ("MAXSUB", Some("subdomains")),
            ("MAXPOP", Some("mailboxes")),
            ("MAXSQL", Some("databases")),
            ("MAXFTP", Some("ftpAccounts")),
            ("MAXLST", Some("mailingLists")),
            ("MAX_EMAIL_PER_HOUR", None),
            ("MAX_DEFER_FAIL_PERCENTAGE", None),
            ("MAX_EMAILACCT_QUOTA", None),
            ("MAXPASSENGERAPPS", None),
            ("FEATURELIST", None),
        ],
    );
    formats::note_features(
        s,
        &cp,
        &[("HASCGI", None), ("HASDKIM", None), ("HASSPF", None)],
        |v| v == "1",
    );
    s.source_owner = cp.get("OWNER").map(|o| clip(o.trim(), 64));
    let mut caps = serde_json::Map::new();
    for (key, cap) in CAPS {
        if let Some(l) = limit_of(cp.get(*key).map(String::as_str)) {
            caps.insert((*cap).to_owned(), l);
        }
    }
    let quota =
        limit_of(s.quota.as_deref()).map(|q| if q == json!(0) { json!("unlimited") } else { q });
    let bandwidth = limit_of(cp.get("BWLIMIT").map(String::as_str)).map(|b| match b.as_u64() {
        Some(n) => mb_of(n),
        None => b,
    });
    let mut contacts: Vec<String> = ["CONTACTEMAIL", "CONTACTEMAIL2"]
        .iter()
        .filter_map(|key| cp.get(*key))
        .flat_map(|c| c.split([',', ' ']))
        .map(str::to_ascii_lowercase)
        .filter(|c| is_address(c))
        .collect();
    contacts.dedup();
    if contacts.len() > 1 {
        s.warn(
            "customer-not-carried",
            format!(
                "the account had more than one contact address; this server keeps the first and not {}",
                contacts[1..].join(", ")
            ),
            None,
        );
    }
    let contact = contacts.into_iter().next();
    let plan = cp.get("PLAN").cloned();
    if plan.as_deref().is_some_and(|p| !is_plan_name(p)) {
        s.warn(
            "plan-name-unusable",
            "the source plan name is not a valid plan name here; choose a plan on apply",
            None,
        );
    }
    let ips = source_ips(s);
    s.suspended = cp.get("SUSPENDED").is_some_and(|v| v.trim() == "1");
    let kept = s.account_shadow.as_deref().and_then(service_password::kept);
    if kept.is_none() {
        s.warn(
            "password-not-kept",
            "the account password is not imported; a reset is required",
            None,
        );
    }
    json!({
        "username": s.target,
        "primaryDomain": primary,
        "contactEmail": contact,
        "sourcePlan": plan.filter(|p| is_plan_name(p)),
        "sourceIps": ips,
        "diskQuotaMb": quota,
        "bandwidthMbMonth": bandwidth,
        "caps": caps,
        "passwordResetRequired": kept.is_none(),
        "authString": kept,
    })
}

#[derive(Debug, Clone)]
struct PlanDomain {
    name: String,
    kind: &'static str,
    parent: Option<String>,
    doc_root: String,
    server_aliases: Vec<String>,
    php_version: Option<String>,
    wildcard: bool,
    /// The folder the wildcard had of its own at the source, and has here.
    wildcard_doc_root: Option<String>,
    /// Where the source sent every request of the domain, and with which status.
    /// Target, status, and whether the request's path is added to the target.
    redirect: Option<(String, u16, bool)>,
    /// The site was switched off at the source and arrives switched off.
    suspended: bool,
    /// The source sent every visitor from HTTP to HTTPS.
    force_https: bool,
    /// The source had mail or a zone for the name and no website: nothing of one is missed here.
    without_site: bool,
    /// The source's web server gave PHP the document root with `/` at its end.
    doc_root_slash: bool,
}

impl PlanDomain {
    /// The folder of the site, then the one its wildcard has of its own.
    fn doc_roots(&self) -> impl Iterator<Item = &str> {
        std::iter::once(&self.doc_root)
            .chain(&self.wildcard_doc_root)
            .map(String::as_str)
    }

    fn to_json(&self) -> Value {
        json!({
            "name": self.name, "kind": self.kind, "parent": self.parent, "docRoot": self.doc_root,
            "serverAliases": self.server_aliases, "phpVersion": self.php_version, "wildcard": self.wildcard,
            "wildcardDocRoot": self.wildcard_doc_root,
            "redirect": self.redirect.as_ref().map(|(to, code, keep_path)| json!({ "to": to, "code": code, "keepPath": keep_path })),
            "suspended": self.suspended, "forceHttps": self.force_https,
            "withoutSite": self.without_site, "docRootSlash": self.doc_root_slash,
        })
    }
}

/// A cPanel document root as a path relative to the new home, or None when it was outside the old one.
fn rebase_docroot(docroot: Option<&str>, old_homes: &[String], new_home: &str) -> Option<String> {
    let clean = docroot?.trim_end_matches('/');
    old_homes.iter().find_map(|h| {
        let rel = clean.strip_prefix(&format!("{h}/"))?;
        let abs = v::validate_doc_root(new_home, rel).ok()?;
        abs.strip_prefix(&format!("{new_home}/")).map(str::to_owned)
    })
}

/// Makes `d` answer every name below it, as the source's wildcard did. `from` is the folder the
/// wildcard had there and `root` that folder in the new home, when it has a place in it. Its PHP
/// version is always the site's: one that differed is named.
fn answer_wildcard(
    s: &mut ReadState,
    d: &mut PlanDomain,
    from: Option<&str>,
    root: Option<String>,
    php: Option<String>,
) {
    d.wildcard = true;
    if let (Some(from), None) = (from, &root) {
        s.warn(
            "wildcard-docroot",
            format!(
                "*.{}: document root {} is not usable inside the new home; it serves {}",
                d.name,
                clip(from, 200),
                d.doc_root
            ),
            None,
        );
    }
    d.wildcard_doc_root = root.filter(|r| *r != d.doc_root);
    if let Some(was) = php.filter(|p| d.php_version.as_ref() != Some(p)) {
        s.warn(
            "wildcard-php-version",
            format!(
                "*.{0} ran PHP {was} at the source; here it runs the PHP version of {0}{1}",
                d.name,
                d.php_version
                    .as_ref()
                    .map(|v| format!(", {v}"))
                    .unwrap_or_default()
            ),
            None,
        );
    }
}

fn build_domains(s: &mut ReadState, primary: &str) -> Vec<PlanDomain> {
    let source = s.source_user.clone();
    let new_home = s.new_home();
    let old_homes = |s: &ReadState, ud: &str| {
        let mut homes = Vec::new();
        if let Some(h) = s
            .userdata
            .get(ud)
            .and_then(|u| u.homedir.as_deref())
            .map(|h| h.trim_end_matches('/'))
            .filter(|h| h.rsplit('/').next() == Some(source.as_str()))
        {
            homes.push(h.to_owned());
        }
        homes.push(format!("/home/{source}"));
        homes.extend((2..=9).map(|n| format!("/home{n}/{source}")));
        homes
    };
    let mut out: Vec<PlanDomain> = Vec::new();
    let add = |s: &mut ReadState,
               out: &mut Vec<PlanDomain>,
               name: &str,
               kind: &'static str,
               parent: Option<String>,
               ud_name: &str| {
        if !is_domain(name) {
            s.warn(
                "domain-skipped",
                format!("invalid domain {}", clip(name, 100)),
                None,
            );
            return;
        }
        if out.iter().any(|d| d.name == name) {
            return;
        }
        let ud = s.userdata.get(ud_name).cloned().unwrap_or_default();
        let fallback = if kind == "primary" {
            "public_html".to_owned()
        } else {
            name.to_owned()
        };
        let doc_root = match rebase_docroot(
            ud.documentroot.as_deref(),
            &old_homes(s, ud_name),
            &new_home,
        ) {
            Some(d) => d,
            None => {
                if let Some(dr) = &ud.documentroot {
                    s.warn("docroot-outside-home", format!("{name}: document root {} is not usable inside the new home; using {fallback}", clip(dr, 200)), None);
                }
                fallback
            }
        };
        s.host_sites.insert(ud_name.to_owned(), name.to_owned());
        let fpm = s.php.fpm.contains(ud_name);
        let by_line = s.php.package_of(&doc_root, |_| true).filter(|_| !fpm);
        let by_line = by_line.cloned();
        let package = by_line.as_deref().or(ud.phpversion.as_deref());
        let version = php_version_hint(package);
        let alt = package.is_some_and(source_php::is_alt);
        if alt {
            s.php.alt.insert(name.to_owned());
        }
        if by_line.as_deref().is_some_and(source_php::is_alt) {
            let other = s.php.package_of(&doc_root, |p| !source_php::is_alt(p));
            let without = php_version_hint(other.or(ud.phpversion.as_ref()).map(String::as_str));
            s.php.without_alt.insert(name.to_owned(), without);
        }
        if fpm || alt || by_line.is_some() {
            s.php.fixed.insert(name.to_owned());
        }
        if let Some(own) = s.php.pools.get(ud_name).cloned() {
            s.php.own.insert(name.to_owned(), own);
        }
        if let Some(pool) = s.php.sizes.get(ud_name) {
            s.php_pools.insert(name.to_owned(), *pool);
        }
        out.push(PlanDomain {
            name: name.to_owned(),
            kind,
            parent,
            doc_root,
            server_aliases: ud
                .serveralias
                .iter()
                .filter(|a| is_domain(a) || a.strip_prefix("*.").is_some_and(is_domain))
                .cloned()
                .collect(),
            php_version: version,
            wildcard: false,
            wildcard_doc_root: None,
            redirect: None,
            suspended: false,
            force_https: ud.ssl_redirect,
            without_site: false,
            doc_root_slash: false,
        });
    };
    add(s, &mut out, primary, "primary", None, primary);
    let Some(main) = s.main.clone() else {
        s.warn(
            "userdata-missing",
            "userdata/main is missing; only the primary domain is imported",
            None,
        );
        return out;
    };
    let mut backing = HashSet::new();
    for (addon, sub) in &main.addon_domains {
        backing.insert(sub.clone());
        let ud = if s.userdata.contains_key(sub) {
            sub
        } else {
            addon
        };
        add(s, &mut out, addon, "addon", None, ud);
    }
    let (primary_root, primary_php) = (out[0].doc_root.clone(), out[0].php_version.clone());
    for parked in &main.parked_domains {
        if !is_domain(parked) {
            s.warn(
                "domain-skipped",
                format!("invalid parked domain {}", clip(parked, 100)),
                None,
            );
            continue;
        }
        if out.iter().any(|d| &d.name == parked) {
            continue;
        }
        out.push(PlanDomain {
            name: parked.clone(),
            kind: "alias",
            parent: Some(primary.to_owned()),
            doc_root: primary_root.clone(),
            server_aliases: Vec::new(),
            php_version: primary_php.clone(),
            wildcard: false,
            wildcard_doc_root: None,
            redirect: None,
            suspended: false,
            force_https: false,
            without_site: false,
            doc_root_slash: false,
        });
    }
    for sub in &main.sub_domains {
        if backing.contains(sub) {
            continue;
        }
        if let Some(base) = sub.strip_prefix("*.") {
            let Some(idx) = out.iter().position(|d| d.name == base) else {
                s.warn(
                    "domain-skipped",
                    format!("wildcard {} has no parent domain", clip(sub, 100)),
                    None,
                );
                continue;
            };
            let wild = s.userdata.get(sub).cloned().unwrap_or_default();
            let from = wild.documentroot.as_deref();
            let root = rebase_docroot(from, &old_homes(s, base), &new_home);
            let php = php_version_hint(wild.phpversion.as_deref());
            answer_wildcard(s, &mut out[idx], from, root, php);
            continue;
        }
        let parent = out
            .iter()
            .filter(|d| {
                matches!(d.kind, "primary" | "addon") && sub.ends_with(&format!(".{}", d.name))
            })
            .max_by_key(|d| d.name.len())
            .map(|d| d.name.clone());
        match parent {
            Some(p) => add(s, &mut out, sub, "subdomain", Some(p), sub),
            None => s.warn(
                "domain-skipped",
                format!(
                    "subdomain {} has no parent domain in this account",
                    clip(sub, 100)
                ),
                None,
            ),
        }
    }
    out
}

/// The name a source database or database user has here: the one the source wrote, whatever the
/// account is called here, so the site's own configuration keeps naming it. One that cannot stay
/// (`db_names::holds`) moves into the target's prefix. `db_names::settle` then moves the names
/// this server has no room for.
fn map_prefixed(s: &mut ReadState, src: &str, what: &str, max: usize) -> Option<String> {
    if db_names::holds(what, src) {
        return Some(src.to_owned());
    }
    let rest = src
        .strip_prefix(&format!("{}_", s.source_user))
        .unwrap_or(src);
    let moved = db_names::prefixed(what, &s.target, &rest.replace(['-', '.'], "_"), max);
    let (code, message) = match &moved {
        Ok(name) if name == src => return moved.ok(),
        Ok(name) => (
            "renamed",
            format!(
                "{} is {} here, since that name cannot be kept here as it is; use the new name in the site's configuration",
                clip(src, 80),
                clip(name, 80)
            ),
        ),
        Err(why) => (
            "skipped",
            format!("{} cannot be mapped to a valid name: {why}", clip(src, 80)),
        ),
    };
    s.warn(&format!("{what}-{code}"), message, None);
    moved.ok()
}

/// name, source name, hosts, and (database, privileges) grants of one planned database user.
type PlanDbUser = (String, String, Vec<String>, Vec<(String, Vec<String>)>);

const LOCAL_HOSTS: &[&str] = &["localhost", "127.0.0.1", "::1"];

/// Names the databases that the sites of another account of the source use too.
fn name_shared_databases(s: &mut ReadState, names: &[String]) {
    if names.is_empty() {
        return;
    }
    s.warn(
        "database-shared",
        format!(
            "sites of more than one account of the source use these databases; the first of these accounts that is moved brings each one with its database users, and the sites of the others go on using it there: {}",
            clip(&names.join(", "), 1000)
        ),
        None,
    );
}

fn build_databases(s: &mut ReadState) -> (Vec<Value>, BTreeMap<String, String>) {
    let mut map = BTreeMap::new();
    let mut out = Vec::new();
    for db in std::mem::take(&mut s.dumped) {
        if !s.sql.contains_key(&db) {
            s.warn(
                "database-skipped",
                format!("{}: the source wrote no dump of it", clip(&db, 80)),
                None,
            );
        }
    }
    for (src, sql) in s.sql.clone() {
        let Some(name) = map_prefixed(s, &src, "database", 64) else {
            continue;
        };
        if map.values().any(|n| n == &name) {
            s.warn(
                "database-skipped",
                format!("{src} maps onto {name}, which another dump already uses"),
                None,
            );
            continue;
        }
        map.insert(src.clone(), name.clone());
        let mut db = match &sql.live {
            Some(live) => json!({ "sourceName": src, "name": name, "sql": null, "live": live }),
            None => {
                json!({ "sourceName": src, "name": name, "sql": { "archivePath": sql.archive_path, "size": sql.size, "sha256": sql.sha256 } })
            }
        };
        db["engine"] = json!("mariadb");
        if sql.events {
            db["events"] = json!(true);
        }
        if s.shared_databases.contains(&src) {
            db["shared"] = json!(true);
        }
        out.push(db);
    }
    (out, map)
}

fn build_db_users(
    s: &mut ReadState,
    db_map: &BTreeMap<String, String>,
) -> (Vec<Value>, Vec<String>) {
    let mut remote = formats::RemoteHosts::new();
    let users = granted_db_users(s, db_map, &mut remote);
    let remote = formats::remote_notice(s, &remote, &users);
    (users, remote)
}

/// Privileges of newer MariaDB servers over the history of a table and the text of a routine. A panel
/// that grants everything grants them too; no site asks for them and no account here is given them.
fn not_for_sites(privilege: &str) -> bool {
    matches!(privilege, "DELETE HISTORY" | "SHOW CREATE ROUTINE")
}

/// The users `s.grants` names, their addresses put into `remote`. A reader that adds users of its
/// own judges the addresses when it has all of them.
fn granted_db_users(
    s: &mut ReadState,
    db_map: &BTreeMap<String, String>,
    remote: &mut formats::RemoteHosts,
) -> Vec<Value> {
    let sql = s.grants.as_deref().unwrap_or_default();
    let users_shut = sql
        .lines()
        .any(|l| l == crate::cpanel_fetch::export::USERS_SHUT);
    let grants = parse_grants(sql);
    if users_shut {
        s.warn(
            "source-database-users-unreadable",
            Notice::with(
                "mysql.user of the old server cannot be read, most likely because its owner mariadb.sys was deleted there; the database users and their passwords were read from mysql.global_priv instead. To repair the old server, run this command there as root:",
                &["mariadb-upgrade --force"],
                100,
            ),
            None,
        );
    }
    if grants.ignored > 0 {
        s.warn(
            "grant-unparsed",
            format!(
                "{} statement(s) in mysql.sql were not GRANT or CREATE USER and were ignored",
                grants.ignored
            ),
            None,
        );
    }
    // (name, sourceName, hosts, [(database, privileges)])
    let mut users: Vec<PlanDbUser> = Vec::new();
    let mut names: BTreeMap<String, Option<String>> = BTreeMap::new();
    for g in &grants.grants {
        let who = clip(&g.user, 80);
        // cPanel's own database user of the account; on another panel a customer made it.
        if s.cp.is_some() && g.user == s.source_user {
            continue;
        }
        let database = match g.database.as_deref() {
            Some("*") => {
                let extra: Vec<&str> = g
                    .privileges
                    .iter()
                    .map(String::as_str)
                    .filter(|p| *p != "USAGE")
                    .collect();
                if !extra.is_empty() {
                    s.warn(
                        "grant-dropped",
                        format!(
                            "global privileges {} for {who} are not imported",
                            clip(&extra.join(", "), 200)
                        ),
                        None,
                    );
                }
                continue;
            }
            None => {
                s.warn(
                    "grant-dropped",
                    format!(
                        "wildcard grant on {} for {who} is not imported",
                        clip(&g.pattern, 80)
                    ),
                    None,
                );
                continue;
            }
            Some(d) => d,
        };
        let Some(db) = db_map.get(database).cloned() else {
            s.warn(
                "grant-dropped",
                format!("grant for {who} on missing database {}", clip(database, 80)),
                None,
            );
            continue;
        };
        // Where the database stays in its place, the conversion gives these rights back itself.
        let single = g.table != "*";
        if single && s.sql.get(database).is_none_or(|sql| sql.live.is_none()) {
            s.warn(
                "grant-dropped",
                format!(
                    "table-level grant {}.{} for {who} is not widened to the database",
                    clip(database, 80),
                    clip(&g.table, 80)
                ),
                None,
            );
            continue;
        }
        if g.with_grant_option {
            s.warn(
                "grant-dropped",
                format!("GRANT OPTION for {who} is not imported"),
                None,
            );
        }
        let mut privileges: Vec<String> = Vec::new();
        let named = g.privileges.iter().filter(|p| *p != "USAGE" && !single);
        for p in named.filter(|p| !not_for_sites(p)) {
            match xpanel_os::db::normalize_privileges(Some(std::slice::from_ref(p))) {
                Ok(list) => privileges.extend(list.into_iter().map(str::to_owned)),
                Err(_) => s.warn(
                    "grant-dropped",
                    format!("privilege {} for {who} is not allowed", clip(p, 60)),
                    None,
                ),
            }
        }
        if privileges.is_empty() && !single {
            continue;
        }
        // cPanel grants each user the server's own name and address beside localhost; here the
        // database is local, so they mean localhost.
        let own = s.source_hostname.iter().cloned().chain(source_ips(s));
        let host_name = if own.into_iter().any(|h| h.eq_ignore_ascii_case(&g.host)) {
            "localhost"
        } else {
            g.host.as_str()
        };
        let Some(host) = formats::db_hosts(s, &g.user, &[host_name.to_owned()], remote).pop()
        else {
            continue;
        };
        if !names.contains_key(&g.user) {
            let mapped = map_prefixed(s, &g.user, "database-user", xpanel_core::rules::DB_USER_MAX);
            names.insert(g.user.clone(), mapped);
        }
        let Some(Some(name)) = names.get(&g.user).cloned() else {
            continue;
        };
        let idx = match users.iter().position(|u| u.0 == name) {
            Some(i) => i,
            None => {
                users.push((name, g.user.clone(), Vec::new(), Vec::new()));
                users.len() - 1
            }
        };
        let u = &mut users[idx];
        if !u.2.contains(&host) {
            u.2.push(host);
        }
        match u.3.iter_mut().find(|(d, _)| *d == db) {
            _ if single => {}
            Some((_, existing)) => existing.extend(privileges),
            None => u.3.push((db, privileges)),
        }
    }
    let auth = s.db_auth.as_deref().map(db_user_hashes).unwrap_or_default();
    users
        .into_iter()
        .map(|(name, source, hosts, grants)| {
            let grants: Vec<Value> = grants
                .into_iter()
                .map(|(database, privs)| {
                    let normalized = xpanel_os::db::normalize_privileges(Some(&privs)).unwrap_or_default();
                    json!({ "database": database, "privileges": normalized })
                })
                .collect();
            let mut user = json!({ "sourceName": source, "name": name, "hosts": hosts, "grants": grants, "passwordResetRequired": true });
            // The site's own configuration holds this password, so the hash moves as it is.
            if let Some(hash) = auth.get(&source) {
                user["authPlugin"] = json!("mysql_native_password");
                user["authString"] = json!(hash);
                user["passwordResetRequired"] = json!(false);
            }
            user
        })
        .collect()
}

/// The stored password of each source database user, from `mysql.sql-auth.json`
/// (`{ user: { host: { "pass_hash": hex, "auth_plugin": name } } }`). Only a
/// `mysql_native_password` hash (`*` and 40 hex digits) is kept; the `localhost` entry is
/// preferred, since a site connects from there.
fn db_user_hashes(text: &str) -> BTreeMap<String, String> {
    let Ok(doc) = serde_json::from_str::<Value>(text) else {
        return BTreeMap::new();
    };
    let native = |entry: &Value| -> Option<String> {
        if entry["auth_plugin"] != "mysql_native_password" {
            return None;
        }
        let raw = entry["pass_hash"].as_str()?;
        let text = if raw.starts_with('*') {
            raw.to_owned()
        } else {
            String::from_utf8(hex::decode(raw).ok()?).ok()?
        };
        let ok = text.len() == 41
            && text.starts_with('*')
            && text[1..].bytes().all(|b| b.is_ascii_hexdigit());
        ok.then(|| text.to_ascii_uppercase())
    };
    let mut out = BTreeMap::new();
    for (user, hosts) in doc.as_object().into_iter().flatten() {
        let Some(hosts) = hosts.as_object() else {
            continue;
        };
        let local = hosts.get("localhost").into_iter();
        if let Some(hash) = local.chain(hosts.values()).find_map(native) {
            out.insert(user.clone(), hash);
        }
    }
    out
}

fn build_zones(s: &mut ReadState, own: &BTreeSet<String>) -> Vec<Value> {
    let mut out = Vec::new();
    for (zone, text) in s.zones.clone() {
        if !own.contains(&zone) {
            s.warn(
                "zone-skipped",
                format!("zone {} is not a domain of this account", clip(&zone, 100)),
                None,
            );
            continue;
        }
        let read = match xpanel_os::dns::read_bind_zone(&text, &zone) {
            Ok(read) => read,
            Err(e) => {
                s.warn(
                    "zone-unreadable",
                    format!("{zone}: {}", clip(&e.message, 200)),
                    None,
                );
                continue;
            }
        };
        let skipped = read.skipped.iter().map(|line| without_text(line));
        let unreadable = (read.unreadable.iter())
            .map(|(line, e)| format!("{}: {}", without_text(line), clip(&e.message, 200)));
        warn_records(s, &zone, &skipped.chain(unreadable).collect::<Vec<_>>());
        out.push(zone_json(s, &zone, &read.records));
    }
    out
}

/// A line of a zone file as a notice names it, without the words of its record: a TXT record may hold
/// a secret, as the code that proves who owns the domain.
fn without_text(line: &str) -> String {
    let line = clip(line.split('"').next().unwrap_or_default(), 200);
    let mut out = Vec::new();
    for word in line.split_whitespace() {
        out.push(word);
        if out.len() > 1 && (word.eq_ignore_ascii_case("TXT") || word.eq_ignore_ascii_case("SPF")) {
            break;
        }
    }
    out.join(" ")
}

/// Names the records of `zone` that do not come, each with its reason. After fifty of them their
/// number alone leaves room for the other notices of the account.
fn warn_records(s: &mut ReadState, zone: &str, records: &[String]) {
    for said in records.iter().take(50) {
        s.warn("dns-record-skipped", format!("{zone}: {said}"), None);
    }
    if records.len() > 50 {
        let more = records.len() - 50;
        s.warn(
            "dns-record-skipped",
            format!("{more} more records of {zone} do not come either; compare the zone with the one on the old server"),
            None,
        );
    }
}

/// A zone of the plan: its records without the SOA, each checked as the zone editor checks it, and
/// the name servers its apex names.
fn zone_json(s: &mut ReadState, zone: &str, records: &[xpanel_os::types::RecordInput]) -> Value {
    let (mut ok, mut refused) = (Vec::new(), Vec::new());
    // The records of one name and type have one TTL: a name server answers with that of the first.
    let mut ttls = BTreeMap::new();
    for r in records {
        match xpanel_os::dns::validate_record(r) {
            Ok(mut rec) => {
                rec.ttl = *ttls
                    .entry((rec.name.clone(), rec.record_type))
                    .or_insert(rec.ttl);
                ok.push(rec);
            }
            Err(e) => {
                let kind = clip(&r.record_type, 10);
                let line = format!("{} {kind} {}", clip(&r.name, 100), clip(&r.content, 100));
                refused.push(format!(
                    "{}: {}",
                    without_text(&line),
                    clip(&e.message, 200)
                ));
            }
        }
    }
    warn_records(s, zone, &refused);
    let records = ok;
    let ns: Vec<String> = records
        .iter()
        .filter(|r| {
            r.record_type == xpanel_os::types::ZoneRecordType::Ns
                && (r.name == "@" || r.name == format!("{zone}."))
        })
        .map(|r| r.content.trim_end_matches('.').to_owned())
        .collect();
    let records: Vec<Value> = records
        .iter()
        .filter(|r| r.record_type != xpanel_os::types::ZoneRecordType::Soa)
        .map(|r| json!({ "name": r.name, "type": r.record_type.as_str(), "ttl": r.ttl, "content": r.content, "priority": r.priority }))
        .collect();
    json!({ "zone": zone, "records": records, "sourceNameservers": ns })
}

fn build_mailboxes(s: &mut ReadState, own: &BTreeSet<String>) -> Vec<Value> {
    let mut out = Vec::new();
    let mut addresses = BTreeSet::new();
    for (domain, locals) in s.mail_passwd.clone() {
        if !own.contains(&domain) {
            s.warn(
                "mailbox-skipped",
                format!(
                    "mail domain {} is not a domain of this account",
                    clip(&domain, 100)
                ),
                None,
            );
            continue;
        }
        let quota = s.mail_quota.get(&domain).cloned().unwrap_or_default();
        for local in locals {
            let address = format!("{local}@{domain}");
            if !is_hosted_address(&address) {
                s.warn(
                    "mailbox-skipped",
                    format!("invalid mailbox {}", clip(&address, 100)),
                    None,
                );
                continue;
            }
            let mut item = json!({
                "address": address, "quotaMb": mb_of(quota.get(&local).copied().unwrap_or(0)),
                "maildir": format!("mail/{domain}/{local}"), "hasMaildir": s.maildirs.contains(&address),
                "passwordResetRequired": true,
            });
            if let Some(h) = s.mail_shadow.get(&domain).and_then(|m| m.get(&local)) {
                item["authString"] = json!(h);
                item["passwordResetRequired"] = json!(false);
            }
            out.push(item);
            addresses.insert(address);
        }
    }
    for m in s.maildirs.clone() {
        if !addresses.contains(&m) {
            s.warn(
                "maildir-orphan",
                format!(
                    "maildir for {} has no mail account; its files were copied",
                    clip(&m, 100)
                ),
                None,
            );
        }
    }
    out
}

/// The selector cPanel signs with.
const CPANEL_DKIM_SELECTOR: &str = "default";

/// The source server's addresses: the one in the `cp` file, then its public ones. Behind an
/// address mapping the `cp` file holds the private address and the DNS zones the public one.
fn source_ips(s: &ReadState) -> Vec<String> {
    let mut ips: Vec<String> =
        s.cp.as_ref()
            .and_then(|cp| cp.get("IP"))
            .filter(|ip| v::canonical_ipv4(ip, "IP").is_ok())
            .cloned()
            .into_iter()
            .collect();
    for ip in &s.related_ips {
        if !ips.contains(ip) {
            ips.push(ip.clone());
        }
    }
    ips
}

/// `apache_tls/<domain>` as its private key and its certificate chain.
fn installed_pair(text: &str) -> (String, String) {
    let (mut key, mut chain, mut block) = (String::new(), String::new(), String::new());
    for line in text.lines().map(str::trim_end) {
        if block.is_empty() && !line.starts_with("-----BEGIN ") {
            continue;
        }
        block.push_str(line);
        block.push('\n');
        if line.starts_with("-----END ") {
            if block.starts_with("-----BEGIN CERTIFICATE-----") {
                chain.push_str(&block);
            } else if line.ends_with("PRIVATE KEY-----") {
                key.push_str(&block);
            }
            block.clear();
        }
    }
    (key, chain)
}

/// `name:hash:...` lines of mailboxes with a hash this server keeps; other schemes need a new
/// password.
fn mail_hashes(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.split(':');
            let name = f.next()?.to_ascii_lowercase();
            Some((name, service_password::kept_for_mail(f.next()?)?))
        })
        .collect()
}

/// One line of `proftpdpasswd`: the login, its stored password and its folder relative to the
/// account home (None: outside it).
struct FtpLine {
    login: String,
    password: String,
    rel: Option<String>,
}

fn ftp_lines(s: &ReadState) -> Vec<FtpLine> {
    let home = s
        .userdata
        .values()
        .find_map(|d| d.homedir.clone())
        .unwrap_or_else(|| format!("/home/{}", s.source_user));
    let text = s.ftp.as_deref().unwrap_or_default();
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let f: Vec<&str> = line.split(':').collect();
            let dir = f.get(5).copied().unwrap_or_default().trim_end_matches('/');
            let rel = dir
                .strip_prefix(home.as_str())
                .filter(|r| r.is_empty() || r.starts_with('/'))
                .map(|r| r.trim_start_matches('/').to_owned())
                .filter(|r| {
                    r.split('/')
                        .all(|seg| r.is_empty() || (!seg.is_empty() && seg != "." && seg != ".."))
                        && !has_control(r)
                });
            FtpLine {
                login: f[0].to_owned(),
                password: f.get(1).copied().unwrap_or_default().to_owned(),
                rel,
            }
        })
        .collect()
}

/// The FTP logins of `proftpdpasswd` on this account's domains. cPanel's log login is the account
/// itself, whose own login `add_own_ftp` adds. A login that is also a mailbox gets FTP on that
/// mailbox when both have the same password.
fn build_ftp(s: &mut ReadState, own: &BTreeSet<String>, mailboxes: &mut [Value]) -> Vec<Value> {
    let mut out = Vec::new();
    for line in ftp_lines(s) {
        let login = line.login.to_ascii_lowercase();
        if !login.contains('@') {
            continue;
        }
        let hash = service_password::kept(&line.password);
        let login = FtpLogin {
            login: &login,
            source: &login,
        };
        add_ftp(s, own, mailboxes, &mut out, login, line.rel, hash);
    }
    out
}

/// The account's own FTP login, which signs in with the name of the account: on its main address,
/// or beside it when that address has another password. Of an account with another name here it is
/// one more FTP account, which the plan can refuse, so it never becomes part of a mailbox. The lock
/// on the stored password of a suspended account goes: its logins are closed here too until it is
/// back.
fn add_own_ftp(
    s: &mut ReadState,
    own: &BTreeSet<String>,
    mailboxes: &mut [Value],
    out: &mut Vec<Value>,
    primary: &str,
    rel: Option<String>,
    password: &str,
) {
    let source = s.source_user.clone();
    let user = source.to_ascii_lowercase();
    let open = password.trim_start_matches('!');
    let hash = service_password::kept(if s.suspended { open } else { password });
    let address = [format!("{user}@{primary}"), format!("{user}-ftp@{primary}")]
        .into_iter()
        .find(|a| {
            let free = |m: &Value| {
                source == s.target
                    && m["ftpDir"].is_null()
                    && m["authString"].as_str() == hash.as_deref()
            };
            !out.iter().any(|f| f["login"] == *a)
                && mailboxes
                    .iter()
                    .find(|m| m["address"] == *a)
                    .is_none_or(free)
        });
    let (Some(address), true) = (address, hash.is_some()) else {
        s.warn(
            "ftp-account-skipped",
            format!(
                "the login {} reaches this account's files at the source and is not imported; make an FTP account for it here",
                clip(&source, 64)
            ),
            None,
        );
        return;
    };
    let login = FtpLogin {
        login: &address,
        source: &source,
    };
    add_ftp(s, own, mailboxes, out, login, rel, hash);
}

/// Whether an FTP login may keep its name of the source here: not a name no login here may have, nor
/// the name of an account that has another one here, unless no account here can ever take it.
fn keeps_ftp_name(s: &ReadState, source: &str) -> bool {
    use xpanel_state::validate::{validate_ftp_login, validate_username};
    (source != s.source_user
        || source == s.target
        || validate_username(&source.to_ascii_lowercase()).is_err())
        && validate_ftp_login(source).is_ok()
}

/// An FTP account's login here, and the one it signed in with at the source.
struct FtpLogin<'a> {
    login: &'a str,
    source: &'a str,
}

/// One FTP login with its folder in the new home (None: outside it) and its kept hash. A login
/// on a mailbox with the same password becomes FTP on that mailbox. The name it had at the source
/// signs in here too (`ftpLogin`) where it can be kept.
fn add_ftp(
    s: &mut ReadState,
    own: &BTreeSet<String>,
    mailboxes: &mut [Value],
    out: &mut Vec<Value>,
    FtpLogin { login, source }: FtpLogin<'_>,
    rel: Option<String>,
    hash: Option<String>,
) {
    let skip = |s: &mut ReadState, why: &str| {
        s.warn(
            "ftp-account-skipped",
            format!("FTP account {} {why}", clip(login, 100)),
            None,
        );
    };
    let named = |s: &mut ReadState, item: &mut Value| {
        if source == login {
            return;
        }
        item["sourceLogin"] = json!(source);
        if keeps_ftp_name(s, source) {
            item["ftpLogin"] = json!(source);
            return;
        }
        s.warn(
            "ftp-account-renamed",
            format!(
                "FTP account {} signs in as {} here",
                clip(source, 64),
                clip(login, 100)
            ),
            None,
        );
    };
    let domain = login.split_once('@').map_or("", |(_, d)| d);
    if !own.contains(domain) || !is_hosted_address(login) {
        skip(s, "is not on a domain of this account");
        return;
    }
    let Some(rel) = rel else {
        skip(s, "has a folder outside the account home");
        return;
    };
    if let Some(m) = mailboxes.iter_mut().find(|m| m["address"] == login) {
        if hash.is_some() && m["authString"].as_str() == hash.as_deref() {
            m["ftpDir"] = json!(rel);
            named(s, m);
        } else {
            skip(
                s,
                "shares its address with a mailbox that has another password; give the mailbox FTP access after the import",
            );
        }
        return;
    }
    let mut item =
        json!({ "login": login, "ftpDir": rel, "passwordResetRequired": hash.is_none() });
    if let Some(h) = hash {
        item["authString"] = json!(h);
    }
    named(s, &mut item);
    out.push(item);
}

/// `va/<domain>` into forwarders and default addresses. Pipes and file deliveries are never kept.
fn build_mail(s: &mut ReadState, own: &BTreeSet<String>) -> Vec<Value> {
    let mut out = Vec::new();
    let mut aliases = s.valiases.clone();
    for domain in s.domain_forwards.keys() {
        aliases.entry(domain.clone()).or_default();
    }
    for (domain, text) in aliases {
        if !own.contains(&domain) {
            s.warn(
                "forwarder-skipped",
                format!(
                    "forwarders for {} are not on this account",
                    clip(&domain, 100)
                ),
                None,
            );
            continue;
        }
        let mut default = json!({ "kind": "reject" });
        let mut forwarders: Vec<(String, Vec<String>)> = Vec::new();
        for (source, dests) in parse_valiases(&text) {
            if source == "*" {
                if dests.len() > 1 {
                    s.warn(
                        "default-address-truncated",
                        format!("mail for unknown addresses of {domain} went to {} places; here it goes to the first", dests.len()),
                        None,
                    );
                }
                match dests.first() {
                    Some(Dest::Fail) => default = json!({ "kind": "reject" }),
                    Some(Dest::Blackhole) => default = json!({ "kind": "discard" }),
                    Some(Dest::Address(a)) => default = json!({ "kind": "forward", "to": [a] }),
                    other => s.warn("default-address-skipped", format!("default address for {domain} ({}) is not imported; unknown recipients are rejected", other.map_or("empty", Dest::kind)), None),
                }
                continue;
            }
            let local = source
                .rsplit_once('@')
                .filter(|(l, d)| !l.is_empty() && *d == domain && is_local_part(l))
                .map(|(l, _)| l.to_owned());
            let Some(local) = local else {
                s.warn(
                    "forwarder-skipped",
                    format!("invalid forwarder source {}", clip(&source, 100)),
                    None,
                );
                continue;
            };
            let mut to: Vec<String> = Vec::new();
            for d in dests {
                match d {
                    Dest::Address(a) => {
                        if !to.contains(&a) {
                            to.push(a);
                        }
                    }
                    Dest::Autoresponder => cpanel_responder(s, own, &source),
                    Dest::Pipe | Dest::File => s.warn(
                        "forwarder-unsafe",
                        format!(
                            "{source} delivers to a {}; not imported and never executed",
                            d.kind()
                        ),
                        None,
                    ),
                    other => s.warn(
                        "forwarder-skipped",
                        format!("{source} -> {} is not imported", other.kind()),
                        None,
                    ),
                }
            }
            forwarders.push((local, to));
        }
        let mut row = formats::forwarders_json(s, &domain, forwarders, default);
        if let Some(to) = s.domain_forwards.get(&domain) {
            row["forwardDomain"] = json!(to);
        }
        out.push(row);
    }
    // The domains' Exim filters are what cPanel makes of the account's own filter file.
    let account_filters = s.filter_files.has_account_filters();
    filters::add(s, own);
    for (domain, n) in s.vfilters.clone() {
        if own.contains(&domain) && !account_filters {
            s.warn("filters-not-imported", format!("{n} Exim filter line(s) for {domain} are not translated; recreate them as filters"), None);
        }
    }
    out
}

/// The autoresponder cPanel keeps for `address` in `.autorespond/`: the message with its
/// `Subject:` and `Content-type:` headers, and beside it a `.json` with the hours between two
/// replies to one sender and the times it starts and stops (0 for none).
fn cpanel_responder(s: &mut ReadState, own: &BTreeSet<String>, address: &str) {
    let Some(message) = s.responder_files.get(address).cloned() else {
        s.warn(
            "autoresponder-not-imported",
            format!(
                "the autoresponder of {} has no message this import can read and is not imported; set it again",
                clip(address, 100)
            ),
            None,
        );
        return;
    };
    if ["%subject%", "%from%", "%email%"]
        .iter()
        .any(|tag| message.contains(tag))
    {
        s.warn(
            "autoresponder-tags-kept",
            format!(
                "the autoresponder of {} uses cPanel's %subject%, %from% or %email% tags, which are sent as written here; edit its text",
                clip(address, 100)
            ),
            None,
        );
    }
    let (headers, body) = message
        .split_once("\n\n")
        .or_else(|| message.split_once("\r\n\r\n"))
        .unwrap_or(("", message.as_str()));
    let header = |name: &str| {
        headers.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim().to_owned())
        })
    };
    let schedule: Value = s
        .responder_files
        .get(&format!("{address}.json"))
        .and_then(|t| serde_json::from_str(t).ok())
        .unwrap_or(Value::Null);
    let time = |key: &str| schedule[key].as_i64().filter(|t| *t > 0);
    formats::add_responder(
        s,
        own,
        formats::Responder {
            address,
            enabled: true,
            subject: &header("Subject").unwrap_or_default(),
            body,
            html: header("Content-type")
                .is_some_and(|c| c.to_ascii_lowercase().contains("text/html")),
            start: time("start"),
            end: time("stop"),
            interval_hours: schedule["interval"].as_i64(),
        },
    );
}

fn covered_by(domains: &[PlanDomain], name: &str) -> bool {
    let bare = name.strip_prefix("*.").unwrap_or(name);
    domains
        .iter()
        .any(|d| bare == d.name || bare.ends_with(&format!(".{}", d.name)))
}

/// Certificates whose names all belong to the account, each with its matching key and the domain
/// it is installed on. An expired one is carried only for a domain no newer one names: the site
/// answers HTTPS with it as before until AutoSSL renews it. A pair the certificate store would
/// refuse is named in the review and left out, as are keys of foreign, replaced or unreadable
/// certificates: they never leave the archive. Each certificate left out is also given back as
/// the mapping report's row (`domain`, `notAfter`, `reason`), so the report accounts for it.
fn select_certificates(
    s: &mut ReadState,
    domains: &[PlanDomain],
    now_iso: &str,
) -> (Vec<CertificateChoice>, Vec<Value>) {
    let mut keys = Vec::new();
    for (path, pem) in s.keys.clone() {
        match crate::ssl_store::parse_key(&pem) {
            Ok(k) => keys.push((path, pem, k.public_key_sha256)),
            Err(_) => s.warn(
                "ssl-key-unreadable",
                format!("{path} is not a readable private key"),
                None,
            ),
        }
    }
    let mut out: Vec<(CertificateChoice, Option<String>)> = Vec::new();
    let mut left: Vec<Value> = Vec::new();
    let expired = |end: &str| format!("ssl-cert-expired: it expired on {end}; AutoSSL issues one");
    let mut unserved: Vec<(String, String)> = Vec::new();
    // The same certificate in two files is one row.
    let mut leave = |subject: &str, not_after: Option<&str>, reason: String| {
        let row = json!({ "domain": subject, "notAfter": not_after, "reason": reason });
        if !left.contains(&row) {
            left.push(row);
        }
    };
    for (path, pem) in s.certs.clone() {
        if path.ends_with(".cabundle") {
            continue;
        }
        let Ok(cert) = crate::ssl_store::parse_certificate(&pem) else {
            s.warn(
                "ssl-cert-unreadable",
                format!("{path} is not a certificate"),
                None,
            );
            leave(
                &path,
                None,
                "ssl-cert-unreadable: the file is not a certificate".to_owned(),
            );
            continue;
        };
        let mut names = if cert.names.is_empty() {
            cert.common_name
                .iter()
                .map(|c| c.to_ascii_lowercase())
                .collect()
        } else {
            cert.names.clone()
        };
        let subject = domains
            .iter()
            .find(|d| crate::ssl_store::names_cover(&names, &d.name))
            .map(|d| d.name.clone())
            .or_else(|| names.first().cloned())
            .unwrap_or_else(|| path.clone());
        let until = Some(cert.not_after.as_str());
        // One that signed itself vouches for no name: some panels write the server's own in each.
        let own = |n: &String| covered_by(domains, n);
        if cert.self_signed() && names.iter().any(own) {
            names.retain(own);
        }
        if names.is_empty() || !names.iter().all(own) {
            s.warn(
                "ssl-cert-foreign",
                format!("{path} covers names outside this account"),
                None,
            );
            leave(
                &subject,
                until,
                "ssl-cert-foreign: it covers names outside this account".to_owned(),
            );
            continue;
        }
        let matched = keys
            .iter()
            .find(|(_, _, spki)| *spki == cert.public_key_sha256);
        if cert.not_after.as_str() <= now_iso {
            // The archive may index certificates by a digest unrelated to the site.
            // Limit the notice to the account's own names, including wildcard matches.
            let sites: Vec<_> = domains
                .iter()
                .filter(|d| crate::ssl_store::names_cover(&names, &d.name))
                .map(|d| d.name.as_str())
                .collect();
            let sites = if sites.is_empty() {
                names.join(", ")
            } else {
                sites.join(", ")
            };
            s.warn(
                "ssl-cert-expired",
                format!(
                    "The certificate for {sites} has expired. AutoSSL will issue a new certificate."
                ),
                Some(&path),
            );
            // Kept in cPanel's own store, where no site is served from.
            if matched.is_none() || path.starts_with("sslcerts/") {
                unserved.push((subject, cert.not_after));
                continue;
            }
        }
        let unusable = match matched {
            Some((_, key, _)) => xpanel_state::autossl::parse_iso_ms(now_iso)
                .and_then(|now| crate::ssl_store::check_carried_material(&pem, key, now).err()),
            None => {
                s.warn(
                    "ssl-key-missing",
                    format!(
                        "{path} has no matching private key; AutoSSL will issue a new certificate"
                    ),
                    None,
                );
                None
            }
        };
        if let Some(e) = unusable {
            s.warn(
                "ssl-cert-unusable",
                format!(
                    "{path} is not installed: {}; AutoSSL will issue a new certificate",
                    e.message
                ),
                None,
            );
            leave(
                &subject,
                until,
                format!("ssl-cert-unusable: {}; AutoSSL issues one", e.message),
            );
            continue;
        }
        let domain = domains
            .iter()
            .find(|d| crate::ssl_store::names_cover(&names, &d.name))
            .map(|d| d.name.clone());
        if domain.is_none() && matched.is_some() {
            s.warn(
                "ssl-cert-unbound",
                format!("{path} names no domain of this account itself and is not installed"),
                None,
            );
        }
        out.push((
            CertificateChoice {
                names,
                domain,
                not_after: cert.not_after.clone(),
                issuer: cert.issuer_name.clone(),
                acme: acme_issuer(&cert.issuer),
                cert_pem: pem,
                key_pem: matched.map(|(_, k, _)| k.clone()),
            },
            matched.map(|(p, _, _)| p.clone()),
        ));
    }
    let ends: Vec<_> = out
        .iter()
        .map(|(c, _)| (c.names.clone(), c.not_after.clone()))
        .collect();
    out.retain(|(c, _)| {
        let carried = c.not_after.as_str() > now_iso
            || c.domain.as_ref().is_some_and(|domain| {
                !ends.iter().any(|(names, end)| {
                    *end > c.not_after && crate::ssl_store::names_cover(names, domain)
                })
            });
        if !carried {
            let subject = c.domain.as_ref().or(c.names.first());
            leave(
                subject.map_or("", String::as_str),
                Some(&c.not_after),
                expired(&c.not_after),
            );
        }
        carried
    });
    for (subject, end) in unserved {
        let served = |c: &CertificateChoice| c.domain.as_ref() == Some(&subject);
        if !out.iter().any(|(c, _)| served(c) && c.not_after == end) {
            leave(&subject, Some(&end), expired(&end));
        }
    }
    for (path, _, _) in &keys {
        if !out.iter().any(|(_, p)| p.as_ref() == Some(path)) {
            s.warn(
                "ssl-key-unused",
                format!("{path} matches no imported certificate and was not copied"),
                None,
            );
        }
    }
    (out.into_iter().map(|(c, _)| c).collect(), left)
}

/// `command` with each panel's own PHP programs under the name `os` has for the same version, or for
/// the nearest one it can have, as the sites get it.
fn php_programs(command: &str, os: &xpanel_os::types::XpanelOsProfile) -> String {
    static PHP: OnceLock<Regex> = OnceLock::new();
    let php = re(
        &PHP,
        r"(^|[\s;&|('\x22=`])(?:/opt/cpanel/ea-php|/usr/(?:local/)?bin/(?:ea-)?php|/opt/alt/php|/opt/plesk/php/|/usr/local/php|/www/server/php/|/usr/local/lsws/lsphp|/opt/remi/php)([5-9])\.?(\d)(?:(?:/root)?(?:/usr)?/bin/(?:ls)?php)?($|[\s;&|)'\x22`])",
    );
    php.replace_all(command, |c: &regex::Captures<'_>| {
        let versions = os.php_versions().iter().copied();
        v::nearest_php_version(&format!("{}.{}", &c[2], &c[3]), versions)
            .and_then(|version| os.php_binary(version).ok())
            .map_or_else(
                || c[0].to_owned(),
                |here| format!("{}{here}{}", &c[1], &c[4]),
            )
    })
    .into_owned()
}

/// A crontab's command as the script it is here, run by the account itself. Cron takes the
/// backslash off `\%`, a shell leaves it between quotes; and the account needs no `sudo` to be the
/// login its old server ran this as.
fn own_command(command: &str) -> String {
    static AS_LOGIN: OnceLock<Regex> = OnceLock::new();
    let as_login = re(
        &AS_LOGIN,
        r"(^|[\s;&|('\x22`])sudo(?:\s+-[nHE]+)*\s+-u\s*([\w.-]+)\s+([^\s-])",
    );
    let command = command.replace(r"\%", "%");
    as_login
        .replace_all(&command, |c: &regex::Captures<'_>| match &c[2] {
            "root" => c[0].to_owned(),
            _ => format!("{}{}", &c[1], &c[3]),
        })
        .into_owned()
}

/// The account crontab as jobs in the new home. A variable goes before the command of each job
/// after it, as cron gives it to them; those that steer cron itself and `@reboot` are reported, not
/// imported. Every imported job starts paused so the owner reviews it before it runs here; `held`
/// says why a conversion, which switches the others on again, leaves one so.
fn build_cron(s: &mut ReadState) -> Vec<Value> {
    static SCHEDULE: OnceLock<Regex> = OnceLock::new();
    static VAR: OnceLock<Regex> = OnceLock::new();
    static KEYWORD: OnceLock<Regex> = OnceLock::new();
    static FIELDS: OnceLock<Regex> = OnceLock::new();
    static SUDO: OnceLock<Regex> = OnceLock::new();
    static INPUT: OnceLock<Regex> = OnceLock::new();
    let Some(text) = s.cron.clone() else {
        return Vec::new();
    };
    let schedule_re = re(
        &SCHEDULE,
        r"^(@(yearly|annually|monthly|weekly|daily|hourly)|[0-9*/,-]{1,64} [0-9*/,-]{1,64} [0-9*/,-]{1,64} [0-9A-Za-z*/,-]{1,64} [0-9A-Za-z*/,-]{1,64})$",
    );
    let new_home = s.new_home();
    // Programs that came with the source panel and are not on this server.
    const PANEL_PROGRAMS: [&str; 14] = [
        "/opt/plesk/",
        "/opt/psa/",
        "/opt/cpanel/",
        "/usr/local/cpanel/",
        "/usr/local/bin/ea-php",
        "/usr/local/bin/php",
        "/usr/local/hestia/",
        "/usr/local/directadmin/",
        "/usr/local/CyberCP/",
        "/www/server/",
        "/etc/webmin/",
        "/usr/share/webmin/",
        "/usr/libexec/webmin/",
        "/home/clp/",
    ];
    // They choose cron's own shell, home and clock, not something a command reads.
    const OF_CRON: [&str; 6] = [
        "SHELL",
        "HOME",
        "LOGNAME",
        "USER",
        "CRON_TZ",
        "CONTENT_TYPE",
    ];
    let os = xpanel_os::profiles::detect_os().ok();
    let mut panel_programs = Vec::new();
    let mut with_sudo = Vec::new();
    let mut with_input = Vec::new();
    let mut jobs = Vec::new();
    let mut variables = std::collections::BTreeMap::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if re(&VAR, r"^[A-Za-z_][A-Za-z0-9_]*\s*=").is_match(line) {
            let (name, value) = line.split_once('=').unwrap_or((line, ""));
            let (name, value) = (name.trim(), value.trim());
            let quote = |q: char| value.strip_prefix(q)?.strip_suffix(q);
            let value = quote('"').or_else(|| quote('\'')).unwrap_or(value);
            if name == "MAILTO" {
                s.cron_mailto.push(clip(value, 200));
                continue;
            }
            let mut value =
                formats::rehome(value, &s.old_homes, &new_home).unwrap_or_else(|| value.to_owned());
            let mut whole = !OF_CRON.contains(&name);
            let mut rest = "";
            if name == "PATH" {
                // This server's own folders stay in reach; one it does not have is left out.
                let ours = [
                    "/usr/local/sbin",
                    "/usr/local/bin",
                    "/usr/sbin",
                    "/usr/bin",
                    "/sbin",
                    "/bin",
                ];
                let (kept, lost): (Vec<&str>, Vec<&str>) = value
                    .split(':')
                    .filter(|dir| !dir.is_empty() && !ours.contains(dir))
                    .partition(|dir| dir.starts_with(&new_home) || Path::new(dir).is_dir());
                whole = lost.is_empty();
                value = kept.join(":");
                rest = r#":"$PATH""#;
            }
            if name == "PATH" && value.is_empty() {
                variables.remove(name);
            } else if whole || name == "PATH" {
                let value = value.replace('\'', r"'\''");
                variables.insert(name.to_owned(), format!("export {name}='{value}'{rest}; "));
            }
            if whole {
                continue;
            }
            let name = clip(name, 32);
            s.warn(
                "cron-variable-skipped",
                format!("cron variable {name} is not imported"),
                None,
            );
            continue;
        }
        let parsed = re(&KEYWORD, r"^(@\w+)\s+(.+)$")
            .captures(line)
            .or_else(|| re(&FIELDS, r"^(\S+\s+\S+\s+\S+\s+\S+\s+\S+)\s+(.+)$").captures(line))
            .map(|c| {
                let command = own_command(&c[2]);
                let command = formats::rehome(&command, &s.old_homes, &new_home).unwrap_or(command);
                let command = os
                    .as_ref()
                    .map_or_else(|| command.clone(), |os| php_programs(&command, os));
                let set: String = variables.values().map(String::as_str).collect();
                (
                    c[1].split_whitespace().collect::<Vec<_>>().join(" "),
                    set + &command,
                )
            });
        let ok = parsed.as_ref().is_some_and(|(sched, cmd)| {
            schedule_re.is_match(sched) && !cmd.is_empty() && cmd.len() <= 4096 && !has_control(cmd)
        });
        let Some((schedule, command)) = parsed.filter(|_| ok) else {
            s.warn(
                "cron-line-skipped",
                format!(
                    "cron line \"{}\" is not a supported schedule",
                    clip(line, 60)
                ),
                None,
            );
            continue;
        };
        if jobs.len() >= MAX_CRON_JOBS {
            s.warn(
                "cron-line-skipped",
                format!("more than {MAX_CRON_JOBS} cron jobs; the rest were not imported"),
                None,
            );
            break;
        }
        let mut held = s.cron_held.get(line).copied();
        if PANEL_PROGRAMS
            .iter()
            .any(|p| command.contains(p) && !Path::new(p).is_file())
        {
            panel_programs.push(clip(&command, 80));
            held = held.or(Some("cron-source-program"));
        }
        if re(&SUDO, r"(^|[\s;&|('\x22`/])sudo\s").is_match(&command) {
            with_sudo.push(clip(&command, 80));
            held = held.or(Some("cron-needs-sudo"));
        }
        // Cron ends the command there and gives it the rest as its input.
        if re(&INPUT, r"[^\\]%").is_match(line) {
            with_input.push(clip(&command, 80));
            held = held.or(Some("cron-percent"));
        }
        let mut job = json!({ "schedule": schedule, "command": command });
        if let Some(why) = held {
            job["held"] = json!(why);
        }
        jobs.push(job);
    }
    if !panel_programs.is_empty() {
        s.warn(
            "cron-source-program",
            format!(
                "{} cron jobs run a program of the source panel, which this server does not have; name this server's program before enabling them: {}",
                panel_programs.len(),
                clip(&panel_programs.join("; "), 300)
            ),
            None,
        );
    }
    if !with_sudo.is_empty() {
        s.warn(
            "cron-needs-sudo",
            format!(
                "{} cron jobs use sudo, which an account cannot use on this server; change their commands before enabling them: {}",
                with_sudo.len(),
                clip(&with_sudo.join("; "), 300)
            ),
            None,
        );
    }
    if !with_input.is_empty() {
        s.warn(
            "cron-percent",
            format!(
                "{} cron jobs hold a % without a backslash before it: the old server ended the command there and gave it the rest as input, this server runs the whole line; check them before enabling them: {}",
                with_input.len(),
                clip(&with_input.join("; "), 300)
            ),
            None,
        );
    }
    let path = format!("cron/{}", s.source_user);
    // Nothing runs in a closed account: the import switches these on, and they start with it.
    let with_account = if s.suspended {
        jobs.iter().filter(|j| j["held"].is_null()).count()
    } else {
        0
    };
    if with_account > 0 {
        s.warn(
            "cron-with-account",
            format!(
                "{with_account} cron jobs that ran before the account was suspended run again once it is unsuspended"
            ),
            Some(&path),
        );
    }
    let paused = jobs.len() - with_account;
    if paused > 0 {
        s.warn(
            "cron-paused",
            format!("{paused} cron jobs imported and paused until the owner reviews them"),
            Some(&path),
        );
    }
    jobs
}

/// The archive's Leech Protection folders, checked by the rules the Leech Protection page saves
/// with: what xPanel enforces, and one refusal per other folder.
fn build_leech(s: &ReadState) -> (Vec<Value>, Vec<Value>) {
    let (mut folders, mut refused) = (Vec::new(), Vec::new());
    for (path, (max_logins, redirect)) in &s.leech_rules {
        let (alert, disable) = s.leech_conf.get(path).cloned().unwrap_or((None, false));
        let raw = json!({ "path": path, "maxLogins": max_logins, "redirectUrl": redirect, "alertEmail": alert, "disableUsers": disable });
        let checked = if folders.len() >= LEECH_MAX_FOLDERS {
            Err((
                "folders",
                format!("an account keeps at most {LEECH_MAX_FOLDERS} Leech Protection folders"),
            ))
        } else {
            crate::leech_protection::parse_folder(&raw).map_err(|e| {
                let field = e
                    .detail
                    .get("fields")
                    .and_then(|f| f[0]["field"].as_str())
                    .unwrap_or("settings")
                    .to_owned();
                let reason = match field.as_str() {
                    "path" => "the folder is not a canonical folder inside the home",
                    "maxLogins" => "the login limit is outside 1 to 1000",
                    "redirectUrl" => "the redirect is not an absolute http or https URL",
                    "alertEmail" => "the alert address is not a valid email address",
                    _ => "its settings are incomplete",
                };
                (
                    match field.as_str() {
                        "path" => "path",
                        "maxLogins" => "limit",
                        "redirectUrl" => "redirect",
                        "alertEmail" => "email",
                        _ => "settings",
                    },
                    reason.to_owned(),
                )
            })
        };
        match checked {
            Ok(f) => folders.push(serde_json::to_value(f).unwrap_or(raw)),
            Err((kind, reason)) => {
                let code = match kind {
                    "folders" => "leech-protection-folder-limit".to_owned(),
                    "settings" => "leech-protection-unreadable".to_owned(),
                    k => format!("leech-protection-{k}-unsupported"),
                };
                refused.push(json!({ "tag": "skipped", "code": code, "message": format!("Leech Protection on {} was not imported: {reason}; set it again after the import", clip(path, 200)), "path": clip(path, 512) }));
            }
        }
    }
    (folders, refused)
}

fn finalize(mut s: ReadState, now_iso: &str) -> Result<ReadResult> {
    let source = s.source_user.clone();
    if !s.home_seen {
        s.warn(
            "home-missing",
            "the archive holds no home folder: the site files, the mail and the mailbox list are not in it",
            None,
        );
    }
    if s.cp.is_none() {
        s.warn(
            "cp-file-missing",
            format!("cp/{source} is missing; plan limits and contact data are unknown"),
            None,
        );
    }
    if let Some(u) =
        s.cp.as_ref()
            .and_then(|cp| cp.get("USER"))
            .filter(|u| **u != source)
            .cloned()
    {
        s.warn(
            "cp-user-mismatch",
            format!("cp file names user {}", clip(&u, 32)),
            None,
        );
    }
    let primary = primary_domain_of(&s)?;
    let account = build_account(&mut s, &primary);
    let domains = build_domains(&mut s, &primary);
    let own: BTreeSet<String> = domains.iter().map(|d| d.name.clone()).collect();
    let (databases, map) = build_databases(&mut s);
    let (db_users, remote) = build_db_users(&mut s, &map);
    let zones = build_zones(&mut s, &own);
    s.panel_records(&zones);
    if s.cgi_dir && !s.cgi_used {
        s.clean("file", "public_html/cgi-bin", "empty cPanel CGI directory");
    }
    let mut mailboxes = build_mailboxes(&mut s, &own);
    let mut ftp_accounts = build_ftp(&mut s, &own, &mut mailboxes);
    let mail = build_mail(&mut s, &own);
    mailing_lists::add_mailman(&mut s, &own);
    s.add_inbox(&primary, &mut mailboxes, &ftp_accounts, &mail)?;
    // After the main inbox, whose address and password it shares.
    if let Some(line) = ftp_lines(&s).into_iter().find(|l| l.login == source) {
        let (rel, password) = (line.rel, line.password);
        let to = &mut ftp_accounts;
        add_own_ftp(&mut s, &own, &mut mailboxes, to, &primary, rel, &password);
    }
    // A server without a panel is packed in the same layout, with less in it.
    let panel = s.cp.as_ref().is_some_and(|cp| cp.get("SOURCE").is_none());
    formats::password_notices(&mut s, &db_users, &mailboxes, &ftp_accounts);
    let planned = Planned {
        account,
        domains,
        databases,
        db_users,
        remote,
        zones,
        mailboxes,
        ftp_accounts,
        mail,
        services: Services {
            web: Held::Read,
            php: Held::Read,
            databases: Held::Read,
            mail: Held::when(panel && s.home_seen),
            dns: Held::when(panel),
            ftp: Held::when(panel),
            cron: Held::Read,
            certificates: Held::Read,
            limits: Held::when(panel),
        },
    };
    php_handlers::notices(&mut s);
    let made = host_lines::made(&mut s)?;
    let php = s.php.to_json();
    let host_lines = host_lines::to_json(&s);
    let choices: BTreeMap<String, &str> = own
        .iter()
        .filter_map(|d| Some((d.clone(), mail_route::choice(s.cp.as_ref()?, d)?)))
        .collect();
    // cPanel names these pages for every site in its web server's settings, so no file of the site
    // says it.
    let pages: Vec<Value> = planned
        .domains
        .iter()
        .filter_map(|d| {
            let codes = s.error_pages.get(&d.doc_root)?;
            Some(json!({ "domain": d.name, "codes": codes }))
        })
        .collect();
    if s.recorder.is_some() {
        s.site_php =
            php_directives::of_planned_sites(&planned.domains, &s.server_php, |d| s.php.own.get(d));
    }
    let mut read = assemble(s, planned, now_iso)?;
    read.user_ini.extend(made);
    read.plan["phpSource"] = php;
    read.plan["hostLines"] = host_lines;
    read.plan["mailChoices"] = json!(choices);
    read.plan["errorPages"] = json!(pages);
    Ok(read)
}

/// What a format's reader made from its own records; `assemble` adds what every format shares.
struct Planned {
    account: Value,
    domains: Vec<PlanDomain>,
    databases: Vec<Value>,
    db_users: Vec<Value>,
    remote: Vec<String>,
    zones: Vec<Value>,
    mailboxes: Vec<Value>,
    ftp_accounts: Vec<Value>,
    mail: Vec<Value>,
    services: Services,
}

/// What a PHP-FPM pool of the source allowed, as far as its settings say so: the pages it ran at
/// once, and the seconds after which it ended one (0 for never).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct PhpPool {
    workers: Option<u64>,
    seconds: Option<u64>,
}

impl PhpPool {
    /// Takes one setting of the pool, in the form PHP-FPM reads it. Answers whether it is kept.
    fn set(&mut self, name: &str, value: &str) -> bool {
        match name {
            "pm.max_children" => self.workers = value.parse().ok().filter(|n| *n > 0),
            "request_terminate_timeout" => {
                let digits = value.trim_end_matches(['s', 'm', 'h', 'd']);
                let unit = match &value[digits.len()..] {
                    "m" => 60,
                    "h" => 3600,
                    "d" => 86_400,
                    _ => 1,
                };
                self.seconds = digits.parse::<u64>().ok().map(|n| n.saturating_mul(unit));
            }
            _ => return false,
        }
        true
    }
}

/// Names what the pools of the source allowed the sites and this server does not.
fn name_pools(s: &mut ReadState) {
    const SECONDS: u64 = xpanel_os::web_backend::REQUEST_SECONDS as u64;
    const WORKERS: u64 = v::FPM_MAX_CHILDREN as u64;
    let mut times: BTreeMap<u64, Vec<String>> = BTreeMap::new();
    let mut sizes: BTreeMap<u64, Vec<String>> = BTreeMap::new();
    for (site, pool) in &s.php_pools {
        // Zero ends no page. A shorter time than here takes nothing from the site.
        if let Some(n) = pool.seconds.filter(|n| *n == 0 || *n > SECONDS) {
            times.entry(n).or_default().push(site.clone());
        }
        if let Some(n) = pool.workers.filter(|n| *n > WORKERS) {
            sizes.entry(n).or_default().push(site.clone());
        }
    }
    for (seconds, sites) in times {
        let sites = clip(&sites.join(", "), 400);
        s.warn(
            "php-time-limit",
            match seconds {
                0 => format!("a PHP page of {sites} that runs longer than {SECONDS} seconds is ended here; the old server ended none"),
                n => format!("a PHP page of {sites} that runs longer than {SECONDS} seconds is ended here; the old server ended it after {n} seconds"),
            },
            None,
        );
    }
    for (n, sites) in sizes {
        let sites = clip(&sites.join(", "), 400);
        s.warn(
            "php-workers",
            format!("PHP of {sites} ran up to {n} pages at once on the old server; here it runs at most {WORKERS}"),
            None,
        );
    }
}

/// The disk space the files of the account take, and the limit that leaves them room to grow (a
/// tenth, at least 1 GiB), in MB. A limit of the source below what they take rises to that one and
/// is named: a home at its limit takes no file, no session and no letter.
fn disk_space(s: &mut ReadState, account: &mut Value) -> (u64, u64) {
    let used = s.blocks.div_ceil(256);
    let room = used + (used / 10).max(1024);
    if let Some(limit) = account["diskQuotaMb"].as_u64().filter(|mb| *mb < used) {
        account["diskQuotaMb"] = json!(room);
        s.warn(
            "disk-limit-raised",
            format!("the files of this account take {used} MB, more than its limit of {limit} MB at the source; its limit here is {room} MB"),
            None,
        );
    }
    (used, room)
}

/// What a source says of one service of an account.
#[derive(Clone, Copy)]
enum Held {
    /// Its records were read: the account has what was found, and nothing when nothing was.
    Read,
    /// The source has no such service.
    Never,
    /// This archive does not say whether the account has it.
    Unsaid,
}

impl Held {
    fn when(read: bool) -> Self {
        if read { Self::Read } else { Self::Unsaid }
    }

    fn word(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Never => "never",
            Self::Unsaid => "unsaid",
        }
    }
}

/// Every service an account can have. Each reader answers for all of them, so that one it does not
/// read is told in the review and never left out in silence. The programs that run for the
/// account are in no archive: [`server_facts`] answers for them.
struct Services {
    web: Held,
    php: Held,
    databases: Held,
    mail: Held,
    dns: Held,
    ftp: Held,
    cron: Held,
    certificates: Held,
    limits: Held,
}

/// `folder` of the home with each link on its way followed: an FTP login here opens no folder
/// behind a link. A path that goes round in circles stays as it is.
fn behind_links(links: &BTreeMap<String, String>, folder: &str) -> String {
    let mut at = folder.to_owned();
    for _ in 0..16 {
        let ends = at.match_indices('/').map(|(end, _)| end);
        let Some((end, to)) = ends
            .chain([at.len()])
            .find_map(|end| Some((end, links.get(&at[..end])?)))
        else {
            return at;
        };
        at = formats::join(to, at[end..].trim_start_matches('/'));
    }
    folder.to_owned()
}

/// Adds the PHP settings a site has of its own to its entry of the plan.
fn own_php_ini<'a>(domain: &mut Value, own: impl Iterator<Item = (&'a String, &'a String)>) {
    for (key, value) in own {
        domain["phpIni"][key] = json!(value);
    }
}

/// The domains that have mail at the source, or a DKIM key in its DNS.
fn domains_with_mail(
    mailboxes: &[Value],
    mail: &[Value],
    lists: &[Value],
    zones: &[Value],
) -> BTreeSet<String> {
    let addresses =
        (mailboxes.iter().map(|m| &m["address"])).chain(lists.iter().map(|l| &l["address"]));
    let of_address = addresses.filter_map(|a| Some(a.as_str()?.rsplit_once('@')?.1.to_owned()));
    let routed = (mail.iter().filter(|d| routes_mail(d))).filter_map(|d| d["domain"].as_str());
    let keys = zones.iter().flat_map(|z| {
        let zone = z["zone"].as_str().unwrap_or_default();
        let texts = z["records"].as_array().into_iter().flatten();
        texts.filter(|r| r["type"] == "TXT").filter_map(move |r| {
            let name = r["name"].as_str()?.trim_end_matches('.');
            let (_, domain) = name.split_once("._domainkey")?;
            Some(match domain.trim_start_matches('.') {
                "" => zone.to_owned(),
                full if full == zone || full.ends_with(&format!(".{zone}")) => full.to_owned(),
                part => format!("{part}.{zone}"),
            })
        })
    });
    of_address
        .chain(routed.map(str::to_owned))
        .chain(keys)
        .collect()
}

/// Whether a domain's mail settings do more than reject unknown recipients, as every domain here
/// does by default.
fn routes_mail(d: &Value) -> bool {
    d["defaultAddress"]["kind"] != "reject"
        || d["forwardDomain"].is_string()
        || (d["forwarders"].as_array()).is_some_and(|rows| !rows.is_empty())
}

/// Certificates, DKIM keys, cron jobs and Leech Protection, then the plan and its notices.
fn assemble(mut s: ReadState, p: Planned, now_iso: &str) -> Result<ReadResult> {
    let Planned {
        mut account,
        domains,
        databases,
        db_users,
        remote,
        zones,
        mut mailboxes,
        mut ftp_accounts,
        mut mail,
        services,
    } = p;
    for login in mailboxes.iter_mut().chain(&mut ftp_accounts) {
        if let Some(folder) = login["ftpDir"].as_str() {
            login["ftpDir"] = json!(behind_links(&s.home_links, folder));
        }
    }
    if !ftp_accounts.is_empty() {
        s.warn(
            "ftp-needs-encryption",
            "FTP programs must sign in with encryption here (explicit TLS on port 21), unless this server's FTP settings allow sign-ins without it",
            None,
        );
    }
    let own: BTreeSet<String> = domains.iter().map(|d| d.name.clone()).collect();
    let (certificates, certificates_left) = select_certificates(&mut s, &domains, now_iso);
    // A moved key keeps signing under the source's selector, which the imported zone publishes.
    let (short_keys, dkim): (BTreeMap<_, _>, BTreeMap<_, _>) = std::mem::take(&mut s.dkim)
        .into_iter()
        .filter(|(d, _)| own.contains(d))
        .partition(|(_, (_, pem))| crate::opendkim::is_short_key(pem));
    if !short_keys.is_empty() {
        let names: Vec<&str> = short_keys.keys().map(String::as_str).collect();
        s.warn(
            "dkim-keys-not-imported",
            format!(
                "the old DKIM key of {} is shorter than 2048 bits and does not move; mail is signed with a new key, so publish its DKIM TXT record",
                clip(&names.join(", "), 300)
            ),
            None,
        );
    }
    let mailed = domains_with_mail(&mailboxes, &mail, &s.mailing_lists, &zones);
    let new_keys: Vec<&str> = own
        .iter()
        .filter(|d| !dkim.contains_key(*d) && !short_keys.contains_key(*d) && mailed.contains(*d))
        .map(String::as_str)
        .collect();
    // Where no mail server runs, no mail of these domains was ever signed.
    if !new_keys.is_empty() && !matches!(services.mail, Held::Never) {
        s.warn(
            "dkim-keys-not-imported",
            format!(
                "{} get a new DKIM key; publish its DKIM TXT record",
                clip(&new_keys.join(", "), 300)
            ),
            None,
        );
    }
    let cron = build_cron(&mut s);
    if !s.home_named.is_empty() {
        s.warn(
            "home-path-in-files",
            format!(
                "these files named the old home folder by its full path and name the new one here: {}",
                clip(&s.home_named.join(", "), 600)
            ),
            None,
        );
    }
    if !s.home_left.is_empty() {
        s.warn(
            "home-path-left",
            format!(
                "these files name the old home folder by its full path beside serialized values whose length cannot be told, so they were left as they are; correct the path there by hand: {}",
                clip(&s.home_left.join(", "), 600)
            ),
            None,
        );
    }
    let (used_mb, room_mb) = disk_space(&mut s, &mut account);
    name_pools(&mut s);
    let user_ini = php_settings(&mut s, &domains);
    let encoded = source_php::encoded_folders(&s.php_encoded);
    let phtml = source_php::encoded_folders(&s.phtml);
    let no_charset: Vec<String> = s
        .php_connects
        .iter()
        .filter(|(_, (connects, names))| *connects && !names)
        .map(|(site, _)| site.clone())
        .collect();
    account["suspended"] = json!(s.suspended);
    source_account(&mut s, &mut account);
    if s.suspended {
        s.warn(
            "account-suspended",
            "the account is suspended at the source and arrives suspended; unsuspend it when it may serve again",
            None,
        );
    }
    let off: Vec<&str> = domains
        .iter()
        .filter(|d| d.suspended)
        .map(|d| d.name.as_str())
        .collect();
    if !off.is_empty() {
        s.warn(
            "site-suspended",
            format!(
                "{} are switched off at the source and arrive suspended; unsuspend each when it may serve again",
                clip(&off.join(", "), 400)
            ),
            None,
        );
    }
    if !s.postgresql.is_empty() {
        let names: Vec<String> = std::mem::take(&mut s.postgresql).into_iter().collect();
        s.warn(
            "postgresql-unsupported",
            format!(
                "PostgreSQL databases are not moved: {}; move each with pg_dump and psql after the import",
                clip(&names.join(", "), 400)
            ),
            None,
        );
    }
    if !s.spam.left.is_empty() {
        let left = clip(&s.spam.left.join("; "), 400);
        s.warn(
            "spam-not-carried",
            format!("these spam filter settings have no counterpart here; the spam scores of this server are its own, so choose them in Spam Filters: {left}"),
            None,
        );
    }
    let (leech, leech_refused) = build_leech(&s);
    if s.warning_count > s.warnings.len() {
        let more = s.warning_count - s.warnings.len();
        s.warnings.push(
            json!({ "code": "warnings-truncated", "message": format!("{more} more warnings") }),
        );
    }
    mail.retain(routes_mail);
    let mut unmapped: Vec<Value> = s
        .warnings
        .iter()
        .map(|w| {
            let tag = match w["code"].as_str().unwrap_or("") {
                "cron-paused"
                | "cron-with-account"
                | "cron-off-at-source"
                | "cron-source-program"
                | "cron-needs-sudo"
                | "cron-percent"
                | "account-suspended"
                | "site-suspended" => "paused",
                "password-not-kept"
                | "database-password-not-kept"
                | "mailbox-password-not-kept"
                | "ftp-password-not-kept"
                | "protected-directory-users" => "reset",
                "filters-not-imported" => "partial",
                "htaccess-home-path"
                | "htaccess-php-settings"
                | "account-renamed"
                | "account-password-kept"
                | "redirect-path-not-kept"
                | "autoresponder-subject-changed"
                | "autoresponder-tags-kept"
                | "mailing-list-changed"
                | "database-definers"
                | "database-collations"
                | "disk-limit-raised"
                | "php-time-limit"
                | "php-workers"
                | "no-limits"
                | "web-config-kept"
                | "special-mode-bits" => "changed",
                _ => "skipped",
            };
            let mut item = w.clone();
            item["tag"] = json!(tag);
            item
        })
        .collect();
    unmapped.extend(leech_refused);
    let sites = domains.iter().filter(|d| d.kind != "alias");
    let forwarders = mail
        .iter()
        .map(|d| d["forwarders"].as_array().map_or(0, Vec::len))
        .sum::<usize>();
    let limits = match services.limits {
        Held::Never => 0,
        _ => account["caps"].as_object().map_or(0, serde_json::Map::len),
    };
    let services: Vec<Value> = [
        ("web", services.web, sites.clone().count()),
        (
            "php",
            services.php,
            sites
                .filter_map(|d| d.php_version.as_deref())
                .collect::<BTreeSet<_>>()
                .len(),
        ),
        ("databases", services.databases, databases.len()),
        ("mail", services.mail, mailboxes.len() + forwarders),
        ("dns", services.dns, zones.len()),
        ("ftp", services.ftp, ftp_accounts.len()),
        ("cron", services.cron, cron.len()),
        ("certificates", services.certificates, certificates.len()),
        ("limits", services.limits, limits),
        ("programs", Held::Unsaid, 0),
    ]
    .into_iter()
    .map(|(name, held, found)| json!({ "service": name, "held": held.word(), "found": found }))
    .collect();
    // A repository inside another one is a part of it.
    let repositories: Vec<Value> = s
        .repositories
        .iter()
        .filter(|r| {
            !r.match_indices('/')
                .any(|(at, _)| s.repositories.contains(&r[..at]))
        })
        .map(|r| json!({ "path": r }))
        .collect();
    let mut calendars: Vec<Value> = (s.calendars.iter())
        .map(|(user, n)| json!({ "user": names::shown(user), "entries": n }))
        .collect();
    if s.calendar_attachments > 0 {
        calendars.push(json!({ "left": "attachments", "entries": s.calendar_attachments }));
    }
    if s.calendar_shares {
        calendars.push(json!({ "left": "shares" }));
    }
    let application_source = applications::to_json(&mut s);
    let plan = json!({
        "format": s.format,
        "services": services,
        "applicationSource": application_source,
        "spam": s.spam.plan(),
        "gitRepositories": repositories,
        "cleanup": s.cleanup,
        "topDir": s.top,
        "sourceUsername": s.source_user,
        "account": account,
        "domains": domains
            .iter()
            .map(|d| {
                let mut plan = d.to_json();
                own_php_ini(&mut plan, s.system_php.get(&d.name).into_iter().flatten());
                let pool = s.php_pools.get(&d.name);
                plan["phpWorkers"] = json!(pool.and_then(|p| p.workers));
                plan
            })
            .collect::<Vec<_>>(),
        "phpEncoded": encoded,
        "phtml": phtml,
        "phpNoCharset": no_charset,
        "databases": databases,
        "dbUsers": db_users,
        "remoteDbHosts": remote,
        "dnsZones": zones,
        "mailboxes": mailboxes,
        "webmailCalendars": calendars,
        "ftpAccounts": ftp_accounts,
        "dkimKept": dkim.keys().collect::<Vec<_>>(),
        "mail": mail,
        "autoresponders": s.autoresponders,
        "mailFilters": s.mail_filters,
        "mailingLists": s.mailing_lists,
        "certificates": certificates.iter().map(|c| json!({ "names": c.names, "domain": c.domain, "notAfter": c.not_after, "hasKey": c.key_pem.is_some(), "issuer": c.issuer, "acme": c.acme })).collect::<Vec<_>>(),
        "certificatesLeft": certificates_left,
        "cronJobs": cron,
        "cronMailto": s.cron_mailto,
        "leechProtection": leech,
        "passwordFolders": s.password_folders,
        "home": { "files": s.files, "directories": s.directories, "symlinks": s.symlinks, "bytes": s.bytes, "skipped": s.skipped, "usedMb": used_mb, "roomMb": room_mb },
        "warnings": s.warnings,
    });
    Ok(ReadResult {
        plan,
        unmapped,
        certificates,
        dkim,
        user_ini,
    })
}

/// The issuers whose certificates are renewed through ACME, as their distinguished name names
/// them.
fn acme_issuer(issuer: &str) -> bool {
    const ACME: [&str; 6] = [
        "O=Let's Encrypt",
        "O=ZeroSSL",
        "O=Google Trust Services",
        "O=Buypass",
        "CN=Sectigo Public Server Authentication CA DV",
        "O=SSL Corporation",
    ];
    ACME.iter().any(|a| issuer.contains(a))
}

/// What the source panel's own records say of the account, kept in its words for the mapping
/// report: each limit and feature with the name it has here, the login shell and the reseller
/// that owns it.
fn source_account(s: &mut ReadState, account: &mut Value) {
    let shell = s.shell.clone().filter(|v| !v.is_empty());
    let login = shell.as_deref().is_some_and(|path| {
        !["nologin", "false", "noshell", "sync"]
            .iter()
            .any(|n| path.rsplit('/').next() == Some(*n))
    });
    if login {
        s.warn(
            "shell-converted",
            format!(
                "the account signed in with the shell {} at the source; it gets the jailed shell here",
                clip(shell.as_deref().unwrap_or_default(), 100)
            ),
            None,
        );
    }
    account["limits"] = json!(s.source_limits);
    account["features"] = json!(s.source_features);
    account["shell"] = json!(shell);
    if let Some(owner) = s.source_owner.clone().filter(|o| o != "root") {
        account["owner"] = json!(owner);
    }
}

/// The review of the PHP lines found in `.htaccess` files, and each `.user.ini` the restore
/// writes for them. PHP-FPM reads a `.user.ini` from a script's folder up to its site's folder.
fn php_settings(s: &mut ReadState, domains: &[PlanDomain]) -> Vec<UserIniFile> {
    let list = |names: &[String]| clip(&names.join(", "), 600);
    if !s.php_guarded.is_empty() {
        s.warn(
            "htaccess-php-settings",
            format!(
                "the PHP settings in {} are behind <IfModule mod_php.c> here and in the .user.ini beside each file: this server runs PHP through PHP-FPM, which reads them there",
                list(&s.php_guarded)
            ),
            None,
        );
    }
    if !s.php_unread.is_empty() {
        s.warn(
            "htaccess-php-unread",
            format!(
                "{} have PHP settings between sections that do not pair up and were left as they are; their folders may answer 500 until those lines are removed",
                list(&s.php_unread)
            ),
            None,
        );
    }
    // The folder of the site that serves a path.
    let site_of = |folder: &str| {
        domains
            .iter()
            .flat_map(PlanDomain::doc_roots)
            .filter(|root| {
                root.is_empty() || folder == *root || folder.starts_with(&format!("{root}/"))
            })
            .max_by_key(|root| root.len())
            .map(|root| if root.is_empty() { "." } else { root }.to_owned())
    };
    let mut short: BTreeMap<String, u64> = BTreeMap::new();
    for (folder, mtime) in std::mem::take(&mut s.php_short_tags) {
        if let Some(root) = site_of(&folder) {
            let newest = short.entry(root).or_default();
            *newest = mtime.max(*newest);
        }
    }
    let mut connects: BTreeMap<String, (bool, bool)> = BTreeMap::new();
    for (folder, seen) in std::mem::take(&mut s.php_connects) {
        if let Some(root) = site_of(&folder) {
            let all = connects.entry(root).or_default();
            *all = (all.0 || seen.0, all.1 || seen.1);
        }
    }
    // Whether they matter the two database servers say: `source_php::connections`.
    s.php_connects = connects;
    // Whether they matter the source's own PHP says: `source_php::encoded`.
    s.php_encoded
        .retain(|(_, folder), _| site_of(folder).is_some());
    // PHP stays off where the old server had it off.
    let off = &s.php.off;
    s.phtml.retain(|(_, folder), _| {
        site_of(folder).is_some() && !off.iter().any(|o| Path::new(folder).starts_with(o))
    });
    if !short.is_empty() {
        let sites: Vec<String> = short.keys().cloned().collect();
        s.warn(
            "php-short-tags",
            format!(
                "PHP code in {} opens with <?, which this server would show to visitors as text; short_open_tag is on in the .user.ini of each of these folders",
                list(&sites)
            ),
            None,
        );
    }
    for (folder, mtime) in short {
        let ini = s.php_ini.entry(folder).or_default();
        ini.mtime = ini.mtime.max(mtime);
        if !ini.carried.iter().any(|(k, _)| k == "short_open_tag") {
            ini.carried
                .push(("short_open_tag".to_owned(), "On".to_owned()));
        }
    }
    let now = std::time::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_secs();
    for (folder, key, value) in std::mem::take(&mut s.site_php) {
        let file = formats::join(&behind_links(&s.home_links, &folder), ".user.ini");
        let ini = s.php_ini.entry(parent_dir(&file)).or_default();
        // The folder's own `.htaccess` wins, as it did at the source.
        if !ini.carried.iter().any(|(k, _)| *k == key) {
            ini.mtime = ini.mtime.max(now);
            ini.carried.push((key, value));
        }
    }
    let mut not_carried = std::mem::take(&mut s.php_not_carried);
    let (mut files, mut above) = (Vec::new(), Vec::new());
    for (folder, ini) in std::mem::take(&mut s.php_ini) {
        let rel = if folder == "." {
            ".user.ini".to_owned()
        } else {
            format!("{folder}/.user.ini")
        };
        if ini.unmerged {
            if !ini.carried.is_empty() {
                not_carried.push(format!(
                    "every setting of {folder}/.htaccess ({rel} is too large to add to)"
                ));
            }
            continue;
        }
        let in_site = domains.iter().flat_map(PlanDomain::doc_roots).any(|root| {
            let root = behind_links(&s.home_links, root);
            root.is_empty() || folder == root || folder.starts_with(&format!("{root}/"))
        });
        if !ini.carried.is_empty() && !in_site {
            above.push(rel.clone());
        }
        let made = ini.held.is_none();
        let (mode, mtime, body) = ini.held.unwrap_or((0o644, ini.mtime, Vec::new()));
        let merged = php_directives::merged_user_ini(&body, &ini.carried);
        if merged.is_some() || !made {
            files.push(UserIniFile {
                rel,
                mode,
                mtime,
                body: merged.unwrap_or(body),
                made,
            });
        }
    }
    if !not_carried.is_empty() {
        s.warn(
            "php-settings-not-carried",
            format!(
                "PHP settings that a .user.ini cannot hold were left out: {}; set them in the PHP settings of the domain",
                list(&not_carried)
            ),
            None,
        );
    }
    if !above.is_empty() {
        s.warn(
            "php-settings-above-site",
            format!(
                "{} are above every site's folder, where PHP-FPM reads no .user.ini; set their settings in the PHP settings of the domain",
                list(&above)
            ),
            None,
        );
    }
    files
}

// --- Host side ----------------------------------------------------------------------------------

/// Whether `id` is an identifier as this server writes them.
fn is_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|u| u.hyphenated().to_string() == id)
}

/// The uploaded or fetched archive of import `id`, opened without following links.
pub fn open_archive(state_root: &Path, id: &str) -> Result<(PathBuf, std::fs::File)> {
    if !is_id(id) {
        return Err(invalid("invalid archive reference"));
    }
    let path = state_root
        .join("server/transfers/cpanel")
        .join(format!("{id}.tar.gz"));
    if let Ok(f) = crate::peer_auth::open_nofollow_readonly(&path)
        && f.metadata().is_ok_and(|m| m.is_file())
    {
        return Ok((path, f));
    }
    Err(xpanel_err(
        ErrorCode::NotFound,
        "the cPanel archive is not on this server",
    ))
}

/// The size and digest of an archive; the job that asks sees the bytes read of all.
pub(crate) fn sha256_of(f: &mut std::fs::File) -> Result<(u64, String)> {
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut total = 0u64;
    let size = f.metadata().ok().map(|m| m.len());
    loop {
        let n = f.read(&mut buf).map_err(io_err)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        hash.update(&buf[..n]);
        crate::job_progress::bytes(total, size);
    }
    Ok((total, hex_lower(&hash.finalize())))
}

fn now_iso() -> String {
    crate::ports::now_iso_utc()
}

/// The steps of a job that reads an archive (`restore.cpanel-import.inspect`), in the order
/// [`inspect`] enters them.
pub const INSPECT_STEPS: &[&str] = &["check-archive", "read-archive"];

/// What finished read jobs found, until the API takes it. A plan holds password hashes, and the
/// result of a job is shown to whoever follows it.
static READS: Mutex<BTreeMap<String, Value>> = Mutex::new(BTreeMap::new());

/// The work of a read job: [`inspect`], whose answer waits for [`take_read`]. The job's own
/// result names the archive only.
pub(crate) fn inspect_job(
    state_root: &Path,
    id: &str,
    body: &Value,
    server: &ServerNames,
    ask: &mail_route::Ask<'_>,
) -> Result<Value> {
    let read = inspect(state_root, id, body, server, ask)?;
    let archive = json!({ "archive": id, "bytes": read["bytes"], "sha256": read["sha256"] });
    READS
        .lock()
        .expect("archive reads")
        .insert(id.to_owned(), read);
    Ok(archive)
}

/// Names in the stored review of import `id` the domains whose registrar publishes a DNSSEC key:
/// while it does, resolvers refuse a zone this server answers unsigned or signs with its own key.
/// A lookup that does not answer in time says nothing.
pub(crate) async fn note_signed_domains(executor: &crate::executor::LinuxHostExecutor, id: &str) {
    let names: Vec<(String, &'static str)> = READS
        .lock()
        .expect("archive reads")
        .get(id)
        .and_then(|read| read["plan"]["domains"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|d| d["name"].as_str())
        .filter(|name| !name.starts_with('*'))
        .map(|name| (name.to_owned(), "DS"))
        .collect();
    let limit = std::time::Duration::from_secs(20);
    let said = crate::network_tools::look_up_all(executor, &names, limit).await;
    let signed: Vec<String> = names
        .into_iter()
        .zip(said)
        .filter(|(_, said)| said["status"] == "answer")
        .map(|((name, _), _)| name)
        .collect();
    if let Some(read) = READS.lock().expect("archive reads").get_mut(id) {
        name_signed(read, &signed);
    }
}

fn name_signed(read: &mut Value, signed: &[String]) {
    if signed.is_empty() {
        return;
    }
    let mut result = ReadResult {
        plan: read["plan"].take(),
        unmapped: read["unmapped"].as_array().cloned().unwrap_or_default(),
        certificates: Vec::new(),
        dkim: BTreeMap::new(),
        user_ini: Vec::new(),
    };
    result.note(
        "review",
        "dnssec-keys-not-imported",
        format!(
            "the registrar publishes a DNSSEC key (DS) for these domains, and the keys of the old server do not move; before a domain points here, remove its DS record there, or sign its zone here and publish the new DS: {}",
            clip(&signed.join(", "), 1000)
        ),
    );
    read["plan"] = result.plan;
    read["unmapped"] = json!(result.unmapped);
}

/// The answer of the read job of import `id`, given once.
pub(crate) fn take_read(id: &str) -> Result<Value> {
    READS
        .lock()
        .expect("archive reads")
        .remove(id)
        .ok_or_else(|| xpanel_err(ErrorCode::ServiceUnavailable, "the archive reader stopped"))
}

/// Reads the archive without writing anything: its size, digest, plan and unmapped items. It
/// tells the job it runs in each step of [`INSPECT_STEPS`].
pub fn inspect(
    state_root: &Path,
    id: &str,
    body: &Value,
    server: &ServerNames,
    ask: &mail_route::Ask<'_>,
) -> Result<Value> {
    let target = match body.get("targetUsername") {
        None | Some(Value::Null) => None,
        Some(Value::String(t)) => Some(t.as_str()),
        Some(_) => return Err(invalid("invalid targetUsername")),
    };
    let (path, mut f) = open_archive(state_root, id)?;
    crate::job_progress::phase("check-archive");
    let (bytes, sha256) = sha256_of(&mut f)?;
    crate::job_progress::phase("read-archive");
    let mut read = formats::read_path(&path, target, Limits::default(), None, &now_iso())?;
    let source = crate::cpanel_fetch::facts::kept(state_root, id)?;
    let facts = &source["facts"];
    server_facts::add_db_users(&mut read, &facts["databaseUsers"]);
    db_names::leave_shared(&mut read, &body["movedDatabases"]);
    db_names::settle(&mut read, server)?;
    php_directives::note_large_uploads(&mut read, server.upload_mb);
    source_php::settle(&mut read, &source["php"]);
    source_php::inherit(&mut read, &facts["php"], server.upload_mb);
    source_php::extensions(&mut read, facts);
    source_php::encoded(&mut read, facts);
    source_php::phtml(&mut read, facts["phtml"].as_bool());
    let defaults = server.database_defaults.as_ref();
    source_php::connections(
        &mut read,
        facts,
        defaults.map(|(charset, _)| charset.as_str()),
    );
    server_facts::database_mode(&mut read, facts, defaults.map(|(_, mode)| mode.as_str()));
    let os = xpanel_os::profiles::detect_os().ok();
    if os.as_ref().is_some_and(|os| !os.crypt_reads_yescrypt()) {
        formats::without_yescrypt(&mut read);
    }
    source_php::tasks(&mut read, &facts["phpCommands"], |version| {
        let program = os.as_ref()?.php_binary(version).ok()?;
        Path::new(&program).is_file().then_some(program)
    });
    if let Some(os) = &os {
        source_php::task_settings(&mut read, &facts["php"], os);
    }
    mail_route::settle(&mut read, &facts["mail"]);
    mail_route::look_up(&mut read, &server.addresses, ask);
    host_lines::settle(&mut read, &facts["webFiles"]);
    let carried = applications::settle(&mut read, facts);
    server_facts::note(&mut read, facts, &carried);
    server_facts::cloudlinux(&mut read, &facts["lve"]);
    server_facts::unserved(&mut read, |program| Path::new(program).is_file());
    note_empty_mailboxes(&mut read);
    webmail::settle(&mut read, state_root, id)?;
    Ok(
        json!({ "archive": id, "bytes": bytes, "sha256": sha256, "plan": read.plan, "unmapped": read.unmapped }),
    )
}

/// Names the mailboxes whose mail folder the source did not send.
fn note_empty_mailboxes(read: &mut ReadResult) {
    let empty: Vec<&str> = read.plan["mailboxes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["hasMaildir"] == false)
        .filter_map(|m| m["address"].as_str())
        .collect();
    if empty.is_empty() {
        return;
    }
    let names = clip(&empty.join(", "), 1000);
    read.note(
        "review",
        "mail-not-carried",
        format!("these mailboxes came without a mail folder and arrive empty; one that nobody has used yet has none, so check the others on the old server: {names}"),
    );
}

/// Names the web server files the source's administrator wrote for the account: a site that lives
/// behind one, such as a proxy to an application, answers differently here without it.
pub(super) fn note_web_files(read: &mut ReadResult, files: &Value) {
    let names: Vec<&str> = files
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if names.is_empty() {
        return;
    }
    read.note(
        "skipped",
        "web-config-not-carried",
        format!(
            "the old server's administrator wrote web server settings for this account, which its archive does not hold: {}; set up here what its sites need of them, such as a proxy to an application",
            listed(&names, ", ", 600)
        ),
    );
}

/// Why GNU tar `--compare`, run as the account, did not compare the restored `home`: what tar
/// said first, or how it ended. `None` when it compared. A file its own owner may not read (no
/// owner read bit, or below a folder the owner may not enter) cannot be opened as that owner:
/// tar names it and exits 2, and that alone does not fail the comparison.
pub fn tar_compare_refusal(result: &crate::executor::CommandResult, home: &Path) -> Option<String> {
    const END: &str = "Exiting with failure status due to previous errors";
    const DENIED: &[&str] = &[
        ": Cannot open: Permission denied",
        ": Cannot stat: Permission denied",
        ": Cannot readlink: Permission denied",
    ];
    let errors: Vec<&str> = result
        .stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && tar_said(l) != Some(END))
        .collect();
    let excused = |line: &&str| {
        tar_said(line)
            .and_then(|said| DENIED.iter().find_map(|d| said.strip_suffix(d)))
            .is_some_and(|rel| owner_cannot_read(home, rel))
    };
    let compared = match result.code {
        0 | 1 => true,
        2 => !errors.is_empty() && errors.iter().all(excused),
        _ => false,
    };
    (!compared).then(|| {
        errors.iter().find(|l| !excused(l)).map_or_else(
            || format!("tar ended with status {}", result.code),
            |l| l.chars().take(200).collect(),
        )
    })
}

/// A message of tar, without the name tar was started by: `tar: ` or `/usr/bin/tar: `.
pub(crate) fn tar_said(line: &str) -> Option<&str> {
    line.split_once(": ")
        .filter(|(name, _)| *name == "tar" || name.ends_with("/tar"))
        .map(|(_, said)| said)
}

/// A name as GNU tar prints it in the C locale the agent runs it in (`escape` quoting: `\\`,
/// C escapes and three-digit octal bytes), as the bytes the file system holds.
pub fn tar_unquote(name: &str) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStringExt;
    let b = name.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let (byte, step) = match b.get(i + 1..i + 4) {
            _ if b[i] != b'\\' || i + 1 == b.len() => (b[i], 1),
            Some(&[x, y, z])
                if (b'0'..=b'3').contains(&x)
                    && [y, z].iter().all(|d| (b'0'..=b'7').contains(d)) =>
            {
                ((x - b'0') << 6 | (y - b'0') << 3 | (z - b'0'), 4)
            }
            _ => {
                let escaped = match b[i + 1] {
                    b'n' => b'\n',
                    b't' => b'\t',
                    b'r' => b'\r',
                    b'f' => 0x0c,
                    b'v' => 0x0b,
                    b'a' => 0x07,
                    b'b' => 0x08,
                    other => other,
                };
                (escaped, 2)
            }
        };
        out.push(byte);
        i += step;
    }
    std::ffi::OsString::from_vec(out)
}

/// Whether `rel` below `home` is closed to its own owner: a folder on the way without the owner's
/// search bit, or the entry itself without the owner's read bit. Only metadata is read, and a
/// symlink on the way ends the walk.
fn owner_cannot_read(home: &Path, rel: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let mut at = home.to_path_buf();
    let rel = tar_unquote(rel);
    let mut parts = Path::new(&rel)
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(name) => Some(name),
            _ => None,
        })
        .peekable();
    while let Some(name) = parts.next() {
        at.push(name);
        let Ok(meta) = at.symlink_metadata() else {
            return false;
        };
        let mode = meta.permissions().mode();
        if parts.peek().is_none() {
            return !meta.file_type().is_symlink() && mode & 0o400 == 0;
        }
        if !meta.is_dir() {
            return false;
        }
        if mode & 0o100 == 0 {
            return true;
        }
    }
    false
}

/// GNU tar `--compare` lines that mean the restored home is not the archived one (the owner
/// follows the new account).
pub fn tar_compare_problems(stdout: &str) -> Vec<String> {
    const MARKS: &[&str] = &[
        ": Contents differ",
        ": Size differs",
        ": File type differs",
        ": Symlink differs",
        ": Not linked to",
        ": Warning: Cannot stat",
        "Cannot stat: No such file",
    ];
    stdout
        .lines()
        .map(str::trim)
        .filter(|l| MARKS.iter().any(|m| l.contains(m)))
        .take(20)
        .map(str::to_owned)
        .collect()
}

async fn run(executor: &LinuxHostExecutor, argv: Vec<String>, user: Option<&str>) -> Result<()> {
    executor
        .run_action(&HostAction::Exec {
            argv,
            run_as_user: user.map(str::to_owned),
        })
        .await
        .map(|_| ())
}

fn owned(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

struct RestoreRequest {
    sha256: String,
    databases: Vec<(String, String)>,
    certificates: Vec<(usize, String)>,
    cleanup: cleanup::Selection,
    inbox: Option<inbox::Inbox>,
    site_lines: BTreeMap<String, String>,
    site_php: Vec<(String, String, String)>,
    /// The item of the account's trash that the last run filled. It takes what this one sets aside.
    trash_id: Option<String>,
    /// The folder for the source's own trash, the same at every sync.
    source_trash: String,
}

/// The files tar has written so far, by the names it prints as it starts each one.
#[derive(Default)]
struct Written {
    files: u64,
    /// The bytes of the files before the one at `path`, which may still grow.
    before: u64,
    path: PathBuf,
}

impl Written {
    fn next(&mut self, path: PathBuf) {
        self.before = self.bytes();
        self.files += 1;
        self.path = path;
    }

    fn bytes(&self) -> u64 {
        // The account can put a link in place of a folder on the way.
        let size = safe_path::entry(&self.path, false)
            .ok()
            .and_then(|(_folder, file)| crate::job_progress::file_size(&file));
        self.before + size.unwrap_or_default()
    }
}

fn verify_restore_account(account_id: &str, other_id: Option<&str>) -> Result<()> {
    if account_id.is_empty() || other_id != Some(account_id) {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the destination account no longer matches the imported account",
        ));
    }
    Ok(())
}

fn parse_restore(body: &Value, account_id: &str) -> Result<RestoreRequest> {
    verify_restore_account(account_id, body["accountId"].as_str())?;
    let obj = body
        .as_object()
        .ok_or_else(|| invalid("a JSON object is required"))?;
    if obj.keys().any(|k| {
        ![
            "accountId",
            "username",
            "sha256",
            "databases",
            "certificates",
            "cleanup",
            "delta",
            "mainInbox",
            "siteLines",
            "cleanupTrashId",
        ]
        .contains(&k.as_str())
    }) {
        return Err(invalid("unsupported restore fields"));
    }
    let sha256 = obj
        .get("sha256")
        .and_then(Value::as_str)
        .filter(|s| {
            s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
        .ok_or_else(|| invalid("invalid archive digest"))?
        .to_owned();
    let list = |key: &str| match obj.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(a)) if a.len() <= 1000 => Ok(a.clone()),
        Some(_) => Err(invalid(format!("{key} must be a bounded list"))),
    };
    let mut databases = Vec::new();
    for item in list("databases")? {
        let source = item["sourceName"]
            .as_str()
            .filter(|s| formats::is_db_name(s));
        // Whose a target is comes from the saved state: a dump loads only into a database of
        // this account (`load_into_database`).
        let target = item["target"]
            .as_str()
            .and_then(|t| xpanel_os::db::assert_database_name(t).ok());
        match (source, target) {
            (Some(s), Some(t)) => databases.push((s.to_owned(), t)),
            _ => return Err(invalid("invalid database mapping")),
        }
    }
    let mut certificates = Vec::new();
    for item in list("certificates")? {
        let index = item["index"].as_u64().filter(|i| *i < 1000);
        let domain = item["domain"].as_str().filter(|d| is_domain(d));
        match (index, domain) {
            (Some(i), Some(d)) => certificates.push((i as usize, d.to_owned())),
            _ => return Err(invalid("invalid certificate mapping")),
        }
    }
    let delta = match body.get("delta") {
        None => false,
        Some(Value::Bool(v)) => *v,
        _ => return Err(invalid("invalid cleanup selection")),
    };
    let trash_id = match obj.get("cleanupTrashId") {
        None => None,
        Some(id) => Some(
            id.as_str()
                .filter(|id| is_id(id))
                .ok_or_else(|| invalid("invalid trash item"))?
                .to_owned(),
        ),
    };
    Ok(RestoreRequest {
        inbox: None,
        site_php: Vec::new(),
        trash_id,
        source_trash: String::new(),
        cleanup: cleanup::Selection::parse(&list("cleanup")?, delta)?,
        site_lines: host_lines::parse(&list("siteLines")?)?,
        sha256,
        databases,
        certificates,
    })
}

/// Only errors before extraction can certify that no account data was restored.
/// A missing marker (including a lost response) never authorizes a blind retry.
fn before_restore(mut error: xpanel_core::XpanelError) -> xpanel_core::XpanelError {
    error
        .detail
        .insert("restoreStarted".to_owned(), json!(false));
    error
}

/// The steps of a restore job (`restore.cpanel-import`), in the order [`restore`] enters them.
pub const RESTORE_STEPS: &[&str] = &[
    "check-archive",
    "unpack",
    "files",
    "verify",
    "databases",
    "certificates",
    "dkim",
    "mail",
    "finishing",
];

/// A restore request checked before its job starts, with the archive it reads.
pub struct PreparedRestore {
    req: RestoreRequest,
    path: PathBuf,
    archive: std::fs::File,
}

fn files_helper_missing() -> xpanel_core::XpanelError {
    crate::error::host_gated("the confined account file helper is not installed on this server")
}

/// Refuses at once what a restore cannot do: a request that does not match the account, a main
/// inbox that is not the account's, a cleanup without the file helper, an archive that is gone.
/// Every refusal here certifies that nothing was restored.
pub(crate) async fn prepare_restore(
    executor: &LinuxHostExecutor,
    store: &crate::state_store::FileDesiredStateStore,
    id: &str,
    account: &AccountRecord,
    body: &Value,
    has_files: bool,
) -> Result<PreparedRestore> {
    let mut req = parse_restore(body, &account.account.id).map_err(before_restore)?;
    req.inbox = inbox::Inbox::resolve(store, executor, account, body)
        .await
        .map_err(before_restore)?;
    let sites: Vec<_> = store
        .list_domains(Some(&account.account.id))
        .map_err(before_restore)?
        .iter()
        .map(crate::compiler::to_os_domain)
        .collect();
    req.site_php = php_directives::of_single_sites(&sites);
    for (folder, ..) in &mut req.site_php {
        *folder = formats::home_rel(folder, &account.account.home).ok_or_else(|| {
            before_restore(invalid(
                "a document root of the account is outside its home",
            ))
        })?;
    }
    if !req.cleanup.empty() && !has_files {
        return Err(before_restore(files_helper_missing()));
    }
    let home = Path::new(&account.account.home);
    req.trash_id = req.trash_id.filter(|id| cleanup::in_trash(home, id));
    req.source_trash = format!(".source-trash-{id}");
    let (path, archive) = open_archive(store.root_dir(), id).map_err(before_restore)?;
    Ok(PreparedRestore { req, path, archive })
}

/// Restores the reviewed archive into the account: the home as the account user, each dump by a
/// MariaDB user confined to its database, and the chosen certificates through the SSL store.
/// Runs as a job, which it tells each step of [`RESTORE_STEPS`].
pub(crate) async fn restore(
    executor: &LinuxHostExecutor,
    id: &str,
    account: &AccountRecord,
    databases: &[DatabaseRecord],
    prepared: PreparedRestore,
    store: &crate::state_store::FileDesiredStateStore,
    files: Option<&crate::staging::ConfinedStagingFiles<'_>>,
) -> Result<Value> {
    use crate::staging::StagingFiles;
    let PreparedRestore {
        req,
        path,
        archive: mut f,
    } = prepared;
    crate::job_progress::phase("check-archive");
    if sha256_of(&mut f).map_err(before_restore)?.1 != req.sha256 {
        return Err(before_restore(xpanel_err(
            ErrorCode::Conflict,
            "the cPanel archive changed since it was reviewed",
        )));
    }
    executor
        .run_action(&HostAction::EnsureDir {
            path: IMPORT_STAGING_DIR.to_owned(),
            mode: 0o711,
            owner: "root".to_owned(),
            group: "root".to_owned(),
        })
        .await
        .map_err(before_restore)?;
    let stage =
        PathBuf::from(IMPORT_STAGING_DIR).join(format!("{id}-{}", uuid::Uuid::new_v4().simple()));
    let result = restore_in(executor, store, &path, &stage, account, databases, &req).await;
    let _ = executor
        .run_action(&HostAction::RemovePath {
            path: stage.to_string_lossy().into_owned(),
        })
        .await;
    let (mut value, trash) = result?;
    let trash_id = match (req.trash_id, trash) {
        (Some(id), _) => Some(id),
        (None, Some(folder)) => {
            crate::job_progress::phase("cleanup");
            let files = files.ok_or_else(files_helper_missing)?;
            Some(files.trash(&folder).await?)
        }
        (None, None) => None,
    };
    if let Some(id) = trash_id {
        value["cleanupTrashId"] = json!(id);
    }
    Ok(value)
}

/// Keeps what a restore or a sync of import `id` did for [`done`] and answers what its job says of
/// it: how much was restored. The rows stand for the proof that all of it arrived.
pub fn finished(state_root: &Path, id: &str, done: &Value) -> Result<Value> {
    beside::keep(state_root, id, beside::DONE, done)?;
    let count = |list: &str| done[list].as_array().map_or(0, Vec::len);
    Ok(
        json!({ "archive": id, "home": done["home"], "databases": count("databases"), "checks": count("checks") }),
    )
}

/// What the last restore or sync of import `id` that ended well did, whole.
pub fn done(state_root: &Path, id: &str) -> Result<Value> {
    let unread = "what was restored could not be read";
    beside::kept(state_root, id, beside::DONE, unread)?
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, unread))
}

/// The steps of a sync job (`restore.cpanel-import.sync`): the fetch, then the restore without
/// the certificates, which the import placed.
pub const SYNC_STEPS: &[&str] = &[
    "exporting",
    "copying",
    "home",
    "check-archive",
    "unpack",
    "files",
    "verify",
    "databases",
    "dkim",
    "mail",
    "finishing",
];

/// Whether the source's clock, read as its export began, is no earlier than the last copy.
fn clock_went_on(previous: &Value, next: &Value) -> bool {
    matches!((previous.as_u64(), next.as_u64()), (Some(start), Some(end))
        if start > 0 && start <= end && end <= 4_102_444_800)
}

/// Brings an imported account up to its source before the cut-over: fetches what changed there
/// (`source`), then restores it over the account as `request` asks; its digest is the fetched
/// archive's. Runs as a job, which it tells each step of [`SYNC_STEPS`]. The result is the
/// restore's with the fetched `archive`, which an error after the fetch names too; an error before
/// anything was restored says so.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn sync(
    executor: &LinuxHostExecutor,
    id: &str,
    account: &AccountRecord,
    databases: &[DatabaseRecord],
    source: &Value,
    mut request: Value,
    store: &crate::state_store::FileDesiredStateStore,
    files: Option<&crate::staging::ConfinedStagingFiles<'_>>,
) -> Result<Value> {
    let mut take = |name: &str| request.as_object_mut().and_then(|r| r.remove(name));
    let copied = take("copiedAt").and_then(|at| at.as_u64());
    let replace = take("replaceChanges") == Some(Value::Bool(true));
    let kept_from = match copied {
        Some(copied) if !replace => Some(copied),
        None if !replace => return Err(before_restore(unknown_copy())),
        _ => None,
    };
    let home = home_list::Home::read(executor, store, account, source, &request)
        .await
        .map_err(before_restore)?;
    let (fetched, mut home) =
        crate::cpanel_fetch::fetch_for(store.root_dir(), id, source, Some(home))
            .await
            .map_err(before_restore)?;
    let restored = async {
        if !clock_went_on(&source["changedSince"], &fetched["sourceStartedAt"]) {
            return Err(before_restore(xpanel_err(
                ErrorCode::PreconditionFailed,
                "the source clock is invalid or earlier than the last successful copy",
            )));
        }
        let written_files = match (&mut home, copied) {
            (Some(home), Some(copied)) => home.written_here(copied),
            _ => (0, &[][..]),
        };
        if let Some(copied) = kept_from {
            let databases: Vec<String> = request["databases"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|db| db["target"].as_str().map(str::to_owned))
                .collect();
            let tables = crate::table_files::written_since(executor, &databases, copied)
                .await
                .map_err(before_restore)?;
            refuse_to_replace(written_files, &tables).map_err(before_restore)?;
        }
        request["sha256"] = fetched["sha256"].clone();
        let has_files = files.is_some();
        let prepared = prepare_restore(executor, store, id, account, &request, has_files).await?;
        if let Some(home) = &mut home {
            home.rename_messages(executor)
                .await
                .map_err(before_restore)?;
        }
        let mut done = restore(executor, id, account, databases, prepared, store, files).await?;
        // What was sent has arrived: this asks whether it was all the source has.
        if let (Some(home), Some(checks)) = (home, done["checks"].as_array_mut()) {
            checks.splice(..1, home.check(executor).await);
        }
        Ok(done)
    }
    .await;
    match restored {
        Ok(mut done) => {
            done["archive"] = fetched;
            Ok(done)
        }
        Err(mut e) => {
            e.detail.insert("archive".to_owned(), fetched);
            Err(e)
        }
    }
}

/// Without the end of the last copy nothing tells what was written here since.
fn unknown_copy() -> xpanel_core::XpanelError {
    let mut e = xpanel_err(
        ErrorCode::PreconditionFailed,
        "nothing was synced: it is not known when the last copy ended, so what was written here since cannot be told from it; sync with replaceChanges to take the source's",
    );
    e.detail.insert(
        "replaces".to_owned(),
        json!({ "files": null, "tables": null }),
    );
    e
}

/// Stops a sync that would put the source's content in place of what was written here since the
/// last copy: `files` are how many and the first names. New mail and new files are no part of it,
/// as a sync keeps them.
fn refuse_to_replace(files: (u64, &[String]), tables: &[String]) -> Result<()> {
    let (count, names) = files;
    if count == 0 && tables.is_empty() {
        return Ok(());
    }
    let first = |all: &[String]| all[..all.len().min(5)].to_vec();
    let named = [first(names), first(tables)].concat().join(", ");
    let mut e = xpanel_err(
        ErrorCode::PreconditionFailed,
        format!(
            "nothing was synced: the source's copy would take the place of what was written here since the last one, files {count}, database tables {}, such as {named}; sync with replaceChanges to take the source's",
            tables.len()
        ),
    );
    e.detail.insert(
        "replaces".to_owned(),
        json!({ "files": count, "tables": tables.len() }),
    );
    Err(e)
}

async fn stage_restore(
    executor: &LinuxHostExecutor,
    archive: &Path,
    stage: &Path,
    account: &AccountRecord,
    req: &RestoreRequest,
) -> Result<(ReadResult, Option<String>)> {
    let acc = &account.account;
    let user = acc.username.as_str();
    let home_here = (PathBuf::from(&acc.home), acc.uid);
    let stage_s = stage.to_string_lossy().into_owned();
    executor
        .run_action(&HostAction::EnsureDir {
            path: stage_s.clone(),
            mode: 0o710,
            owner: "root".to_owned(),
            group: user.to_owned(),
        })
        .await?;
    let sql_dir = stage.join("sql");
    executor
        .run_action(&HostAction::EnsureDir {
            path: sql_dir.to_string_lossy().into_owned(),
            mode: 0o700,
            owner: "root".to_owned(),
            group: "root".to_owned(),
        })
        .await?;
    let home_tar = stage.join("home.tar.gz");
    let home_s = home_tar.to_string_lossy().into_owned();
    let (archive_path, target, home_path) =
        (archive.to_path_buf(), user.to_owned(), home_tar.clone());
    let selection = req.cleanup.clone();
    let inbox = req.inbox.clone();
    let site_lines = req.site_lines.clone();
    let site_php = req.site_php.clone();
    let trash = req.trash_id.as_deref().map(cleanup::trash_item);
    let source_trash = req.source_trash.clone();
    let (read, trash) = crate::job_progress::blocking(move || {
        let out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o640)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&home_path)
            .map_err(io_err)?;
        let mut sink = Sink::new(out, sql_dir);
        sink.cleanup = selection;
        sink.inbox = inbox;
        sink.site_lines = site_lines;
        sink.site_php = site_php;
        sink.home_here = Some(home_here);
        sink.trash = trash;
        sink.old_trash = source_trash;
        let read = formats::read_path(
            &archive_path,
            Some(&target),
            Limits::default(),
            Some(&mut sink),
            &now_iso(),
        )?;
        sink.verify_inbox(&read.plan)?;
        sink.finish_cleanup(&read.plan)?;
        let trash = sink.trash.take();
        sink.finish()?;
        Ok::<_, xpanel_core::XpanelError>((read, trash))
    })
    .await
    .map_err(|_| xpanel_err(ErrorCode::ServiceUnavailable, "the archive reader stopped"))??;
    run(
        executor,
        vec![
            "/bin/chown".into(),
            format!("root:{user}"),
            "--".into(),
            home_s,
        ],
        None,
    )
    .await?;
    Ok((read, trash))
}

/// How many bytes a copy of an account may still take on the disk of `path`.
pub(crate) fn room(path: &Path) -> u64 {
    crate::website_backups::free_bytes(path)
        .map_or(MAX_TOTAL_BYTES, |free| free.saturating_sub(DISK_RESERVE))
        .min(MAX_TOTAL_BYTES)
}

fn needs_room(path: &Path, bytes: u64) -> Result<()> {
    let room = room(path);
    if bytes > room {
        return Err(xpanel_err(
            ErrorCode::LimitExceeded,
            format!(
                "the account needs {} MB on the disk of {} and {} MB can be used there",
                bytes.div_ceil(1 << 20),
                path.display(),
                room >> 20
            ),
        ));
    }
    Ok(())
}

/// tar unpacking the staged home. A folder gets its mode at the end: one its owner may not write in
/// may have more to come after a file that lies elsewhere here, such as a leftover of the old panel.
/// A sync finds such folders in the home already.
fn restore_argv(staged: &str, home: &str) -> Vec<String> {
    let argv = owned(&[
        "/usr/bin/tar",
        "--extract",
        "--gzip",
        "--verbose",
        &format!("--file={staged}"),
        &format!("--directory={home}"),
        "--no-same-owner",
        "--no-overwrite-dir",
        "--preserve-permissions",
        "--delay-directory-restore",
    ]);
    crate::transfer_tasks::with_open_folders(home, argv)
}

async fn restore_in(
    executor: &LinuxHostExecutor,
    store: &crate::state_store::FileDesiredStateStore,
    archive: &Path,
    stage: &Path,
    account: &AccountRecord,
    databases: &[DatabaseRecord],
    req: &RestoreRequest,
) -> Result<(Value, Option<String>)> {
    let acc = &account.account;
    let user = acc.username.clone();
    crate::job_progress::phase("unpack");
    crate::job_progress::item(Some(&user));
    let packed = std::fs::metadata(archive)
        .map_err(|e| before_restore(io_err(e)))?
        .len();
    needs_room(Path::new(IMPORT_STAGING_DIR), packed).map_err(before_restore)?;
    // The bytes are those of the archive, as its reader takes them.
    let (read, trash) = stage_restore(executor, archive, stage, account, req)
        .await
        .map_err(before_restore)?;
    // Staging can take time. Recheck the username immediately before extraction
    // so a replacement account cannot inherit the original account's archive.
    let current = store
        .get_account_by_username(&user)
        .map_err(before_restore)?;
    verify_restore_account(&acc.id, current.as_ref().map(|a| a.account.id.as_str()))
        .map_err(before_restore)?;
    let unpacked = read.plan["home"]["bytes"].as_u64().unwrap_or_default();
    needs_room(Path::new(&acc.home), unpacked).map_err(before_restore)?;
    let home_s = stage.join("home.tar.gz").to_string_lossy().into_owned();
    crate::job_progress::phase("files");
    crate::job_progress::item(Some(&user));
    // A file of the home as tar names it, where it lies on this server.
    let placed = |name: &str| {
        let name = name.strip_prefix("./").unwrap_or(name);
        Path::new(&acc.home).join(tar_unquote(name))
    };
    let written = Mutex::new(Written::default());
    let argv = restore_argv(&home_s, &acc.home);
    let mut named = |name: &str| {
        if !name.ends_with('/') {
            let mut written = written.lock().expect("restored files");
            written.next(placed(name));
            let path = written.path.to_string_lossy();
            crate::job_progress::file(written.files, None, &path);
        }
    };
    let extracted = crate::job_progress::watch_bytes(
        || {
            Some(
                written
                    .lock()
                    .expect("restored files")
                    .bytes()
                    .min(unpacked),
            )
        },
        Some(unpacked),
        executor.run_command_lines_as(&argv, Some(&user), &mut named),
    )
    .await?;
    if !extracted.ok {
        return Err(command_failed(&extracted));
    }
    // tar names every file whose owner is not the archive's, which is every file here.
    crate::job_progress::phase("verify");
    crate::job_progress::item(Some(&user));
    let (mut problems, mut modes) = (Vec::new(), Vec::new());
    let compared = executor
        .run_command_lines_as(
            &owned(&[
                "/usr/bin/tar",
                "--compare",
                "--gzip",
                "--verbose",
                &format!("--file={home_s}"),
                &format!("--directory={}", acc.home),
            ]),
            Some(&user),
            &mut |line| {
                // tar names each file before it reads it, then what differs of it.
                if !line.ends_with('/') && !line.ends_with(" differs") {
                    crate::job_progress::item(Some(&placed(line).to_string_lossy()));
                }
                if problems.len() < 20 {
                    problems.extend(tar_compare_problems(line));
                }
                if let Some(member) =
                    crate::transfer_tasks::mode_differs(line).filter(|_| modes.len() < 10_000)
                {
                    modes.push(member.to_owned());
                }
            },
        )
        .await?;
    crate::job_progress::item(Some(&user));
    if let Some(reason) = tar_compare_refusal(&compared, Path::new(&acc.home)) {
        return Err(xpanel_err(
            ErrorCode::ConfigTestFailed,
            format!("the restored home could not be compared with the archive: {reason}"),
        ));
    }
    if !problems.is_empty() {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!(
                "the restored home differs from the archive: {}",
                clip(&problems.join("; "), 300)
            ),
        ));
    }
    let settle = crate::transfer_tasks::folders_to_settle(Path::new(&acc.home), &modes);
    crate::transfer_tasks::settle_folders(executor, &home_s, &acc.home, &user, &settle).await?;
    crate::selinux::relabel_home(executor, &user, &acc.home).await;
    let mut checks = vec![json!({
        "kind": "files",
        "state": "passed",
        "source": read.plan["home"]["files"],
        "here": read.plan["home"]["files"],
    })];
    let mut loaded = Vec::new();
    crate::job_progress::phase("databases");
    let count = req.databases.len() as u64;
    let dump_of = |source: &str| stage.join("sql").join(format!("{source}.sql"));
    let size_of = |dump: &Path| crate::job_progress::file_size(dump).unwrap_or_default();
    let dumps = req.databases.iter().map(|(source, _)| dump_of(source));
    let all = Some(dumps.map(|dump| size_of(&dump)).sum());
    let mut before = 0;
    for (done, (source, target)) in req.databases.iter().enumerate() {
        crate::job_progress::units(done as u64, Some(count), "databases");
        crate::job_progress::item(Some(target));
        let dump = dump_of(source);
        if !dump.is_file() {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("the archive has no dump for {source}"),
            ));
        }
        let reader = vec![
            "/usr/bin/cat".to_owned(),
            "--".to_owned(),
            dump.to_string_lossy().into_owned(),
        ];
        let load = crate::mariadb_ops::load_into_database(
            executor, account, databases, source, target, &reader, None,
        );
        let read = || crate::job_progress::read_by_cat(&dump).map(|read| before + read);
        crate::job_progress::watch_bytes(read, all, load).await?;
        before += size_of(&dump);
        crate::job_progress::bytes(before, all);
        let dump = proof::read_dump_file(&dump).await?;
        checks.push(proof::database(executor, account, "mariadb", &dump, target).await);
        loaded.push(json!({ "name": target }));
    }
    crate::job_progress::units(count, Some(count), "databases");
    crate::job_progress::phase("certificates");
    crate::job_progress::item(None);
    let mut certificates = Vec::new();
    for (index, domain) in &req.certificates {
        crate::job_progress::item(Some(domain));
        let chosen = read.certificates.get(*index);
        let (Some(c), Some(key)) = (chosen, chosen.and_then(|c| c.key_pem.clone())) else {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "the archive certificate or its key is missing",
            ));
        };
        let store = xpanel_state::StateStore::new(xpanel_state::StateStoreConfig {
            root: store.root_dir().to_path_buf(),
            state_gid: None,
        });
        let body = json!({ "domain": domain, "fullchainPem": c.cert_pem, "privateKeyPem": key });
        let account_id = acc.id.clone();
        let ack = tokio::task::spawn_blocking(move || {
            crate::ssl_store::prepare_domain_certificate(
                &store,
                Path::new(xpanel_os::web::XP_SSL_DIR),
                &account_id,
                &body,
                true,
            )
        })
        .await
        .map_err(|_| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                "the certificate check stopped",
            )
        })??;
        certificates.push(json!({ "domain": domain, "certificate": ack["certificate"] }));
    }
    crate::job_progress::phase("dkim");
    let mut dkim = Vec::new();
    for (domain, (selector, pem)) in &read.dkim {
        crate::job_progress::item(Some(domain));
        if crate::opendkim::offer_moved_key(executor, domain, selector, pem).await? {
            dkim.push(domain.clone());
        }
    }
    crate::job_progress::phase("mail");
    let mailboxes: Vec<String> = store
        .list_service_users(&acc.id)?
        .into_iter()
        .filter(|user| user.services.email)
        .map(|user| user.login)
        .collect();
    checks.extend(proof::mailboxes(executor, account, &mailboxes).await?);
    Ok((
        json!({
            "checks": checks,
            "home": { "files": read.plan["home"]["files"], "directories": read.plan["home"]["directories"], "bytes": read.plan["home"]["bytes"], "compared": true },
            "databases": loaded,
            "certificates": certificates,
            "dkimKept": dkim,
        }),
        trash,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;

    #[tokio::test]
    async fn the_archive_check_of_a_restore_job_reports_the_bytes_it_has_read() {
        use crate::job_progress::{JobSpec, TrackedJobs, phase};
        let dir = crate::test_dir::TestDir::new("xpanel-restore");
        let db: std::sync::Arc<dyn crate::ports::AgentDbPort> = std::sync::Arc::new(
            crate::state_store::LocalAgentDb::new(Path::new(":memory:"), &dir),
        );
        let archive = dir.join("cpmove-bob.tar.gz");
        std::fs::write(&archive, vec![7u8; 600 * 1024]).unwrap();
        let spec = JobSpec {
            kind: "restore.cpanel-import",
            account_id: None,
            actor: "root".to_owned(),
            summary: "Restore the imported archive into bob".to_owned(),
            steps: RESTORE_STEPS,
            cancellable: false,
        };
        let path = archive.clone();
        let out = TrackedJobs::new(db.clone())
            .run(spec, async move {
                phase("check-archive");
                let (size, digest) = sha256_of(&mut std::fs::File::open(&path).unwrap())?;
                Ok(json!({ "size": size, "sha256": digest }))
            })
            .await
            .unwrap();
        assert_eq!(out["size"], 600 * 1024);
        let row = db
            .list_durable_jobs(Some("restore.cpanel-import"), None, 1)
            .await
            .unwrap()
            .remove(0);
        assert_eq!(row.detail["ended"], "succeeded");
        let meter = &row.detail["meter"];
        assert_eq!(meter["phase"], "finishing");
        assert_eq!(meter["steps"][0]["state"], "done");
    }

    #[test]
    fn a_mailbox_that_came_without_its_mail_is_named() {
        let mut read = ReadResult {
            plan: json!({ "warnings": [], "mailboxes": [
                { "address": "a@bob.example", "hasMaildir": true },
                { "address": "b@bob.example", "hasMaildir": false },
            ] }),
            unmapped: Vec::new(),
            certificates: Vec::new(),
            dkim: BTreeMap::new(),
            user_ini: Vec::new(),
        };
        super::note_empty_mailboxes(&mut read);
        assert_eq!(read.unmapped.len(), 1);
        let said = read.unmapped[0]["message"].as_str().unwrap();
        assert!(said.ends_with(": b@bob.example"), "{said}");
    }

    #[test]
    fn a_domain_signed_at_its_registrar_is_named_in_the_review() {
        let mut read = json!({ "plan": { "warnings": [] }, "unmapped": [] });
        super::name_signed(&mut read, &[]);
        assert_eq!(read["unmapped"], json!([]));
        super::name_signed(&mut read, &["bob.example".to_owned()]);
        assert_eq!(read["unmapped"][0]["code"], "dnssec-keys-not-imported");
        assert!(
            read["plan"]["warnings"][0]["message"]
                .as_str()
                .unwrap()
                .ends_with(": bob.example")
        );
    }

    #[test]
    fn the_accounts_own_spam_rules_are_read_and_the_rest_is_kept_by_name() {
        let mut spam = super::SpamPrefs::default();
        assert_eq!(spam.plan(), Value::Null);
        spam.read(
            "# a note\nrequired_score 4.5\nwhitelist_from Friend@Elsewhere.test *@partner.test\nblacklist_from *bad*\nblacklist_from ads@spam.test\n",
        );
        spam.on = true;
        assert_eq!(
            spam.plan(),
            json!({
                "enabled": true, "spamBoxEnabled": false,
                "allowlist": ["friend@elsewhere.test", "partner.test"], "blocklist": ["ads@spam.test"],
            })
        );
        assert_eq!(spam.left, ["required_score 4.5", "blacklist_from *bad*"]);
    }

    #[test]
    fn a_repository_of_the_account_is_found_and_one_of_a_package_is_not() {
        let of = super::repository_of;
        assert_eq!(of("sites/shop/.git/HEAD"), Some("sites/shop"));
        assert_eq!(of("public_html/.git/HEAD"), Some("public_html"));
        for other in [
            "public_html/vendor/a/b/.git/HEAD",
            "app/node_modules/x/.git/HEAD",
            "app/.git/modules/x/HEAD",
            ".git/HEAD",
            "app/.git/config",
        ] {
            assert_eq!(of(other), None, "{other}");
        }
    }

    #[test]
    fn a_task_names_this_servers_program_of_the_same_php_version() {
        use xpanel_os::profiles::profile_for_raw;
        const DEBIAN: &str = "ID=debian\nVERSION_ID=\"13\"\n";
        const ROCKY: &str = "ID=rocky\nID_LIKE=\"rhel\"\nVERSION_ID=\"9.6\"\n";
        let on = |release: &str, command: &str| {
            super::php_programs(command, &profile_for_raw(release).unwrap())
        };
        for (theirs, version) in [
            ("/opt/cpanel/ea-php82/root/usr/bin/php", "8.2"),
            ("/usr/local/bin/ea-php74", "7.4"),
            ("/opt/plesk/php/8.1/bin/php", "8.1"),
            ("/usr/local/php83/bin/php", "8.3"),
            ("/www/server/php/82/bin/php", "8.2"),
            ("/usr/local/lsws/lsphp81/bin/php", "8.1"),
            ("/usr/bin/php8.3", "8.3"),
        ] {
            let command = format!("cd /home/bob && {theirs} -q cron.php >/dev/null");
            let short = version.replace('.', "");
            assert_eq!(
                on(DEBIAN, &command),
                format!("cd /home/bob && /usr/bin/php{version} -q cron.php >/dev/null")
            );
            assert_eq!(
                on(ROCKY, &command),
                format!(
                    "cd /home/bob && /opt/remi/php{short}/root/usr/bin/php -q cron.php >/dev/null"
                )
            );
        }
        // Neither system can have 5.4, and Rocky 9 begins at 7.4.
        let old = "/www/server/php/54/bin/php cron.php";
        assert_eq!(on(DEBIAN, old), "/usr/bin/php5.6 cron.php");
        assert_eq!(on(ROCKY, old), "/opt/remi/php74/root/usr/bin/php cron.php");
        let same = "/home/bob/bin/php82 x; /usr/local/bin/php y; echo /usr/bin/php8.2-tool";
        assert_eq!(on(DEBIAN, same), same);
    }

    #[test]
    fn written_bytes_hold_the_files_before_and_the_one_that_still_grows() {
        let dir = std::env::temp_dir().join(format!("xpanel-written-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut written = Written::default();
        assert_eq!(written.bytes(), 0);
        std::fs::write(dir.join("a"), [0; 10]).unwrap();
        written.next(dir.join("a"));
        std::os::unix::fs::symlink("a", dir.join("link")).unwrap();
        written.next(dir.join("link"));
        assert_eq!(written.bytes(), 10);
        written.next(dir.join("b"));
        for size in [3, 7] {
            std::fs::write(dir.join("b"), vec![0; size]).unwrap();
            assert_eq!(written.bytes(), 10 + size as u64);
        }
        assert_eq!(written.files, 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sync_accepts_the_same_source_second_but_never_a_regression_or_unknown_clock() {
        let start = json!(100);
        for at in [
            json!(99),
            json!(0),
            json!(null),
            json!("101"),
            json!(-1),
            json!(4_102_444_801_u64),
        ] {
            assert!(!clock_went_on(&start, &at));
        }
        assert!(clock_went_on(&start, &start));
        assert!(clock_went_on(&start, &json!(101)));
    }

    #[tokio::test]
    async fn fetch_and_read_jobs_report_the_archive_and_never_the_plan() {
        use crate::job_progress::{JobSpec, TrackedJobs, blocking};
        let dir = crate::test_dir::TestDir::new("xpanel-archive-jobs");
        let db: std::sync::Arc<dyn crate::ports::AgentDbPort> = std::sync::Arc::new(
            crate::state_store::LocalAgentDb::new(Path::new(":memory:"), &dir),
        );
        let jobs = TrackedJobs::new(db.clone());
        let spec = |kind, steps| JobSpec {
            kind,
            account_id: None,
            actor: "root".to_owned(),
            summary: "Archive".to_owned(),
            steps,
            cancellable: false,
        };
        let bytes = archive(&[Item::File(
            "cpmove-bob/cp/bob",
            b"USER=bob\nDNS=bobshop.example\n",
        )]);
        crate::cpanel_fetch::inbox::list(&dir).unwrap();
        let inbox = dir.join(crate::cpanel_fetch::inbox::INBOX_REL);
        std::fs::write(inbox.join("cpmove-bob.tar.gz"), &bytes).unwrap();
        let id = uuid::Uuid::new_v4().to_string();

        let kind = "restore.cpanel-import.fetch";
        let (root, import) = (dir.to_path_buf(), id.clone());
        jobs.run(spec(kind, crate::cpanel_fetch::FETCH_STEPS), async move {
            let body = json!({ "method": "inbox", "filename": "cpmove-bob.tar.gz" });
            crate::cpanel_fetch::fetch(&root, &import, &body).await
        })
        .await
        .unwrap();
        let row = db
            .list_durable_jobs(Some(kind), None, 1)
            .await
            .unwrap()
            .remove(0);
        // The panel has the archive read next: the row stays open for it, in its last step.
        assert_eq!(row.status, "running");
        assert_eq!(row.detail["ended"], "succeeded");
        assert_eq!(row.detail["meter"]["phase"], "read-archive");
        assert_eq!(row.detail["result"]["bytes"], bytes.len());

        let kind = "restore.cpanel-import.inspect";
        let (root, import) = (dir.to_path_buf(), id.clone());
        jobs.run(spec(kind, INSPECT_STEPS), async move {
            blocking(move || {
                inspect_job(&root, &import, &json!({}), &ServerNames::default(), &|_| {
                    Vec::new()
                })
            })
            .await
            .unwrap()
        })
        .await
        .unwrap();
        let row = db
            .list_durable_jobs(Some(kind), None, 1)
            .await
            .unwrap()
            .remove(0);
        assert_eq!(row.detail["ended"], "succeeded");
        assert_eq!(row.detail["meter"]["phase"], "read-archive");
        assert_eq!(row.detail["meter"]["bytesTotal"], bytes.len());
        // A plan holds password hashes: the job names the archive, the API takes the plan once.
        let result = row.detail["result"].as_object().unwrap();
        assert_eq!(
            result.keys().collect::<Vec<_>>(),
            ["archive", "bytes", "sha256"]
        );
        assert_eq!(take_read(&id).unwrap()["plan"]["sourceUsername"], "bob");
        assert!(take_read(&id).is_err());
    }

    #[test]
    fn a_text_record_that_does_not_come_is_named_without_its_text() {
        let long = "secret".repeat(12_000);
        let zone = format!(
            "$TTL 600\n@ IN SOA ns1.bob.example. admin.bob.example. ( 1 3600 600 86400 600 )\n\
             proof 600 IN TXT \"secret\" \"secret\n\tIN TXT \"secret\nlong IN TXT {long}\n\
             old IN SPF secret\nmail IN MX ten mail.bob.example.\n"
        );
        let mut s = ReadState::default();
        s.zones.insert("bob.example".to_owned(), zone);
        build_zones(&mut s, &BTreeSet::from(["bob.example".to_owned()]));
        let said: Vec<&str> = s
            .warnings
            .iter()
            .filter_map(|w| w["message"].as_str())
            .collect();
        assert_eq!(said.len(), 5, "{said:?}");
        assert!(!said.iter().any(|w| w.contains("secret")), "{said:?}");
        for named in [
            "proof 600 IN TXT",
            "long IN TXT",
            "old IN SPF",
            "mail IN MX ten",
        ] {
            assert!(
                said.iter().any(|w| w.contains(named)),
                "{named} in {said:?}"
            );
        }
    }

    #[test]
    fn every_record_of_a_large_zone_comes_and_the_ones_that_do_not_are_counted() {
        let mut zone = String::from(
            "$TTL 300\n@ IN SOA ns1.example. root.bob.example. 1 3600 600 604800 300\n",
        );
        for n in 0..6000 {
            zone += &format!("h{n} IN A 192.0.2.{}\n", n % 250);
        }
        for n in 0..70 {
            zone += &format!("bad{n} IN A 192.0.2.999\n");
        }
        let mut s = ReadState::default();
        s.zones.insert("bob.example".to_owned(), zone);
        let zones = build_zones(&mut s, &BTreeSet::from(["bob.example".to_owned()]));
        assert_eq!(zones[0]["records"].as_array().unwrap().len(), 6000);
        assert_eq!(s.warning_count, 51);
        let last = s.warnings.last().unwrap()["message"].as_str().unwrap();
        assert!(last.starts_with("20 more records of bob.example"), "{last}");
    }

    #[test]
    fn a_list_in_a_message_ends_with_the_number_it_leaves_out() {
        assert_eq!(listed(&["a", "b"], ", ", 10), "a, b");
        assert_eq!(
            listed(&["alpha", "beta", "gamma", "d"], ", ", 12),
            "alpha, beta (+2)"
        );
        assert_eq!(listed::<&str>(&[], ", ", 10), "");
    }

    #[tokio::test]
    async fn what_the_source_says_reaches_the_site_and_the_user_and_no_job_shows_it() {
        use crate::cpanel_fetch::{FETCH_STEPS, WEB_USERDATA_DIR, facts::Said, received};
        use crate::job_progress::{JobSpec, TrackedJobs, blocking};
        use base64::Engine as _;
        use std::os::unix::fs::PermissionsExt as _;
        let dir = crate::test_dir::TestDir::new("xpanel-source-words");
        let db: std::sync::Arc<dyn crate::ports::AgentDbPort> = std::sync::Arc::new(
            crate::state_store::LocalAgentDb::new(Path::new(":memory:"), &dir),
        );
        let jobs = TrackedJobs::new(db.clone());
        let spec = |kind, steps| JobSpec {
            kind,
            account_id: None,
            actor: "root".to_owned(),
            summary: "Archive".to_owned(),
            steps,
            cancellable: false,
        };
        let row = async |kind: &str| {
            let mut rows = db.list_durable_jobs(Some(kind), None, 1).await.unwrap();
            json!(rows.remove(0).detail).to_string()
        };

        // A user made by SQL, a block of many lines, and a choice of PHP from another server.
        let hash = "*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19";
        let headers: String = (0..60)
            .map(|n| format!("Header set X-Shop-{n} \"value {n} with some words\"\n"))
            .collect();
        let block = format!("{headers}RewriteEngine On\nRewriteRule ^/old$ /new [R=301,L]\n");
        let said = Said {
            php: "---\ndefault: ea-php83\n".to_owned(),
            facts: format!(
                "web\t{WEB_USERDATA_DIR}/std/2_4/bob/bob.example/own.conf\t{}\n\
                 dbuser\treport\tlocalhost\tmysql_native_password\t{hash}\n\
                 grant\tGRANT USAGE ON *.* TO `report`@`localhost` IDENTIFIED BY PASSWORD '{hash}'\n\
                 grant\tGRANT SELECT ON `bob\\_wp`.* TO `report`@`localhost`\nread\n",
                base64::engine::general_purpose::STANDARD.encode(&block)
            ),
        };
        let bytes = archive(&[
            Item::Dir("cpmove-bob"),
            Item::File("cpmove-bob/cp/bob", CP),
            Item::File("cpmove-bob/userdata/main", MAIN),
            Item::File(
                "cpmove-bob/userdata/bob.example",
                b"---\ndocumentroot: /home/bob/public_html\nhomedir: /home/bob\nphpversion: inherit\n",
            ),
            Item::File("cpmove-bob/mysql/bob_wp.sql", b"CREATE TABLE t (id int);\n"),
            Item::Dir("cpmove-bob/homedir"),
            Item::File(
                "cpmove-bob/homedir/.cl.selector/defaults.cfg",
                b"[versions]\nphp = 7.4\n",
            ),
            Item::File("cpmove-bob/homedir/public_html/.htaccess", b"# own\n"),
        ]);
        let id = uuid::Uuid::new_v4().to_string();
        let folder = dir.join("server/transfers/cpanel");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(format!("{id}.tar.gz")), &bytes).unwrap();

        let fetch = "restore.cpanel-import.fetch";
        let (root, import) = (dir.to_path_buf(), id.clone());
        let of_archive = (bytes.len() as u64, "a".repeat(64), 100);
        jobs.run(spec(fetch, FETCH_STEPS), async move {
            received(&root, &import, of_archive, Some(&said))
        })
        .await
        .unwrap();
        let kept = folder.join(format!("{id}.facts.json"));
        let mode = std::fs::metadata(&kept).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        let inspect = "restore.cpanel-import.inspect";
        // `report` keeps its name, so the import asks MariaDB whether it is free.
        let answered = ServerNames {
            mariadb_read: true,
            ..ServerNames::default()
        };
        let (root, import) = (dir.to_path_buf(), id.clone());
        jobs.run(spec(inspect, INSPECT_STEPS), async move {
            blocking(move || inspect_job(&root, &import, &json!({}), &answered, &|_| Vec::new()))
                .await
                .unwrap()
        })
        .await
        .unwrap();
        for shown in [row(fetch).await, row(inspect).await] {
            assert!(shown.contains("\"succeeded\""), "{shown}");
            let part = (0..=hash.len() - 8).find(|at| shown.contains(&hash[*at..at + 8]));
            assert_eq!(part, None, "{shown}");
            assert!(!shown.contains("X-Shop"), "{shown}");
        }

        let plan = take_read(&id).unwrap()["plan"].take();
        let users = plan["dbUsers"].as_array().unwrap();
        let user = users.iter().find(|u| u["name"] == "report").unwrap();
        assert_eq!(user["authString"], hash);
        assert_eq!(
            user["grants"],
            json!([{ "database": "bob_wp", "privileges": ["SELECT"] }])
        );
        assert_eq!(plan["domains"][0]["phpVersion"], "8.3");
        let lines = host_lines::parse(plan["siteLines"].as_array().unwrap()).unwrap();
        let home = staged_with(&bytes, |sink| {
            sink.site_lines = lines;
            Ok(())
        });
        let site = String::from_utf8(home.unwrap().1["public_html/.htaccess"].clone()).unwrap();
        for line in block.lines().filter(|l| l.starts_with("Header")) {
            assert!(site.lines().any(|l| l == line), "{line} in {site}");
        }
        assert!(site.lines().any(|l| l == "RewriteEngine On"), "{site}");
        assert!(site.ends_with("# own\n"), "{site}");
    }

    #[tokio::test]
    async fn a_sync_that_stops_before_its_restore_says_so_and_names_the_archive_it_holds() {
        let dir = crate::test_dir::TestDir::new("xpanel-archive-sync");
        let store = crate::state_store::FileDesiredStateStore::new(dir.to_path_buf());
        let account = crate::staging::tests::account();
        let executor = LinuxHostExecutor::default().for_account_data();
        let id = uuid::Uuid::new_v4().to_string();
        let source = json!({ "method": "inbox", "filename": "bob.tar", "changedSince": 100 });
        let run = |request: Value| {
            let (executor, store, account, id) = (&executor, &store, &account, &id);
            let source = &source;
            async move {
                sync(executor, id, account, &[], source, request, store, None)
                    .await
                    .unwrap_err()
            }
        };
        // Without the time of the last copy nothing tells what was written here since.
        let failed = run(json!({})).await;
        assert_eq!(failed.code, ErrorCode::PreconditionFailed);
        assert_eq!(
            failed.detail["replaces"],
            json!({ "files": null, "tables": null })
        );
        let failed = run(json!({ "copiedAt": 100 })).await;
        assert_eq!(failed.code, ErrorCode::NotFound);
        assert_eq!(failed.detail["restoreStarted"], false);
        assert!(!failed.detail.contains_key("archive"));

        // An archive without a source time cannot tell what the next sync starts from.
        crate::cpanel_fetch::inbox::list(&dir).unwrap();
        let inbox = dir.join(crate::cpanel_fetch::inbox::INBOX_REL);
        std::fs::write(inbox.join("bob.tar"), b"archive").unwrap();
        let failed = run(json!({ "copiedAt": 100 })).await;
        assert_eq!(failed.code, ErrorCode::PreconditionFailed);
        assert_eq!(failed.detail["restoreStarted"], false);
        assert_eq!(failed.detail["archive"]["bytes"], 7);
    }

    #[test]
    fn a_sync_stops_at_what_was_written_here_and_names_it() {
        assert!(refuse_to_replace((0, &[]), &[]).is_ok());
        let names = ["public_html/a.php".to_owned()];
        let tables: Vec<String> = (0..7).map(|n| format!("bob_wp.t{n}")).collect();
        let e = refuse_to_replace((1, &names), &tables).unwrap_err();
        assert!(e.message.contains(
            "files 1, database tables 7, such as public_html/a.php, bob_wp.t0, bob_wp.t1, bob_wp.t2, bob_wp.t3, bob_wp.t4;"
        ), "{}", e.message);
        assert_eq!(e.detail["replaces"], json!({ "files": 1, "tables": 7 }));
    }

    #[test]
    fn restore_rejects_reuse_of_an_imported_username_for_another_account() {
        for delta in [false, true] {
            let mut body = json!({"username":"bob", "sha256":"a".repeat(64), "delta":delta});
            assert!(parse_restore(&body, "original").is_err());
            body["accountId"] = json!("original");
            assert!(parse_restore(&body, "original").is_ok());
            let Err(error) = parse_restore(&body, "replacement") else {
                panic!("a different account cannot receive the archive");
            };
            assert_eq!(error.code, ErrorCode::PreconditionFailed);
        }
        assert!(verify_restore_account("original", None).is_err());
        assert!(verify_restore_account("original", Some("replacement")).is_err());
    }

    #[test]
    fn a_restore_takes_each_database_name_the_review_takes() {
        let restore = |source: &str| {
            let map = json!([{ "sourceName": source, "target": "bob_shop" }]);
            let body = json!({ "username": "bob", "accountId": "original", "sha256": "a".repeat(64), "databases": map });
            parse_restore(&body, "original").map(|r| r.databases)
        };
        for name in ["bob_shop", "shop.old", "Shop-2"] {
            assert!(formats::is_db_name(name));
            let taken = restore(name).expect("the review takes this name");
            assert_eq!(taken, [(name.to_owned(), "bob_shop".to_owned())]);
        }
        for name in ["", "../shop", "a/b", ".shop", "-shop"] {
            assert!(
                !formats::is_db_name(name) && restore(name).is_err(),
                "{name}"
            );
        }
    }

    #[test]
    fn a_mail_folder_is_named_on_disk_as_dovecot_opens_it() {
        // RFC 3501's example, and the Arabic name CyberPanel's Dovecot wrote for "أرشيف".
        assert_eq!(
            modified_utf7("~peter/mail/台北/日本語"),
            "~peter/mail/&U,BTFw-/&ZeVnLIqe-"
        );
        let cases = [
            (
                "mail/shop.example/info/.أرشيف/cur/1",
                "mail/shop.example/info/.&BiMGMQY0BkoGQQ-/cur/1",
            ),
            (
                "mail/shop.example/info/.Projects.أرشيف",
                "mail/shop.example/info/.Projects.&BiMGMQY0BkoGQQ-",
            ),
            ("mail/.R&D/new/2", "mail/.R&-D/new/2"),
            // Already as Dovecot keeps it, or not a folder name.
            (
                "mail/shop.example/info/.&BiMGMQY0BkoGQQ-/cur/1",
                "mail/shop.example/info/.&BiMGMQY0BkoGQQ-/cur/1",
            ),
            ("mail/.R&-D/new/2", "mail/.R&-D/new/2"),
            (
                "mail/shop.example/info/.Sent/cur/3",
                "mail/shop.example/info/.Sent/cur/3",
            ),
            (
                "mail/shop.example/info/cur/أرشيف",
                "mail/shop.example/info/cur/أرشيف",
            ),
            ("public_html/.أرشيف", "public_html/.أرشيف"),
        ];
        for (rel, on_disk) in cases {
            assert_eq!(maildir_on_disk(rel), on_disk, "{rel}");
        }
        assert_eq!(
            modified_utf7_text("&BiMGMQY0BkoGQQ-").as_deref(),
            Some("أرشيف")
        );
        // A run that holds plain ASCII, odd bytes or trailing bits is not one Dovecot reads.
        for name in ["&AEE-", "&BiN-", "&BiMG-", "a&b", "أ"] {
            assert_eq!(modified_utf7_text(name), None, "{name}");
        }
    }

    #[test]
    fn a_maildir_root_s_subscriptions_name_its_folders_as_dovecot_opens_them() {
        let source = "V\t2\n\nProjects\nProjects\t2026\nأرشيف\nProjects\tأرشيف\nR&-D\n\u{1}t\n";
        let here = "V\t2\n\nProjects\nProjects\t2026\n&BiMGMQY0BkoGQQ-\nProjects\t&BiMGMQY0BkoGQQ-\nR&-D\n\u{1}t\n";
        assert_eq!(subscribed_on_disk(source), here);
        let entry = |rel| HomeEntry {
            kind: Kind::File,
            path: "x",
            rel,
            mode: 0o600,
            mtime: 1,
            size: source.len() as u64,
            link: None,
        };
        for (rel, rewritten) in [
            ("mail/subscriptions", true),
            ("mail/shop.example/info/subscriptions", true),
            ("mail/shop.example/subscriptions", false),
            ("public_html/subscriptions", false),
        ] {
            let got = subscriptions_on_disk(&entry(rel), None, &mut source.as_bytes()).unwrap();
            assert_eq!(
                got.as_deref(),
                rewritten.then_some(here.as_bytes()),
                "{rel}"
            );
        }
    }

    #[test]
    fn only_a_pre_extraction_refusal_signals_a_safe_restore_retry() {
        let refusal = before_restore(xpanel_err(ErrorCode::LimitExceeded, "quota"));
        let problem = crate::error::AgentProblem::from_xpanel_error(&refusal, "/restore");
        let body = serde_json::to_value(problem.body).unwrap();
        assert_eq!(body["details"]["restoreStarted"], false);
        let error = xpanel_err(ErrorCode::PreconditionFailed, "comparison");
        let problem = crate::error::AgentProblem::from_xpanel_error(&error, "/restore");
        let body = serde_json::to_value(problem.body).unwrap();
        assert!(body["details"]["restoreStarted"].is_null());
    }

    #[test]
    fn a_disk_limit_below_the_blocks_of_the_files_rises_with_room_to_grow() {
        let mut s = ReadState {
            // 14,548 MB of blocks: more than the sizes of the files add up to.
            blocks: 14_548 * 256,
            ..ReadState::default()
        };
        let mut raised = json!({ "diskQuotaMb": 13_685 });
        assert_eq!(disk_space(&mut s, &mut raised), (14_548, 16_002));
        assert_eq!(raised["diskQuotaMb"], 16_002);
        assert_eq!(s.warnings.len(), 1);
        let text = s.warnings[0]["message"].as_str().unwrap();
        assert!(
            text.contains("14548 MB") && text.contains("13685 MB"),
            "{text}"
        );
        for kept in [json!(20_000), json!("unlimited"), Value::Null] {
            let mut account = json!({ "diskQuotaMb": kept });
            disk_space(&mut s, &mut account);
            assert_eq!(account["diskQuotaMb"], kept);
        }
        assert_eq!(s.warnings.len(), 1);
        s.blocks = 1;
        assert_eq!(disk_space(&mut s, &mut json!({})), (1, 1025));
    }

    enum Item<'a> {
        File(&'a str, &'a [u8]),
        Dir(&'a str),
        Symlink(&'a str, &'a str),
        Hardlink(&'a str, &'a str),
        Fifo(&'a str),
        /// An empty file with the setuid bit.
        Setuid(&'a str),
        /// A name written straight into the header, bypassing the builder's own path checks.
        RawName(&'a str),
    }

    fn archive(items: &[Item<'_>]) -> Vec<u8> {
        let mut b = tar::Builder::new(GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        for item in items {
            let mut h = tar::Header::new_gnu();
            h.set_mode(0o644);
            h.set_size(0);
            match item {
                Item::File(p, data) => {
                    h.set_size(data.len() as u64);
                    b.append_data(&mut h, p, *data).unwrap();
                }
                Item::Dir(p) => {
                    h.set_entry_type(EntryType::Directory);
                    b.append_data(&mut h, p, std::io::empty()).unwrap();
                }
                Item::Symlink(p, t) | Item::Hardlink(p, t) => {
                    h.set_entry_type(if matches!(item, Item::Symlink(..)) {
                        EntryType::Symlink
                    } else {
                        EntryType::Link
                    });
                    b.append_link(&mut h, p, t).unwrap();
                }
                Item::Fifo(p) => {
                    h.set_entry_type(EntryType::Fifo);
                    b.append_data(&mut h, p, std::io::empty()).unwrap();
                }
                Item::Setuid(p) => {
                    h.set_mode(0o4755);
                    b.append_data(&mut h, p, std::io::empty()).unwrap();
                }
                Item::RawName(p) => {
                    h.as_gnu_mut().unwrap().name[..p.len()].copy_from_slice(p.as_bytes());
                    h.set_cksum();
                    b.append(&h, std::io::empty()).unwrap();
                }
            }
        }
        b.into_inner().unwrap().finish().unwrap()
    }

    const CP: &[u8] = b"USER=bob\nDNS=bob.example\nDNS1=shop.example\nPLAN=basic\nCONTACTEMAIL=Owner@Bob.Example\nMAXSQL=5\nMAXPOP=unlimited\nBWLIMIT=1073741824\nIP=192.0.2.5\n";
    const MAIN: &[u8] = b"---\naddon_domains:\n  shop.example: shop.bob.example\nmain_domain: bob.example\nparked_domains:\n  - bob.net\nsub_domains:\n  - shop.bob.example\n  - blog.bob.example\n  - '*.bob.example'\n";
    const UD: &[u8] = b"---\ndocumentroot: /home/bob/public_html\nhomedir: /home/bob\nphpversion: ea-php82\nserveralias: www.bob.example mail.bob.example\nservername: bob.example\nssl_redirect: 1\n";
    const GRANTS: &[u8] =
        b"GRANT USAGE ON *.* TO 'bob'@'localhost' IDENTIFIED BY PASSWORD '*AAA';\n\
GRANT ALL PRIVILEGES ON `bob\\_wp`.* TO 'bob_wpuser'@'localhost';\n\
GRANT SELECT, INSERT ON `bob\\_wp`.* TO 'bob_wpuser'@'192.0.2.9' WITH GRANT OPTION;\n\
GRANT SELECT ON `bob\\_%`.* TO 'bob_any'@'localhost';\n\
GRANT FILE ON *.* TO 'bob_wpuser'@'localhost';\n\
DROP DATABASE bob_wp;\n";

    fn sample(extra: &[Item<'_>]) -> Vec<u8> {
        let mut items = vec![
            Item::Dir("cpmove-bob"),
            Item::File("cpmove-bob/cp/bob", CP),
            Item::File("cpmove-bob/userdata/main", MAIN),
            Item::File("cpmove-bob/userdata/bob.example", UD),
            Item::File("cpmove-bob/mysql.sql", GRANTS),
            Item::File("cpmove-bob/mysql/bob_wp.sql", b"CREATE TABLE t (id int);\n"),
            Item::File("cpmove-bob/cron/bob", b"MAILTO=x@bob.example\nSHELL=/bin/bash\nPATH=/usr/bin:/home/bob/bin:/opt/none/bin\n*/5 * * * * php /home/bob/public_html/cron.php\nAPP_ENV=\"it's live\"\n@daily php /home/bob/public_html/day.php\n@reboot /bin/true\nnot a schedule\n"),
            Item::File("cpmove-bob/shadow", b"$6$secret"),
            Item::Dir("cpmove-bob/homedir"),
            Item::File("cpmove-bob/homedir/public_html/index.php", b"<?php echo 1;"),
            Item::File("cpmove-bob/homedir/.my.cnf", b"[client]\npassword=old\n"),
            Item::File("cpmove-bob/homedir/etc/bob.example/passwd", b"info:x:1:1::/home/bob/mail/bob.example/info:/home/bob\nBad Name:x\n"),
            Item::File("cpmove-bob/homedir/etc/bob.example/quota", b"info:52428800\n"),
            Item::File("cpmove-bob/homedir/mail/bob.example/info/cur/1", b"Subject: hi\n"),
            Item::Symlink("cpmove-bob/homedir/www", "public_html"),
            Item::File("cpmove-bob/homedir/public_html/members/.htaccess", b"RewriteEngine on\nRewriteCond ${LeechProtect:/home/bob/public_html/members:%{REMOTE_USER}:%{REMOTE_ADDR}:4} leech\nRewriteRule .* https://bob.example/stop [R]\nOptions -Indexes"),
            Item::File("cpmove-bob/homedir/public_html/members/.leechprotect-conf", b"email=alerts@bob.example\nkill=1\n"),
        ];
        items.extend(extra.iter().map(|i| match i {
            Item::File(p, d) => Item::File(p, d),
            Item::Dir(p) => Item::Dir(p),
            Item::Symlink(p, t) => Item::Symlink(p, t),
            Item::Hardlink(p, t) => Item::Hardlink(p, t),
            Item::Fifo(p) => Item::Fifo(p),
            Item::Setuid(p) => Item::Setuid(p),
            Item::RawName(p) => Item::RawName(p),
        }));
        archive(&items)
    }

    fn codes(plan: &Value) -> Vec<String> {
        plan["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w["code"].as_str().unwrap().to_owned())
            .collect()
    }

    const NOW: &str = "2026-12-16T00:00:00.000Z";

    #[test]
    fn an_account_reads_the_same_whichever_of_its_records_comes_first() {
        formats::tests::reads_in_any_order(&sample(&[]), &["cpmove-bob/homedir"]);
    }

    #[test]
    fn a_home_packed_as_a_link_is_named_as_missing() {
        let read = |home: Item<'_>| {
            let bytes = archive(&[
                Item::Dir("cpmove-bob"),
                Item::File("cpmove-bob/cp/bob", CP),
                Item::File("cpmove-bob/userdata/main", MAIN),
                Item::File("cpmove-bob/userdata/bob.example", UD),
                home,
            ]);
            let read = read_archive(bytes.as_slice(), None, Limits::default(), None, NOW).unwrap();
            codes(&read.plan).contains(&"home-missing".to_owned())
        };
        assert!(read(Item::Symlink("cpmove-bob/homedir", "/disk2/bob")));
        assert!(!read(Item::Dir("cpmove-bob/homedir")));
    }

    #[test]
    fn a_cpanel_accounts_own_choices_come_along_and_the_rest_is_named() {
        let cp = [
            CP,
            b"CONTACTEMAIL2=second@bob.example\nMXCHECK-shop.example=remote\nMXCHECK-bob.net=0\n",
        ]
        .concat();
        let moved = String::from_utf8(UD.to_vec())
            .unwrap()
            .replace("/home/bob", "/srv/homes/bob");
        let bytes = archive(&[
            Item::Dir("cpmove-bob"),
            Item::File("cpmove-bob/cp/bob", &cp),
            Item::File("cpmove-bob/userdata/main", MAIN),
            Item::File("cpmove-bob/userdata/bob.example", moved.as_bytes()),
            Item::File(
                "cpmove-bob/userdata/bob.example.php-fpm.yaml",
                b"---\n_is_present: 1\npm_max_children: 9\npm_max_requests: 500\nphp_admin_value_memory_limit:\n  name: php_admin_value[memory_limit]\n  value: 384M\nphp_admin_value_error_log:\n  name: php_admin_value[error_log]\n  value: '[% homedir %]/logs/x.log'\n",
            ),
            Item::File("cpmove-bob/vad/bob.net", b"bob.net: bob.example\n"),
            Item::File(
                "cpmove-bob/va/bob.example",
                b"*: first@other.example,second@other.example\n",
            ),
            Item::File("cpmove-bob/psql/bob_stats.tar", b"dump"),
            Item::File("cpmove-bob/team/bob", b"ann:x\n"),
            Item::File("cpmove-bob/cron/bob", b"1 2 * * * /srv/homes/bob/bin/job\n3 4 * * * sudo service php reload\n5 6 * * * cat%hello\n"),
            Item::Dir("cpmove-bob/homedir"),
        ]);
        let mut read = read_archive(bytes.as_slice(), None, Limits::default(), None, NOW).unwrap();
        source_php::settle(&mut read, &Value::Null);
        mail_route::settle(&mut read, &Value::Null);
        let plan = &read.plan;
        assert_eq!(
            plan["domains"][0]["phpIni"],
            json!({ "memory_limit": "384M" })
        );
        assert_eq!(plan["domains"][0]["phpWorkers"], 9);
        assert_eq!(
            plan["mailRoutes"],
            json!([{ "domain": "shop.example", "mode": "remote" }])
        );
        let mail = |domain: &str| {
            let rows = plan["mail"].as_array().unwrap();
            rows.iter().find(|r| r["domain"] == domain).unwrap().clone()
        };
        assert_eq!(mail("bob.net")["forwardDomain"], "bob.example");
        assert_eq!(
            mail("bob.example")["defaultAddress"]["to"],
            json!(["first@other.example"])
        );
        assert!(
            plan["cronJobs"].to_string().contains("/home/bob/bin/job"),
            "{}",
            plan["cronJobs"]
        );
        let said = plan["warnings"].to_string();
        for named in [
            "default-address-truncated",
            "bob_stats",
            "logins-not-imported",
            "cron-needs-sudo",
            "hold a % without a backslash before it: the old server ended the command there and gave it the rest as input, this server runs the whole line; check them before enabling them: cat%hello",
            "\"snippet\":\"pm_max_requests 500\"",
            "second@bob.example",
        ] {
            assert!(said.contains(named), "{named} in {said}");
        }
    }

    #[test]
    fn an_ftp_login_on_a_mailbox_with_the_same_password_becomes_ftp_on_that_mailbox() {
        let h = format!("$6$s${}", "b".repeat(86));
        let shadow = format!("info:{h}:19000::::::\n");
        let ftp = format!(
            "info@bob.example:{h}:1:1:bob:/home/bob/public_html:/bin/ftpsh\nnew@bob.example:$1$x$y:1:1:bob:/home/bob:/bin/ftpsh\n"
        );
        let read = read_archive(
            sample(&[
                Item::File(
                    "cpmove-bob/homedir/etc/bob.example/shadow",
                    shadow.as_bytes(),
                ),
                Item::File("cpmove-bob/proftpdpasswd", ftp.as_bytes()),
            ])
            .as_slice(),
            None,
            Limits::default(),
            None,
            NOW,
        )
        .unwrap();
        let plan = &read.plan;
        let info = plan["mailboxes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["address"] == "info@bob.example")
            .unwrap();
        assert_eq!(info["ftpDir"], json!("public_html"));
        assert_eq!(info["passwordResetRequired"], json!(false));
        assert_eq!(plan["ftpAccounts"][0]["login"], json!("new@bob.example"));
        assert_eq!(plan["ftpAccounts"][0]["ftpDir"], json!(""));
        assert_eq!(plan["ftpAccounts"][0]["passwordResetRequired"], json!(true));
        assert!(!codes(plan).iter().any(|c| c == "ftp-accounts-not-imported"));
    }

    #[test]
    fn the_accounts_own_ftp_login_keeps_its_name() {
        let hash = |c: &str| format!("$6$s${}", c.repeat(86));
        // The FTP password, the one of the mailbox at the account's address, and its name here.
        let read = |password: &str, mailbox: Option<String>, target: Option<&str>| {
            let ftp = format!(
                "bob:{password}:1:1:bob:/home/bob:/bin/ftpsh\nbob_logs:{password}:1:1:bob:/home/bob/logs:/bin/ftpsh\n"
            );
            let shadow = mailbox.map(|h| format!("bob:{h}:19000::::::\n"));
            let mut items = vec![Item::File("cpmove-bob/proftpdpasswd", ftp.as_bytes())];
            if let Some(shadow) = &shadow {
                let users = b"bob:x:1:1::/home/bob/mail/bob.example/bob:/home/bob\n";
                items.extend([
                    Item::File("cpmove-bob/homedir/etc/bob.example/passwd", users),
                    Item::File(
                        "cpmove-bob/homedir/etc/bob.example/shadow",
                        shadow.as_bytes(),
                    ),
                ]);
            }
            let limits = Limits::default();
            let plan = read_archive(sample(&items).as_slice(), target, limits, None, NOW)
                .unwrap()
                .plan;
            let all = ["ftpAccounts", "mailboxes"].map(|k| plan[k].as_array().unwrap().clone());
            let own: Vec<Value> = (all.concat().into_iter())
                .filter(|f| f["sourceLogin"] == "bob")
                .collect();
            let said: Vec<String> = (plan["warnings"].as_array().unwrap().iter())
                .filter(|w| w["code"].as_str().unwrap().starts_with("ftp-account"))
                .map(|w| w["message"].as_str().unwrap().to_owned())
                .collect();
            (own, said)
        };
        let named = |item: &Value| {
            assert_eq!(item["ftpDir"], "");
            assert_eq!(item["authString"], format!("{{SHA512-CRYPT}}{}", hash("b")));
            let at = item["login"].as_str().or(item["address"].as_str());
            (at.unwrap().to_owned(), item["ftpLogin"].clone())
        };
        let same = Some(hash("b"));
        for (mailbox, at) in [
            (None, "bob@bob.example"),
            (same.clone(), "bob@bob.example"),
            (Some(hash("c")), "bob-ftp@bob.example"),
        ] {
            let (own, said) = read(&hash("b"), mailbox, None);
            assert_eq!(own.len(), 1, "{own:?}");
            assert_eq!(named(&own[0]), (at.to_owned(), json!("bob")));
            assert_eq!(said, [""; 0]);
        }
        // Another name here: the login is a plain FTP account, and never part of a mailbox.
        let (own, said) = read(&hash("b"), same, Some("bobby"));
        assert_eq!(
            named(&own[0]),
            ("bob-ftp@bob.example".to_owned(), Value::Null)
        );
        assert_eq!(
            said,
            ["FTP account bob signs in as bob-ftp@bob.example here"]
        );
        // A password that cannot be kept, or that is locked: said, as for every other login.
        for password in ["$1$x$y", &format!("!{}", hash("b"))] {
            let (own, said) = read(password, None, None);
            assert!(own.is_empty(), "{own:?}");
            assert!(
                said.len() == 1
                    && said[0].starts_with("the login bob reaches this account's files"),
                "{said:?}"
            );
        }
    }

    #[test]
    fn a_renamed_accounts_ftp_name_is_kept_where_no_account_here_can_take_it() {
        let hash = format!("$6$s${}", "b".repeat(86));
        for (source, target, kept) in [
            ("bob", "bobby", false),
            ("Bob", "bobby", false),
            ("bob.example", "bobexample", true),
            ("bob_example-ftp7", "bobexampleftp7", true),
            ("sixteenletters16", "bobby", false),
            ("seventeenletters7", "seventeenletter", true),
            ("www-data", "wwwdata1", false),
        ] {
            let mut s = ReadState {
                source_user: source.to_owned(),
                target: target.to_owned(),
                ..ReadState::default()
            };
            // The mailbox at its address has the same password and still stays without FTP.
            let address = format!("{}@bob.example", source.to_ascii_lowercase());
            let stored = format!("{{SHA512-CRYPT}}{hash}");
            let mut mailboxes = [json!({ "address": address, "authString": stored })];
            let own = BTreeSet::from(["bob.example".to_owned()]);
            let mut out = Vec::new();
            let (to, home) = (&mut out, Some(String::new()));
            add_own_ftp(&mut s, &own, &mut mailboxes, to, "bob.example", home, &hash);
            assert!(mailboxes[0]["ftpDir"].is_null(), "{source}");
            assert_eq!(out.len(), 1, "{source}");
            let name = if kept { json!(source) } else { Value::Null };
            assert_eq!(out[0]["ftpLogin"], name, "{source}");
            let renamed = s
                .warnings
                .iter()
                .any(|w| w["code"] == "ftp-account-renamed");
            assert_eq!(renamed, !kept, "{source}");
        }
    }

    #[test]
    fn an_ftp_folder_and_a_sites_php_settings_follow_the_links_of_the_home() {
        let ftp = "up@bob.example:$1$x$y:1:1:bob:/home/bob/shop/files:/bin/ftpsh\nround@bob.example:$1$x$y:1:1:bob:/home/bob/round:/bin/ftpsh\n";
        let data = sample(&[
            Item::File("cpmove-bob/proftpdpasswd", ftp.as_bytes()),
            Item::Dir("cpmove-bob/homedir/sites/shop/data"),
            Item::Symlink("cpmove-bob/homedir/shop", "/home/bob/sites/shop"),
            Item::Symlink("cpmove-bob/homedir/sites/shop/files", "data"),
            Item::Symlink("cpmove-bob/homedir/round", "round"),
            Item::File("cpmove-bob/homedir/own/.user.ini", b"memory_limit = 64M\n"),
        ]);
        use nix::sys::memfd::{MFdFlags, memfd_create};
        use std::io::Seek;
        let mut file =
            std::fs::File::from(memfd_create("import-links", MFdFlags::MFD_CLOEXEC).unwrap());
        let sql = crate::test_dir::TestDir::new("xpanel-import-dumps");
        let mut sink = Sink::new(file.try_clone().unwrap(), sql.to_path_buf());
        sink.site_php = ["shop", "own", ""]
            .into_iter()
            .flat_map(|folder| {
                [("memory_limit", "300M"), ("max_input_time", "90")]
                    .map(|(key, value)| [folder, key, value].map(str::to_owned).into())
            })
            .collect();
        let read = read_archive(
            data.as_slice(),
            None,
            Limits::default(),
            Some(&mut sink),
            NOW,
        )
        .unwrap();
        sink.finish().unwrap();
        let folder = |login: &str| {
            let accounts = read.plan["ftpAccounts"].as_array().unwrap();
            accounts.iter().find(|a| a["login"] == login).unwrap()["ftpDir"].clone()
        };
        assert_eq!(folder("up@bob.example"), "sites/shop/data");
        assert_eq!(folder("round@bob.example"), "round");
        file.rewind().unwrap();
        let mut home = BTreeMap::new();
        for entry in tar::Archive::new(flate2::read::GzDecoder::new(file))
            .entries()
            .unwrap()
        {
            let mut entry = entry.unwrap();
            let name = entry.path().unwrap().to_string_lossy().into_owned();
            let mut text = Vec::new();
            entry.read_to_end(&mut text).unwrap();
            home.insert(name, String::from_utf8_lossy(&text).into_owned());
        }
        for file in ["sites/shop/.user.ini", ".user.ini"] {
            let made = &home[file];
            assert!(
                made.ends_with("memory_limit = 300M\nmax_input_time = 90\n"),
                "{file}: {made}"
            );
        }
        // The site's own file wins over the setting of its old panel.
        let own = &home["own/.user.ini"];
        assert!(own.starts_with("memory_limit = 64M\n") && own.ends_with("max_input_time = 90\n"));
        assert!(!own.contains("300M"), "{own}");
    }

    #[test]
    fn the_account_keeps_its_sha512_password_and_other_schemes_need_a_reset() {
        let read_with = |shadow: &'static [u8]| {
            read_archive(
                sample(&[Item::File("cpmove-bob/shadow", shadow)]).as_slice(),
                None,
                Limits::default(),
                None,
                NOW,
            )
            .unwrap()
            .plan
        };
        let kept = read_with(b"$6$saltsalt$aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n");
        assert_eq!(
            kept["account"]["authString"],
            "{SHA512-CRYPT}$6$saltsalt$aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
        assert_eq!(kept["account"]["passwordResetRequired"], false);
        assert!(!kept["warnings"].to_string().contains("account password"));
        let md5 = read_with(b"$1$salt$abcdefghijklmnopqrstuv\n");
        assert!(md5["account"]["authString"].is_null());
        assert_eq!(md5["account"]["passwordResetRequired"], true);
        assert!(md5["warnings"].to_string().contains("account password"));
    }

    #[test]
    fn an_md5_crypt_password_goes_on_opening_the_mail_and_nothing_else() {
        let hash = "$1$saltsalt$abcdefghijklmnopqrstuv";
        let shadow = format!("info:{hash}:19000::::::\n");
        let ftp = format!("up@bob.example:{hash}:1:1:bob:/home/bob/public_html:/bin/ftpsh\n");
        let data = archive(&[
            Item::File("cpmove-bob/cp/bob", CP),
            Item::File("cpmove-bob/shadow", hash.as_bytes()),
            Item::File("cpmove-bob/proftpdpasswd", ftp.as_bytes()),
            Item::File(
                "cpmove-bob/homedir/etc/bob.example/passwd",
                b"info:x:1:1::/home/bob/mail/bob.example/info:/home/bob\n",
            ),
            Item::File(
                "cpmove-bob/homedir/etc/bob.example/shadow",
                shadow.as_bytes(),
            ),
            Item::File("cpmove-bob/homedir/mail/new/88", b"new"),
        ]);
        let (plan, _, _) = staged_with_inbox(&data, &[], false, Some("bob@bob.example")).unwrap();
        for mailbox in plan["mailboxes"].as_array().unwrap() {
            assert_eq!(mailbox["authString"], format!("{{MD5-CRYPT}}{hash}"));
            assert_eq!(mailbox["passwordResetRequired"], false);
        }
        assert_eq!(plan["account"]["passwordResetRequired"], true);
        assert_eq!(plan["ftpAccounts"][0]["login"], "up@bob.example");
        assert_eq!(plan["ftpAccounts"][0]["passwordResetRequired"], true);
        let said = plan["warnings"].to_string();
        assert!(
            said.contains("in a strong one: info@bob.example, bob@bob.example"),
            "{said}"
        );
        assert!(!said.contains(hash));
    }

    #[test]
    fn a_database_name_keeps_its_capitals_dashes_and_dots() {
        let read = read_archive(
            sample(&[
                Item::File(
                    "cpmove-bob/mysql/bob_ShopDB.sql",
                    b"CREATE TABLE t (id int);\n",
                ),
                Item::File(
                    "cpmove-bob/mysql/bob_my-db.sql",
                    b"CREATE TABLE t (id int);\n",
                ),
                Item::File(
                    "cpmove-bob/mysql/Stock-Cap.v2.sql",
                    b"CREATE TABLE t (id int);\n",
                ),
                // A server with prefixing off: the name stays as the site's configuration has it.
                Item::File(
                    "cpmove-bob/mysql/wordpress.sql",
                    b"CREATE TABLE t (id int);\n",
                ),
                Item::File("cpmove-bob/mysql/sys.sql", b"CREATE TABLE t (id int);\n"),
                Item::File(
                    "cpmove-bob/mysql/test_shop.sql",
                    b"CREATE TABLE t (id int);\n",
                ),
            ])
            .as_slice(),
            None,
            Limits::default(),
            None,
            NOW,
        )
        .unwrap();
        let names: Vec<_> = read.plan["databases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["name"].as_str().unwrap().to_owned())
            .collect();
        assert!(names.contains(&"bob_ShopDB".to_owned()), "{names:?}");
        assert!(names.contains(&"bob_my-db".to_owned()), "{names:?}");
        assert!(names.contains(&"Stock-Cap.v2".to_owned()), "{names:?}");
        let warnings = read.plan["warnings"].to_string();
        assert!(!warnings.contains("bob_ShopDB"), "{warnings}");
        assert!(!warnings.contains("my-db"), "{warnings}");
        assert!(!warnings.contains("Stock"), "{warnings}");
        assert!(names.contains(&"wordpress".to_owned()), "{names:?}");
        assert!(!warnings.contains("wordpress"), "{warnings}");
        // MariaDB's own schema name and a name a default MariaDB opens to everyone get the
        // prefix, and the review says which name to use.
        assert!(names.contains(&"bob_sys".to_owned()), "{names:?}");
        assert!(names.contains(&"bob_test_shop".to_owned()), "{names:?}");
        assert!(
            warnings.contains(
                "sys is bob_sys here, since that name cannot be kept here as it is; use the new \
                 name in the site's configuration"
            ),
            "{warnings}"
        );
    }

    #[test]
    fn grants_on_the_source_servers_own_name_and_address_mean_localhost_here() {
        let grants = b"GRANT USAGE ON *.* TO 'bob_ro'@'cp.old.example';\n\
GRANT SELECT ON `bob\\_wp`.* TO 'bob_ro'@'cp.old.example';\n\
GRANT SELECT ON `bob\\_wp`.* TO 'bob_ro'@'192.0.2.5';\n";
        let read = read_archive(
            sample(&[
                Item::File("cpmove-bob/meta/hostname", b"CP.Old.Example\n"),
                Item::File("cpmove-bob/mysql.sql", grants),
            ])
            .as_slice(),
            None,
            Limits::default(),
            None,
            NOW,
        )
        .unwrap();
        let plan = &read.plan;
        let ro = plan["dbUsers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["sourceName"] == "bob_ro")
            .unwrap();
        assert_eq!(ro["hosts"], json!(["localhost"]), "{ro}");
        let warnings = plan["warnings"].to_string();
        assert!(
            !warnings.contains("cp.old.example") && !warnings.contains("192.0.2.5"),
            "{warnings}"
        );
    }

    #[test]
    fn a_domains_dkim_key_moves_outside_the_plan_and_others_are_named_for_a_new_key() {
        let pem: &[u8] =
            b"-----BEGIN RSA PRIVATE KEY-----\nMIIEtest\n-----END RSA PRIVATE KEY-----\n";
        let read = read_archive(
            sample(&[
                Item::File("cpmove-bob/domainkeys/private/bob.example", pem),
                Item::File("cpmove-bob/domainkeys/private/other.example", pem),
                Item::File(
                    "cpmove-bob/domainkeys/public/bob.example",
                    b"-----BEGIN PUBLIC KEY-----\n",
                ),
            ])
            .as_slice(),
            None,
            Limits::default(),
            None,
            NOW,
        )
        .unwrap();
        assert_eq!(read.dkim.keys().collect::<Vec<_>>(), ["bob.example"]);
        assert_eq!(read.plan["dkimKept"], json!(["bob.example"]));
        assert!(!read.plan.to_string().contains("PRIVATE KEY"));
        let warnings = read.plan["warnings"].to_string();
        assert!(
            !warnings.contains("bob.example get a new DKIM key"),
            "{warnings}"
        );
    }

    #[test]
    fn a_dkim_key_too_short_to_sign_with_is_named_and_not_kept() {
        let short = std::process::Command::new(crate::ssl_store::OPENSSL)
            .args(["genpkey", "-algorithm", "RSA", "-pkeyopt"])
            .arg("rsa_keygen_bits:1024")
            .output();
        let Ok(short) = short else {
            return xpanel_core::testing::skip("openssl is not installed");
        };
        let key = Item::File("cpmove-bob/domainkeys/private/bob.example", &short.stdout);
        let read = read_archive(
            sample(&[key]).as_slice(),
            None,
            Limits::default(),
            None,
            NOW,
        )
        .unwrap();
        assert!(read.dkim.is_empty());
        assert_eq!(read.plan["dkimKept"], json!([]));
        let named: Vec<&str> = (read.plan["warnings"].as_array().unwrap().iter())
            .filter(|w| w["code"] == "dkim-keys-not-imported")
            .map(|w| w["message"].as_str().unwrap())
            .filter(|said| said.contains("bob.example"))
            .collect();
        assert_eq!(
            named,
            [
                "the old DKIM key of bob.example is shorter than 2048 bits and does not move; mail is signed with a new key, so publish its DKIM TXT record"
            ]
        );
    }

    #[test]
    fn a_fetched_archive_reads_its_home_from_the_second_gzip_part() {
        let mut both = archive(&[
            Item::Dir("cpmove-bob"),
            Item::File("cpmove-bob/cp/bob", CP),
            Item::File("cpmove-bob/userdata/main", MAIN),
            Item::File("cpmove-bob/userdata/bob.example", UD),
            Item::Dir("cpmove-bob/homedir"),
        ]);
        both.extend(archive(&[
            Item::Dir("cpmove-bob/homedir"),
            Item::File("cpmove-bob/homedir/public_html/index.php", b"<?php echo 1;"),
            Item::Symlink("cpmove-bob/homedir/www", "public_html"),
        ]));
        let read = read_archive(both.as_slice(), None, Limits::default(), None, NOW).unwrap();
        assert_eq!(read.plan["account"]["primaryDomain"], "bob.example");
        assert_eq!(
            read.plan["home"]["files"],
            json!(1),
            "{}",
            read.plan["home"]
        );
    }

    /// An uncompressed tar, as pkgacct packs the home inside its archive.
    fn plain_tar(items: &[Item<'_>]) -> Vec<u8> {
        let mut gz = flate2::read::GzDecoder::new(std::io::Cursor::new(archive(items)));
        let mut out = Vec::new();
        gz.read_to_end(&mut out).unwrap();
        out
    }

    #[test]
    fn a_dump_is_scanned_for_definers_and_newer_collations_outside_its_rows() {
        let scan = |dump: &[u8], step: usize| {
            let mut s = DumpScan::default();
            dump.chunks(step).for_each(|c| s.feed(c));
            s.feed(b"\n");
            (s.definers, s.collations)
        };
        let rows =
            b"INSERT INTO t VALUES ('DEFINER=`a`@`b` utf8mb4_0900_ai_ci');\n(1,'DEFINER=x@y');\n";
        let mut long_row = b"INSERT INTO t VALUES ('".to_vec();
        long_row.extend(vec![b'x'; DumpScan::LINE_MAX + 10]);
        long_row.extend(b" DEFINER=`a`@`b`');\n");
        for step in [1, 7, 4096] {
            assert_eq!(scan(rows, step), (false, false));
            assert_eq!(scan(&long_row, step), (false, false));
            assert_eq!(
                scan(
                    b"/*!50013 DEFINER=`root`@`localhost` SQL SECURITY DEFINER */",
                    step
                ),
                (true, false)
            );
            assert_eq!(
                scan(
                    b"x\n) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_uca1400_ai_ci;\n",
                    step
                ),
                (false, true)
            );
            let mut after = long_row.clone();
            after.extend(b"CREATE DEFINER=`a`@`b` PROCEDURE p() SELECT 1;\n");
            assert_eq!(scan(&after, step), (true, false));
        }
    }

    #[test]
    fn a_dump_tells_whether_its_source_dumped_routines_and_events() {
        let scan = |dump: &[u8]| {
            let mut s = DumpScan::default();
            s.feed(dump);
            s.feed(b"\n");
            (s.header, s.routines, s.events)
        };
        let head = "/*M!999999\\- enable the sandbox mode */ \n-- MariaDB dump 10.19  Distrib 10.11.14-MariaDB\n";
        let routines = "--\n-- Dumping routines for database 'shop'\n--\n";
        let events = "--\n-- Dumping events for database 'shop'\n--\n";
        // CyberPanel's backup, Plesk's backup, a full dump, and one made without comments.
        assert_eq!(scan(head.as_bytes()), (true, false, false));
        assert_eq!(
            scan(format!("{head}{routines}").as_bytes()),
            (true, true, false)
        );
        assert_eq!(
            scan(format!("-- MySQL dump 10.13\n{events}{routines}").as_bytes()),
            (true, true, true)
        );
        assert_eq!(scan(b"CREATE TABLE t (id int);\n"), (false, false, false));
    }

    #[test]
    fn a_routine_the_source_s_login_may_not_read_is_named() {
        // The two parts of such a dump: its routines first, then the rest without its events.
        let dump = "-- MariaDB dump 10.19\n--\n-- Dumping routines for database 'shop'\n--\n\n-- insufficient privileges to SHOW CREATE FUNCTION `f1`\n-- does less have permissions on mysql.proc?\n\n\n-- insufficient privileges to SHOW CREATE PROCEDURE `p1`\n-- Dump completed\n-- MariaDB dump 10.19\nCREATE TABLE `t` (\n  `s` int\n);\n-- Dump completed\n";
        let archive = archive(&[
            Item::Dir("cpmove-bob"),
            Item::File("cpmove-bob/cp/bob", CP),
            Item::File("cpmove-bob/mysql/bob_shop.sql", dump.as_bytes()),
        ]);
        let read = read_archive(archive.as_slice(), None, Limits::default(), None, NOW).unwrap();
        let said: Vec<&str> = read.plan["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|w| w["code"] == "database-objects-not-dumped")
            .filter_map(|w| w["message"].as_str())
            .collect();
        assert_eq!(
            said,
            [
                "bob_shop: the source's login may not read 2 of its functions and procedures: FUNCTION f1, PROCEDURE p1; create them again here",
                "bob_shop: the source dumped it without its events; if it had any, create them again here",
            ]
        );
    }

    #[test]
    fn a_dump_that_lost_its_4_byte_characters_is_named() {
        let warned = |names: &str, charset: &str| {
            let dump = format!(
                "-- MySQL dump 10.13  Distrib 5.7.44\n/*!40101 SET NAMES {names} */;\nCREATE TABLE `t` (\n  `s` varchar(9)\n) ENGINE=InnoDB DEFAULT CHARSET={charset};\nINSERT INTO `t` VALUES ('DEFAULT CHARSET=utf8mb4');\n"
            );
            let archive = archive(&[
                Item::Dir("cpmove-bob"),
                Item::File("cpmove-bob/cp/bob", CP),
                Item::File("cpmove-bob/mysql/bob_shop.sql", dump.as_bytes()),
            ]);
            let read =
                read_archive(archive.as_slice(), None, Limits::default(), None, NOW).unwrap();
            codes(&read.plan).iter().any(|c| c == "database-characters")
        };
        assert!(warned("utf8", "utf8mb4"));
        assert!(warned("utf8mb3", "utf8mb4 COLLATE=utf8mb4_unicode_ci"));
        // The client kept them, or the tables hold none.
        assert!(!warned("utf8mb4", "utf8mb4"));
        assert!(!warned("utf8", "utf8mb3"));
        assert!(!warned("utf8", "latin1"));
    }

    #[test]
    fn a_dump_that_creates_an_event_is_told_apart() {
        let scheduled = |dump: &[u8]| {
            let mut s = DumpScan::default();
            s.feed(dump);
            s.feed(b"\n");
            s.scheduled
        };
        // mysqldump's form, with and without a definer it could cover, and a hand-written one.
        assert!(scheduled(b"DELIMITER ;;\n/*!50106 CREATE*/ /*!50117 DEFINER=`shop`@`localhost`*/ /*!50106 EVENT `e_purge` ON SCHEDULE EVERY 1 DAY STARTS '2026-12-01 00:00:00' ON COMPLETION NOT PRESERVE ENABLE DO DELETE FROM audit */ ;;\n"));
        assert!(scheduled(b"/*!50106 CREATE DEFINER=`x`@`%` EVENT `e` ON SCHEDULE AT CURRENT_TIMESTAMP DO SELECT 1 */ ;;\n"));
        assert!(scheduled(
            b"CREATE EVENT e ON SCHEDULE EVERY 1 HOUR DO DELETE FROM t;\n"
        ));
        // The empty section of a database without events, and an event's words in a row.
        assert!(!scheduled(
            b"--\n-- Dumping events for database 'shop'\n--\n"
        ));
        assert!(!scheduled(
            b"INSERT INTO notes VALUES ('CREATE EVENT e ON SCHEDULE EVERY 1 DAY');\n"
        ));
    }

    #[test]
    fn a_home_packed_as_its_own_tar_is_read_as_the_account_home() {
        let home = plain_tar(&[
            Item::Dir("./"),
            Item::File("./public_html/index.php", b"<?php echo 1;"),
            Item::File(
                "./etc/bob.example/passwd",
                b"info:x:1:1::/home/bob/mail/bob.example/info:/home/bob\n",
            ),
            Item::File("./mail/bob.example/info/cur/1", b"Subject: hi\n"),
            Item::Symlink("./www", "public_html"),
            Item::Symlink("./out", "../../etc/passwd"),
            // A file of this name inside the home is the account's own file.
            Item::File("./homedir.tar", b"mine"),
        ]);
        let packed = archive(&[
            Item::Dir("cpmove-bob"),
            Item::File("cpmove-bob/cp/bob", CP),
            Item::File("cpmove-bob/userdata/main", MAIN),
            Item::File("cpmove-bob/userdata/bob.example", UD),
            Item::File("cpmove-bob/homedir.tar", &home),
            Item::File("cpmove-bob/homedir_paths", b"/home/bob\n"),
        ]);
        let read = read_archive(packed.as_slice(), None, Limits::default(), None, NOW).unwrap();
        let inline = read_archive(
            archive(&[
                Item::Dir("cpmove-bob"),
                Item::File("cpmove-bob/cp/bob", CP),
                Item::File("cpmove-bob/userdata/main", MAIN),
                Item::File("cpmove-bob/userdata/bob.example", UD),
                Item::File("cpmove-bob/homedir/public_html/index.php", b"<?php echo 1;"),
                Item::File(
                    "cpmove-bob/homedir/etc/bob.example/passwd",
                    b"info:x:1:1::/home/bob/mail/bob.example/info:/home/bob\n",
                ),
                Item::File(
                    "cpmove-bob/homedir/mail/bob.example/info/cur/1",
                    b"Subject: hi\n",
                ),
                Item::Symlink("cpmove-bob/homedir/www", "public_html"),
                Item::Symlink("cpmove-bob/homedir/out", "../../etc/passwd"),
                Item::File("cpmove-bob/homedir/homedir.tar", b"mine"),
                Item::File("cpmove-bob/homedir_paths", b"/home/bob\n"),
            ])
            .as_slice(),
            None,
            Limits::default(),
            None,
            NOW,
        )
        .unwrap();
        // The same account, whichever way its home was packed.
        assert_eq!(
            read.plan["home"], inline.plan["home"],
            "{}",
            read.plan["home"]
        );
        assert_eq!(read.plan["mailboxes"], inline.plan["mailboxes"]);
        assert_eq!(read.plan["warnings"], inline.plan["warnings"]);
        assert!(read.plan["home"]["files"].as_u64().unwrap() >= 2);
        assert!(codes(&read.plan).iter().any(|c| c == "symlink-escape"));
        assert!(
            !codes(&read.plan)
                .iter()
                .any(|c| c == "split-home-unsupported")
        );

        // A name that climbs out of the packed home refuses the whole archive.
        let climbing = plain_tar(&[Item::RawName("../../etc/cron.d/x")]);
        let refused = read_archive(
            archive(&[
                Item::File("cpmove-bob/cp/bob", CP),
                Item::File("cpmove-bob/homedir.tar", &climbing),
            ])
            .as_slice(),
            None,
            Limits::default(),
            None,
            NOW,
        )
        .unwrap_err();
        assert!(
            refused.message.contains("outside the archive"),
            "{}",
            refused.message
        );
        // The limits count the files of the home, not the tar that carries them twice.
        let limit = Limits {
            max_entries: 1000,
            max_total_bytes: 1024,
        };
        assert!(home.len() > 1024);
        read_archive(packed.as_slice(), None, limit, None, NOW).unwrap();
    }

    #[test]
    fn database_user_hashes_move_and_cpanel_internals_stay_quiet() {
        // cPanel stores each hash hex-encoded per host; localhost is read first.
        let local = hex::encode(format!("*{}", "ab12".repeat(10)));
        let remote = hex::encode(format!("*{}", "CD34".repeat(10)));
        let auth = format!(
            r#"{{"bob_wpuser":{{"192.0.2.9":{{"pass_hash":"{remote}","auth_plugin":"mysql_native_password"}},"localhost":{{"pass_hash":"{local}","auth_plugin":"mysql_native_password"}}}},"bob_any":{{"localhost":{{"pass_hash":"$A$005$x","auth_plugin":"caching_sha2_password"}}}}}}"#
        );
        let read = read_archive(
            sample(&[
                Item::File("cpmove-bob/mysql.sql-auth.json", auth.as_bytes()),
                Item::File("cpmove-bob/userdata/cache.json", b"[1]"),
                Item::File("cpmove-bob/userdata/applications.json", b"{}"),
                Item::File("cpmove-bob/userdata/ruby-on-rails-rewrites.db", b"--- []\n"),
                Item::File("cpmove-bob/bandwidth_db.json", b"{}"),
                Item::File("cpmove-bob/has_sslstorage", b"1"),
                Item::Dir("cpmove-bob/psql"),
                Item::Dir("cpmove-bob/homedir/.cagefs"),
                Item::Symlink(
                    "cpmove-bob/homedir/.cagefs/tmp/mysql.sock",
                    "/var/lib/mysql/mysql.sock",
                ),
                Item::Symlink(
                    "cpmove-bob/homedir/access-logs",
                    "/usr/local/apache/domlogs/bob",
                ),
            ])
            .as_slice(),
            None,
            Limits::default(),
            None,
            NOW,
        )
        .unwrap();
        let plan = &read.plan;
        let user = |name: &str| {
            plan["dbUsers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|u| u["sourceName"] == name)
                .unwrap()
                .clone()
        };
        let wp = user("bob_wpuser");
        assert_eq!(wp["authString"], json!(format!("*{}", "AB12".repeat(10))));
        assert_eq!(wp["passwordResetRequired"], json!(false));
        // Only a mysql_native_password hash moves; another plugin's user gets a new password.
        let hashes = db_user_hashes(&auth);
        assert_eq!(hashes.len(), 1, "{hashes:?}");
        assert!(db_user_hashes("not json").is_empty());
        let codes = codes(plan);
        for quiet in [
            "userdata-unreadable",
            "unsupported-item",
            "postgresql-unsupported",
            "symlink-escape",
        ] {
            assert!(!codes.iter().any(|c| c == quiet), "{quiet} in {codes:?}");
        }
        assert_eq!(codes.iter().filter(|c| *c == "cagefs-internal").count(), 1);
        assert_eq!(
            codes.iter().filter(|c| *c == "access-logs-skipped").count(),
            1
        );
    }

    #[test]
    fn reads_a_cpmove_archive_into_a_plan() {
        let read = read_archive(
            sample(&[]).as_slice(),
            Some("bobby"),
            Limits::default(),
            None,
            NOW,
        )
        .unwrap();
        let plan = &read.plan;
        assert_eq!(plan["format"], "cpmove");
        assert_eq!(plan["sourceUsername"], "bob");
        assert_eq!(plan["account"]["username"], "bobby");
        assert_eq!(plan["account"]["primaryDomain"], "bob.example");
        assert_eq!(plan["account"]["contactEmail"], "owner@bob.example");
        assert_eq!(plan["account"]["sourcePlan"], "basic");
        assert_eq!(plan["account"]["sourceIps"], json!(["192.0.2.5"]));
        assert_eq!(plan["account"]["bandwidthMbMonth"], 1024);
        assert_eq!(
            plan["account"]["caps"],
            json!({ "databases": 5, "mailboxes": "unlimited" })
        );
        let domains: Vec<(String, String, String)> = plan["domains"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| {
                (
                    d["name"].as_str().unwrap().into(),
                    d["kind"].as_str().unwrap().into(),
                    d["docRoot"].as_str().unwrap().into(),
                )
            })
            .collect();
        assert_eq!(
            domains,
            vec![
                ("bob.example".into(), "primary".into(), "public_html".into()),
                ("shop.example".into(), "addon".into(), "shop.example".into()),
                ("bob.net".into(), "alias".into(), "public_html".into()),
                (
                    "blog.bob.example".into(),
                    "subdomain".into(),
                    "blog.bob.example".into()
                ),
            ]
        );
        assert_eq!(plan["domains"][0]["phpVersion"], "8.2");
        assert_eq!(plan["domains"][0]["wildcard"], true);
        assert_eq!(plan["domains"][0]["forceHttps"], true);
        assert_eq!(plan["domains"][1]["forceHttps"], false);
        assert_eq!(
            plan["domains"][0]["serverAliases"],
            json!(["www.bob.example", "mail.bob.example"])
        );
        // The site's own configuration names them, so another account name changes neither.
        assert_eq!(plan["databases"][0]["name"], "bob_wp");
        assert_eq!(plan["databases"][0]["sourceName"], "bob_wp");
        let users = plan["dbUsers"].as_array().unwrap();
        assert_eq!(users.len(), 1);
        assert_eq!(users[0]["name"], "bob_wpuser");
        assert_eq!(users[0]["hosts"], json!(["localhost", "192.0.2.9"]));
        assert_eq!(users[0]["grants"][0]["database"], "bob_wp");
        assert_eq!(plan["remoteDbHosts"], json!(["192.0.2.9"]));
        assert_eq!(
            plan["mailboxes"],
            json!([{ "address": "info@bob.example", "quotaMb": 50, "maildir": "mail/bob.example/info", "hasMaildir": true, "passwordResetRequired": true }])
        );
        assert!(
            plan["warnings"]
                .to_string()
                .contains("set a new one for each: info@bob.example")
        );
        assert_eq!(
            plan["cronJobs"],
            json!([
                { "schedule": "*/5 * * * *", "command": r#"export PATH='/home/bobby/bin':"$PATH"; php /home/bobby/public_html/cron.php"# },
                { "schedule": "@daily", "command": r#"export APP_ENV='it'\''s live'; export PATH='/home/bobby/bin':"$PATH"; php /home/bobby/public_html/day.php"# },
            ])
        );
        assert_eq!(plan["cronMailto"], json!(["x@bob.example"]));
        assert_eq!(
            plan["leechProtection"],
            json!([{ "path": "public_html/members", "maxLogins": 4, "redirectUrl": "https://bob.example/stop", "alertEmail": "alerts@bob.example", "disableUsers": true }])
        );
        let c = codes(plan);
        for expected in [
            "credentials-file-skipped",
            "password-not-kept",
            "grant-dropped",
            "grant-unparsed",
            "cron-variable-skipped",
            "cron-line-skipped",
            "cron-paused",
            "mailbox-skipped",
            "remote-mysql-hosts-imported",
        ] {
            assert!(c.iter().any(|x| x == expected), "{expected} in {c:?}");
        }
        assert!(read.unmapped.iter().any(|u| u["code"] == "remote-mysql-hosts-imported"
            && u["message"]
                == "every database user of this account could sign in from these addresses at the source, and Remote database access lets all of them in from there: 192.0.2.9"));
        assert!(
            read.unmapped
                .iter()
                .any(|u| u["tag"] == "paused" && u["code"] == "cron-paused")
        );
        assert!(read.unmapped.iter().any(|u| u["tag"] == "reset"));
    }

    #[test]
    fn an_expired_certificate_is_carried_only_for_a_domain_no_newer_one_names() {
        let mut s = ReadState::default();
        for (file, names, days) in [
            ("old", vec!["bob.example", "shop.example"], 1),
            ("new", vec!["bob.example", "shop.example"], 30),
            ("shop", vec!["shop.example"], 1),
            // It signed itself, so the server's own names in it are nobody's.
            (
                "blog",
                vec!["*.blog.example", "blog.example", "localhost"],
                1,
            ),
            // One in cPanel's store that no site is served with.
            ("sslcerts/kept", vec!["kept.example"], 1),
        ] {
            let (key, cert) = crate::ssl_store::test_pair_for(&names, days);
            s.certs.insert(format!("{file}.crt"), cert);
            s.keys.insert(format!("{file}.key"), key);
        }
        // The store keeps a copy of a served one too.
        s.certs
            .insert("sslcerts/blog.crt".to_owned(), s.certs["blog.crt"].clone());
        s.keys
            .insert("sslcerts/blog.key".to_owned(), s.keys["blog.key"].clone());
        let names = [
            "bob.example",
            "shop.example",
            "blog.example",
            "kept.example",
        ];
        let domains = names.map(|name| PlanDomain {
            name: name.to_owned(),
            kind: "addon",
            parent: None,
            doc_root: "public_html".to_owned(),
            server_aliases: Vec::new(),
            php_version: None,
            wildcard: false,
            wildcard_doc_root: None,
            redirect: None,
            suspended: false,
            force_https: false,
            without_site: false,
            doc_root_slash: false,
        });
        let in_ten_days = (time::OffsetDateTime::now_utc() + time::Duration::days(10))
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();
        let (kept, left) = select_certificates(&mut s, &domains, &in_ten_days);
        for (file, sites) in [
            ("old.crt", "bob.example, shop.example"),
            ("blog.crt", "blog.example"),
            ("sslcerts/kept.crt", "kept.example"),
        ] {
            let warning = s
                .warnings
                .iter()
                .find(|notice| notice["code"] == "ssl-cert-expired" && notice["path"] == file)
                .expect("the warning identifies its source file");
            assert_eq!(
                warning["message"],
                format!(
                    "The certificate for {sites} has expired. AutoSSL will issue a new certificate."
                )
            );
        }
        assert!(
            !s.warnings
                .iter()
                .any(|w| w["code"] == "ssl-cert-expired" && w["path"] == "new.crt")
        );
        let mut kept: Vec<_> = kept.iter().filter_map(|c| c.domain.as_deref()).collect();
        kept.sort_unstable();
        assert_eq!(kept, ["blog.example", "bob.example"]);
        let mut left: Vec<_> = left.iter().filter_map(|r| r["domain"].as_str()).collect();
        left.sort_unstable();
        left.dedup();
        assert_eq!(left, ["bob.example", "kept.example", "shop.example"]);
    }

    /// One of WHM's own backups, written without compression, as cPanel 11.138 lays it out.
    #[test]
    fn a_whm_backup_brings_its_installed_certificate_public_address_and_home_paths() {
        use formats::tests::{Item as Entry, tar_of};
        let (key, cert) =
            crate::ssl_store::test_pair(&["bob.example", "www.bob.example", "mail.bob.example"]);
        let (installed, repeated) = (format!("{key}{cert}"), format!("{key}{cert}{cert}"));
        let htaccess = b"AuthUserFile \"/home/bob/.htpasswds/public_html/private/passwd\"\nErrorDocument 404 /home/bob2/x\n";
        let meta = [
            Entry::File("bob/cp/bob", CP),
            Entry::File("bob/apache_tls/bob.example", installed.as_bytes()),
            Entry::File("bob/apache_tls/shop.example", repeated.as_bytes()),
            Entry::File("bob/ips/related_ips", b"0000:0000:0000:0000:0000:ffff:cb00:7109\n"),
            Entry::File(
                "bob/va/bob.example",
                b"info@bob.example: \"|/usr/local/cpanel/bin/autorespond info@bob.example /home/bob/.autorespond\"\n",
            ),
        ];
        // Written in windows-1256, on the third disk of the source.
        let settings = b"<?php $dir = '/home3/bob/shop'; $own = '/home/bob'; // \xe3\xca\xcc\xd1\n";
        let home = [
            Entry::File("bob/homedir/public_html/private/.htaccess", htaccess),
            Entry::File(
                "bob/homedir/tmp/awstats/bob.conf",
                b"DirData=/home/bob/tmp\n",
            ),
            Entry::File("bob/homedir/public_html/config.php", settings),
            Entry::File("bob/homedir/public_html/logo.gif", b"GIF\0/home/bob"),
            Entry::File(
                "bob/homedir/public_html/cache.txt",
                b"s:15:\"/home/bob/cache\";",
            ),
            Entry::File(
                "bob/homedir/public_html/dump.sql",
                b"('s:15:\\\"/home/bob/cache\\\";')",
            ),
        ];
        let data = tar_of(&meta.iter().chain(&home).cloned().collect::<Vec<_>>());
        assert_eq!(
            formats::tests::plan_of(&data).unwrap().plan["format"],
            "account"
        );

        let plan = read_archive(data.as_slice(), None, Limits::default(), None, &now_iso())
            .unwrap()
            .plan;
        assert_eq!(plan["sourceUsername"], "bob");
        assert_eq!(
            plan["account"]["sourceIps"],
            json!(["192.0.2.5", "203.0.113.9"])
        );
        let certificates = plan["certificates"].as_array().unwrap();
        assert_eq!(certificates.len(), 1, "{certificates:?}");
        assert_eq!(
            (&certificates[0]["domain"], &certificates[0]["hasKey"]),
            (&json!("bob.example"), &json!(true))
        );
        let c = codes(&plan);
        for code in ["ssl-cert-unusable", "autoresponder-not-imported"] {
            assert!(c.iter().any(|x| x == code), "{code} in {c:?}");
        }
        // The copy the store refuses is the mapping report's row.
        let left = &plan["certificatesLeft"];
        assert_eq!(left.as_array().unwrap().len(), 1, "{left}");
        assert_eq!(left[0]["domain"], "bob.example");
        assert!(
            left[0]["reason"]
                .as_str()
                .unwrap()
                .starts_with("ssl-cert-unusable: ")
        );
        let later = read_archive(
            data.as_slice(),
            None,
            Limits::default(),
            None,
            "2099-01-01T00:00:00.000Z",
        )
        .unwrap()
        .plan;
        // Once expired it is still the site's certificate, and the review says so.
        assert_eq!(later["certificates"], plan["certificates"]);
        assert_eq!(later["certificatesLeft"], plan["certificatesLeft"]);
        assert!(codes(&later).iter().any(|c| c == "ssl-cert-expired"));
        for code in [
            "forwarder-unsafe",
            "home-missing",
            "htaccess-home-path",
            "unsupported-item",
        ] {
            assert!(!c.iter().any(|x| x == code), "{code} in {c:?}");
        }

        // Under a new name the folder's password file is found again.
        let (plan, staged, _) = staged_home(&data, &[], false).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&staged["public_html/private/.htaccess"]),
            "AuthUserFile \"/home/bobby/.htpasswds/public_html/private/passwd\"\nErrorDocument 404 /home/bob2/x\n"
        );
        assert!(codes(&plan).iter().any(|x| x == "htaccess-home-path"));
        assert_eq!(
            staged["public_html/config.php"],
            b"<?php $dir = '/home/bobby/shop'; $own = '/home/bobby'; // \xe3\xca\xcc\xd1\n"
        );
        assert_eq!(staged["public_html/logo.gif"], b"GIF\0/home/bob");
        assert_eq!(
            staged["public_html/cache.txt"],
            b"s:17:\"/home/bobby/cache\";"
        );
        assert_eq!(
            staged["public_html/dump.sql"],
            b"('s:15:\\\"/home/bob/cache\\\";')"
        );
        for (code, files) in [
            (
                "home-path-in-files",
                "public_html/config.php, public_html/cache.txt",
            ),
            ("home-path-left", "public_html/dump.sql"),
        ] {
            let mut notes = plan["warnings"].as_array().unwrap().iter();
            let note = notes.find(|w| w["code"] == code).unwrap();
            let message = note["message"].as_str().unwrap();
            assert!(message.ends_with(&format!(": {files}")), "{message}");
        }

        let without_home =
            read_archive(tar_of(&meta).as_slice(), None, Limits::default(), None, NOW);
        assert!(
            codes(&without_home.unwrap().plan)
                .iter()
                .any(|x| x == "home-missing")
        );
    }

    type StagedHome = (Value, BTreeMap<String, Vec<u8>>, Option<String>);

    fn staged_home(data: &[u8], choices: &[Value], delta: bool) -> Result<StagedHome> {
        staged_with_inbox(data, choices, delta, None)
    }

    #[test]
    fn a_site_takes_the_lines_of_the_old_web_server_and_the_php_of_its_htaccess() {
        let main = b"---\naddon_domains:\n  shop.example: shop.bob.example\n  old.example: old.bob.example\nmain_domain: bob.example\nparked_domains: []\nsub_domains:\n  - shop.bob.example\n  - old.bob.example\n";
        let site = |folder: &str, version: &str| {
            format!(
                "---\ndocumentroot: /home/bob/{folder}\nhomedir: /home/bob\nphpversion: {version}\n"
            )
        };
        let (own, shop, old) = (
            site("public_html", "ea-php82"),
            site("shop", "ea-php82"),
            site("old", "ea-php82"),
        );
        let block = |package: &str| {
            format!(
                "<IfModule mime_module>\n  AddHandler application/x-httpd-{package} .php .phtml\n</IfModule>\n"
            )
        };
        let (of_shop, of_blog) = (block("alt-php74"), block("ea-php81"));
        let data = archive(&[
            Item::Dir("cpmove-bob"),
            Item::File("cpmove-bob/cp/bob", CP),
            Item::File("cpmove-bob/userdata/main", main),
            Item::File("cpmove-bob/userdata/bob.example", own.as_bytes()),
            Item::File("cpmove-bob/userdata/shop.bob.example", shop.as_bytes()),
            Item::File("cpmove-bob/userdata/old.bob.example", old.as_bytes()),
            Item::File(
                "cpmove-bob/userdata/old.bob.example.php-fpm.yaml",
                b"---\n_is_present: 1\n",
            ),
            Item::Dir("cpmove-bob/homedir"),
            Item::Dir("cpmove-bob/homedir/public_html"),
            Item::File("cpmove-bob/homedir/shop/.htaccess", of_shop.as_bytes()),
            Item::File("cpmove-bob/homedir/shop/blog/.htaccess", of_blog.as_bytes()),
            Item::File(
                "cpmove-bob/homedir/shop/uploads/.htaccess",
                b"RemoveHandler .php .phtml\n",
            ),
            Item::File(
                "cpmove-bob/homedir/old/.htaccess",
                b"AddHandler application/x-httpd-ea-php56 .php .html\n",
            ),
            Item::File(
                "cpmove-bob/homedir/old/files/.htaccess",
                b"RemoveHandler .php\n",
            ),
        ]);
        let mut read = read_archive(data.as_slice(), None, Limits::default(), None, NOW).unwrap();
        source_php::settle(&mut read, &Value::Null);
        let file = |path: &str, text: &str| json!({ "path": format!("{}/{path}", crate::cpanel_fetch::WEB_USERDATA_DIR), "text": text });
        let lines = "Header set X-Shop lab\nphp_value memory_limit 300M\nLoadFile /x.so\n";
        let files = json!([
            file("std/2_4/bob/shop.bob.example/own.conf", lines),
            file("ssl/2_4/bob/shop.bob.example/own.conf", lines),
            file("ssl/2_4/bob/bob.example/own.conf", "RewriteEngine On\nRewriteRule ^/old$ /new [R=301,L]\n"),
            { "path": "/etc/nginx/conf.d/users/bob/bob.example/cache.conf", "text": "expires 1h;" },
        ]);
        host_lines::settle(&mut read, &files);
        let plan = &read.plan;
        assert!(plan["hostLines"].is_null() && plan["phpSource"].is_null());
        // The line of the folder decides, but not under PHP-FPM.
        let versions: Vec<_> = plan["domains"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| (d["name"].clone(), d["phpVersion"].clone()))
            .collect();
        assert_eq!(
            json!(versions),
            json!([
                ["bob.example", "8.2"],
                ["shop.example", "7.4"],
                ["old.example", "8.2"]
            ])
        );
        let said = plan["warnings"].to_string();
        for named in [
            "shop/blog (PHP 8.1, here 7.4)",
            "refuses the PHP files there: shop/uploads\"",
            ".html in old\"",
            "bob.example/cache.conf",
            "loadfile /x.so",
        ] {
            assert!(said.contains(named), "{named} in {said}");
        }

        let site_lines = host_lines::parse(plan["siteLines"].as_array().unwrap()).unwrap();
        let home = staged_with(&data, |sink| {
            sink.site_lines = site_lines;
            Ok(())
        });
        let home = home.unwrap().1;
        let text = |path: &str| String::from_utf8(home[path].clone()).unwrap();
        assert_eq!(
            text("shop/.htaccess"),
            format!(
                "# From the configuration of the old web server\n<IfModule mod_headers.c>\nHeader set X-Shop lab\n</IfModule>\n<IfModule mod_php.c>\nphp_value memory_limit \"300M\"\n</IfModule>\n{of_shop}"
            )
        );
        assert!(text("shop/.user.ini").contains("memory_limit = 300M\n"));
        assert!(text("shop/uploads/.htaccess").ends_with("Require all denied\n</FilesMatch>\n"));
        assert_eq!(text("old/files/.htaccess"), "RemoveHandler .php\n");
        // A site without the file gets one, for the visitors its lines were for.
        let made = text("public_html/.htaccess");
        assert!(made.contains("RewriteCond %{HTTPS} on\n"), "{made}");
        for bad in [
            json!({ "folder": "../x", "lines": "a" }),
            json!({ "folder": "x", "lines": "a\u{0}" }),
        ] {
            assert!(host_lines::parse(&[bad]).is_err());
        }
    }

    fn staged_with_inbox(
        data: &[u8],
        choices: &[Value],
        delta: bool,
        inbox: Option<&str>,
    ) -> Result<StagedHome> {
        staged_with(data, |sink| {
            sink.cleanup = cleanup::Selection::parse(choices, delta)?;
            sink.inbox = inbox.map(inbox::Inbox::fixture);
            Ok(())
        })
    }

    fn staged_with(data: &[u8], set: impl FnOnce(&mut Sink) -> Result<()>) -> Result<StagedHome> {
        use nix::sys::memfd::{MFdFlags, memfd_create};
        use std::io::Seek;
        let mut file =
            std::fs::File::from(memfd_create("import-test", MFdFlags::MFD_CLOEXEC).unwrap());
        let sql = crate::test_dir::TestDir::new("xpanel-import-dumps");
        let mut sink = Sink::new(file.try_clone().unwrap(), sql.to_path_buf());
        set(&mut sink)?;
        let read = read_archive(data, Some("bobby"), Limits::default(), Some(&mut sink), NOW)?;
        sink.verify_inbox(&read.plan)?;
        sink.finish_cleanup(&read.plan)?;
        let trash = sink.trash.take();
        sink.finish()?;
        file.rewind().unwrap();
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
        let mut home = BTreeMap::new();
        for entry in tar.entries().unwrap() {
            let mut entry = entry.unwrap();
            let name = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
            let folder = entry.header().entry_type() == EntryType::Directory;
            assert_eq!(folder, name.ends_with('/'), "{name}");
            let name = name.trim_end_matches('/').to_owned();
            let mut bytes = vec![];
            entry.read_to_end(&mut bytes).unwrap();
            assert!(home.insert(name, bytes).is_none());
        }
        Ok((read.plan, home, trash))
    }

    #[test]
    fn main_inbox_is_served_on_the_original_address_even_when_the_account_is_renamed() {
        let data = archive(&[
            Item::File("cpmove-bob/cp/bob", CP),
            Item::File("cpmove-bob/homedir/mail/cur/17:2,RS", b"read"),
            Item::File("cpmove-bob/homedir/mail/new/88", b"new"),
            Item::File("cpmove-bob/homedir/mail/.Sent/cur/90:2,S", b"sent"),
            Item::File("cpmove-bob/homedir/mail/dovecot.index", b"metadata"),
            Item::File(
                "cpmove-bob/homedir/mail/subscriptions",
                "V\t2\n\nSent\nأرشيف\n".as_bytes(),
            ),
            Item::File(
                "cpmove-bob/homedir/mail/dovecot-keywords",
                b"0 $Forwarded\n",
            ),
            Item::File(
                "cpmove-bob/homedir/mail/.Sent/dovecot-keywords",
                b"0 $Label1\n",
            ),
            Item::File("cpmove-bob/shadow", b"$6$saltsalt$aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            Item::Dir("cpmove-bob/homedir/mail/cur"),
            Item::Dir("cpmove-bob/homedir/mail/tmp"),
            Item::Dir("cpmove-bob/homedir/mail/.Drafts/cur"),
        ]);
        assert!(staged_home(&data, &[], false).is_err());
        let (plan, home, _) =
            staged_with_inbox(&data, &[], false, Some("bob@bob.example")).unwrap();
        assert_eq!(plan["account"]["username"], "bobby");
        let mailbox = &plan["mailboxes"][0];
        assert_eq!(mailbox["address"], "bob@bob.example");
        assert_eq!(mailbox["mainInbox"], true);
        assert_eq!(mailbox["messageCount"], 3);
        assert_eq!(mailbox["mailboxBytes"], 11);
        // The account signed in to this inbox with its own password.
        assert_eq!(mailbox["passwordResetRequired"], false);
        assert_eq!(mailbox["authString"], plan["account"]["authString"]);
        assert!(mailbox["authString"].is_string());
        // Dovecot lists no folder of an inbox that has no `cur`.
        for folder in ["cur", "tmp", ".Drafts/cur"] {
            assert!(
                home.keys()
                    .any(|p| p.trim_end_matches('/') == format!("mail/bob.example/bob/{folder}")),
                "{folder}"
            );
        }
        for (folder, flags, data) in [
            ("cur", ":2,RS", "read"),
            ("new", "", "new"),
            (".Sent/cur", ":2,S", "sent"),
        ] {
            assert!(home.iter().any(|(path, bytes)| {
                path.starts_with(&format!("mail/bob.example/bob/{folder}/"))
                    && path.ends_with(flags)
                    && bytes == data.as_bytes()
            }));
        }
        assert!(!home.contains_key("mail/cur/17:2,RS"));
        assert!(!home.contains_key("mail/bob.example/bob/dovecot.index"));
        // The folders it subscribes and the names of its keywords move with the messages.
        for (path, data) in [
            ("subscriptions", "V\t2\n\nSent\n&BiMGMQY0BkoGQQ-\n"),
            ("dovecot-keywords", "0 $Forwarded\n"),
            (".Sent/dovecot-keywords", "0 $Label1\n"),
        ] {
            assert_eq!(
                home[&format!("mail/bob.example/bob/{path}")],
                data.as_bytes()
            );
            assert!(!home.contains_key(&format!("mail/{path}")));
        }
    }

    #[test]
    fn an_mdbox_store_goes_to_its_own_folder_for_dovecot_to_read() {
        let data = archive(&[
            Item::File("cpmove-bob/cp/bob", CP),
            Item::File(
                "cpmove-bob/homedir/etc/bob.example/passwd",
                b"info:x:1:1::/home/bob/mail/bob.example/info:/home/bob\n",
            ),
            Item::File(
                "cpmove-bob/homedir/mail/bob.example/info/storage/m.1",
                b"mail",
            ),
            Item::File(
                "cpmove-bob/homedir/mail/bob.example/info/mailboxes/INBOX/dbox-Mails/dovecot.index.log",
                b"log",
            ),
            Item::File("cpmove-bob/homedir/mail/storage/m.1", b"own mail"),
        ]);
        let (plan, home, _) =
            staged_with_inbox(&data, &[], false, Some("bob@bob.example")).unwrap();
        assert_eq!(home[".mail-stores/bob.example/info/storage/m.1"], b"mail");
        assert_eq!(
            home[".mail-stores/bob.example/info/mailboxes/INBOX/dbox-Mails/dovecot.index.log"],
            b"log"
        );
        assert_eq!(
            home[".mail-stores/bob.example/bob/storage/m.1"],
            b"own mail"
        );
        assert!(!home.keys().any(|p| p.starts_with("mail/")));
        let own = &plan["mailboxes"][1];
        assert_eq!(own["address"], "bob@bob.example");
        assert!(own["messageCount"].is_null());
    }

    #[test]
    fn a_database_the_source_could_not_dump_is_named() {
        let data = sample(&[
            Item::File("cpmove-bob/mysql/bob_wp.create", b"CREATE DATABASE"),
            Item::File("cpmove-bob/mysql/bob_gone.create", b"CREATE DATABASE"),
        ]);
        let read = read_archive(data.as_slice(), None, Limits::default(), None, NOW).unwrap();
        let named: Vec<&str> = read
            .unmapped
            .iter()
            .filter(|n| n["code"] == "database-skipped")
            .filter_map(|n| n["message"].as_str())
            .collect();
        assert_eq!(named, ["bob_gone: the source wrote no dump of it"]);
    }

    #[test]
    fn the_error_pages_of_a_site_are_named_and_no_other_shtml_file_is() {
        let data = sample(&[
            Item::File("cpmove-bob/homedir/public_html/404.shtml", b"lost"),
            Item::File("cpmove-bob/homedir/public_html/503.shtml", b"busy"),
            Item::File("cpmove-bob/homedir/public_html/200.shtml", b"fine"),
            Item::File("cpmove-bob/homedir/public_html/deep/404.shtml", b"page"),
        ]);
        let plan = read_archive(data.as_slice(), None, Limits::default(), None, NOW)
            .unwrap()
            .plan;
        let pages = plan["errorPages"].as_array().unwrap();
        assert!(
            pages.contains(&json!({ "domain": "bob.example", "codes": [404, 503] })),
            "{pages:?}"
        );
        assert!(pages.iter().all(|p| p["codes"] == json!([404, 503])));
    }

    #[test]
    fn a_file_keeps_a_name_that_is_not_utf8_or_holds_a_backslash() {
        use std::os::unix::ffi::OsStrExt;
        let names: [&[u8]; 3] = [
            b"public_html/\xcf\xe5.txt",
            b"public_html/a\\b.txt",
            b"public_html/tab\t.txt",
        ];
        let mut b = tar::Builder::new(GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        let mut put = |name: &[u8], data: &[u8]| {
            let mut h = tar::Header::new_gnu();
            h.set_mode(0o644);
            h.set_size(data.len() as u64);
            b.append_data(&mut h, Path::new(std::ffi::OsStr::from_bytes(name)), data)
                .unwrap();
        };
        put(b"cpmove-bob/cp/bob", CP);
        for name in names {
            put(&[b"cpmove-bob/homedir/", name].concat(), name);
        }
        let data = b.into_inner().unwrap().finish().unwrap();
        use nix::sys::memfd::{MFdFlags, memfd_create};
        use std::io::Seek;
        let mut file =
            std::fs::File::from(memfd_create("import-names", MFdFlags::MFD_CLOEXEC).unwrap());
        let mut sink = Sink::new(file.try_clone().unwrap(), PathBuf::new());
        let read = read_archive(
            data.as_slice(),
            None,
            Limits::default(),
            Some(&mut sink),
            NOW,
        )
        .unwrap();
        sink.finish().unwrap();
        assert_eq!(read.plan["home"]["files"], 3);
        file.rewind().unwrap();
        let mut home = BTreeMap::new();
        for entry in tar::Archive::new(flate2::read::GzDecoder::new(file))
            .entries()
            .unwrap()
        {
            let mut entry = entry.unwrap();
            let mut bytes = vec![];
            entry.read_to_end(&mut bytes).unwrap();
            home.insert(entry.path_bytes().into_owned(), bytes);
        }
        for name in names {
            assert_eq!(home[name], name);
        }
    }

    #[test]
    fn a_forwarder_does_not_become_the_main_mailbox_and_unsafe_routes_are_left_out() {
        let data = archive(&[
            Item::File("cpmove-bob/cp/bob", CP),
            Item::File("cpmove-bob/homedir/mail/new/1", b"private"),
            Item::File(
                "cpmove-bob/va/bob.example",
                b"bob@bob.example: team@bob.example, |command, /tmp/file\n*: :blackhole:\n",
            ),
            Item::File(
                "cpmove-bob/va/foreign.example",
                b"owner@foreign.example: team@bob.example\n",
            ),
        ]);
        let (plan, _, _) =
            staged_with_inbox(&data, &[], false, Some("bob-inbox@bob.example")).unwrap();
        assert_eq!(
            plan["mail"],
            json!([{
                "domain":"bob.example", "defaultAddress":{"kind":"discard"},
                "forwarders":[{"local":"bob","to":["team@bob.example"]}]
            }])
        );
        assert!(codes(&plan).iter().any(|code| code == "forwarder-unsafe"));
    }

    #[test]
    fn main_inbox_does_not_replace_an_existing_mailbox_or_unclaimed_maildir() {
        let data = archive(&[
            Item::File("cpmove-bob/cp/bob", CP),
            Item::File(
                "cpmove-bob/homedir/etc/bob.example/passwd",
                b"bob:x:1:1::/home/bob/mail/bob.example/bob:/home/bob\n",
            ),
            Item::File(
                "cpmove-bob/homedir/mail/bob.example/bob/new/7",
                b"domain mailbox",
            ),
            Item::File(
                "cpmove-bob/homedir/mail/bob.example/bob-inbox/new/7",
                b"unclaimed",
            ),
            Item::File("cpmove-bob/homedir/mail/new/7", b"main"),
        ]);
        assert!(staged_with_inbox(&data, &[], false, Some("bob@bob.example")).is_err());
        let (plan, home, _) =
            staged_with_inbox(&data, &[], false, Some("bob-inbox-2@bob.example")).unwrap();
        assert_eq!(plan["mailboxes"][1]["address"], "bob-inbox-2@bob.example");
        assert_eq!(home["mail/bob.example/bob/new/7"], b"domain mailbox");
        assert_eq!(home["mail/bob.example/bob-inbox/new/7"], b"unclaimed");
        assert!(home.iter().any(
            |(key, value)| key.starts_with("mail/bob.example/bob-inbox-2/new/") && value == b"main"
        ));
    }

    #[test]
    fn reviewed_cleanup_keeps_recoverable_originals_and_does_not_remove_customer_settings() {
        let rules = b"Options -Indexes\r\n# php -- BEGIN cPanel-generated handler, do not edit\nSetHandler x\n# php -- END cPanel-generated handler, do not edit\nRewriteEngine On\n";
        let zone = b"$TTL 14400\n@ 86400 IN SOA ns1.bob.example. admin.bob.example. 2026010101 3600 1800 1209600 86400\n@ 86400 IN NS ns1.bob.example.\n@ 86400 IN NS ns2.example.net.\n@ 14400 IN A 192.0.2.5\nns1 14400 IN A 192.0.2.5\ncpanel 14400 IN A 192.0.2.5\nmail 14400 IN A 192.0.2.5\n_cpanel-dcv 14400 IN TXT \"test\"\n";
        let data = archive(&[
            Item::File("cpmove-bob/cp/bob", CP),
            Item::File("cpmove-bob/dnszones/bob.example.db", zone),
            Item::File("cpmove-bob/homedir/.cpanel/cache", b"old"),
            Item::File("cpmove-bob/homedir/.trash/item", b"keep"),
            Item::File("cpmove-bob/homedir/public_html/.htaccess", rules),
            Item::File(
                "cpmove-bob/homedir/public_html/.user.ini",
                b"; cPanel-generated php ini directives, do not edit\nmemory_limit = 512M\n",
            ),
            Item::File(
                "cpmove-bob/homedir/public_html/php.ini",
                b"; cPanel-generated php ini directives, do not edit\nmemory_limit = 512M\n",
            ),
            Item::File(
                "cpmove-bob/homedir/public_html/own/php.ini",
                b"memory_limit = 512M",
            ),
            Item::Dir("cpmove-bob/homedir/public_html/cgi-bin"),
        ]);
        let (plan, kept, trash) = staged_home(&data, &[], false).unwrap();
        assert!(trash.is_none());
        assert_eq!(kept["public_html/.htaccess"], rules);
        assert!(kept.keys().any(|name| name.starts_with(".source-trash-")));
        assert!(!kept.contains_key(".trash/item"));
        let choices = plan["cleanup"].as_array().unwrap();
        for target in [
            ".cpanel",
            ".trash",
            "public_html/.htaccess",
            "public_html/php.ini",
            "public_html/cgi-bin",
            "cpanel.bob.example A",
            "_cpanel-dcv.bob.example TXT",
            "ns1.bob.example A",
            "bob.example NS ns1.bob.example",
        ] {
            assert!(
                choices
                    .iter()
                    .any(|item| item["target"] == target && item["selected"] == true),
                "{target} missing from {choices:?}"
            );
        }
        let (_, home, trash) = staged_home(&data, choices, false).unwrap();
        let group = trash.unwrap();
        assert_eq!(
            home["public_html/.htaccess"],
            b"Options -Indexes\r\nRewriteEngine On\n"
        );
        assert_eq!(home[&format!("{group}/files/public_html/.htaccess")], rules);
        assert_eq!(home[&format!("{group}/files/.trash/item")], b"keep");
        assert_eq!(home[&format!("{group}/files/.cpanel/cache")], b"old");
        assert!(!home.contains_key("public_html/php.ini"));
        // The settings a site runs with stay where PHP reads them.
        assert!(home["public_html/.user.ini"].ends_with(b"\nmemory_limit = 512M\n"));
        assert_eq!(home["public_html/own/php.ini"], b"memory_limit = 512M");
        let records: Vec<Value> =
            serde_json::from_slice(&home[&format!("{group}/dns.json")]).unwrap();
        assert_eq!(records.len(), 4, "{records:?}");
        assert!(!records.iter().any(|r| r["record"]["name"] == "mail"));
        assert!(
            staged_home(
                &data,
                &[json!({"kind":"file","target":"public_html/own/php.ini"})],
                false
            )
            .is_err()
        );
    }

    #[test]
    fn incomplete_handlers_used_cgi_folders_and_edited_ini_files_stay_in_place() {
        let data = archive(&[
            Item::File("cpmove-bob/cp/bob", CP),
            Item::File(
                "cpmove-bob/homedir/public_html/.htaccess",
                b"# php -- BEGIN cPanel-generated handler, do not edit\nkeep",
            ),
            Item::Dir("cpmove-bob/homedir/public_html/cgi-bin"),
            Item::File("cpmove-bob/homedir/public_html/cgi-bin/app", b"app"),
            Item::File("cpmove-bob/homedir/public_html/php.ini", b"custom"),
        ]);
        let (plan, home, trash) = staged_home(
            &data,
            &[json!({"kind":"file","target":"public_html/php.ini"})],
            true,
        )
        .unwrap();
        assert_eq!(plan["cleanup"], json!([]));
        assert!(trash.is_none());
        assert_eq!(home["public_html/php.ini"], b"custom");
        assert_eq!(home["public_html/cgi-bin/app"], b"app");
    }

    #[test]
    fn restore_staging_keeps_only_sanitized_home_and_dumps() {
        let dir = crate::test_dir::TestDir::new("xpanel-cpanel-test");
        std::fs::create_dir_all(dir.join("sql")).unwrap();
        let home = std::fs::File::create(dir.join("home.tar.gz")).unwrap();
        let mut sink = Sink::new(home, dir.join("sql"));
        read_archive(
            sample(&[]).as_slice(),
            None,
            Limits::default(),
            Some(&mut sink),
            NOW,
        )
        .unwrap();
        sink.finish().unwrap();
        let mut names = Vec::new();
        let mut htaccess = String::new();
        let mut a = tar::Archive::new(flate2::read::GzDecoder::new(
            std::fs::File::open(dir.join("home.tar.gz")).unwrap(),
        ));
        for e in a.entries().unwrap() {
            let mut e = e.unwrap();
            let name = e.path().unwrap().to_string_lossy().into_owned();
            if name.ends_with(".htaccess") {
                e.read_to_string(&mut htaccess).unwrap();
            }
            names.push(name);
        }
        assert!(
            names.contains(&"public_html/index.php".to_owned()),
            "{names:?}"
        );
        assert!(names.contains(&"www".to_owned()));
        for gone in [
            ".my.cnf",
            "etc/bob.example/passwd",
            "etc/bob.example/quota",
            "public_html/members/.leechprotect-conf",
        ] {
            assert!(!names.contains(&gone.to_owned()), "{gone} in {names:?}");
        }
        assert_eq!(htaccess, "RewriteEngine on\nOptions -Indexes");
        let sql = dir.join("sql/bob_wp.sql");
        assert_eq!(
            std::fs::read_to_string(&sql).unwrap(),
            "CREATE TABLE t (id int);\n"
        );
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&sql).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn refuses_traversal_absolute_names_and_foreign_tops() {
        for bad in ["cpmove-bob/../../etc/passwd", "/etc/passwd"] {
            let data = archive(&[Item::Dir("cpmove-bob"), Item::RawName(bad)]);
            let err =
                read_archive(data.as_slice(), None, Limits::default(), None, NOW).unwrap_err();
            assert_eq!(err.code, ErrorCode::Validation, "{bad}");
        }
        let data = archive(&[Item::Dir("cpmove-bob"), Item::File("other/x", b"1")]);
        assert!(read_archive(data.as_slice(), None, Limits::default(), None, NOW).is_err());
        let data = archive(&[Item::Dir("not-cpanel")]);
        assert!(
            read_archive(data.as_slice(), None, Limits::default(), None, NOW)
                .unwrap_err()
                .message
                .contains("not a cPanel account backup")
        );
    }

    #[test]
    fn skips_escaping_symlinks_and_devices_and_refuses_escaping_hardlinks() {
        let data = sample(&[
            Item::Symlink("cpmove-bob/homedir/abs", "/etc/shadow"),
            Item::Symlink("cpmove-bob/homedir/up", "../../../etc"),
            Item::Fifo("cpmove-bob/homedir/pipe"),
            Item::Setuid("cpmove-bob/homedir/tool"),
            Item::Hardlink("cpmove-bob/homedir/cnf", "cpmove-bob/homedir/.my.cnf"),
        ]);
        let plan = read_archive(data.as_slice(), None, Limits::default(), None, NOW)
            .unwrap()
            .plan;
        let c = codes(&plan);
        assert_eq!(
            c.iter().filter(|x| *x == "symlink-escape").count(),
            2,
            "{c:?}"
        );
        assert!(c.iter().any(|x| x == "special-file"));
        assert!(c.iter().any(|x| x == "special-mode-bits"));
        assert!(c.iter().any(|x| x == "hardlink-skipped"));
        assert_eq!(plan["home"]["symlinks"], 1);
        assert_eq!(plan["home"]["skipped"], 4);
        let out = sample(&[Item::Hardlink("cpmove-bob/homedir/x", "cpmove-bob/cp/bob")]);
        let err = read_archive(out.as_slice(), None, Limits::default(), None, NOW).unwrap_err();
        assert!(
            err.message.contains("leaves the account home"),
            "{}",
            err.message
        );
        let through = sample(&[Item::File("cpmove-bob/homedir/www/x.php", b"1")]);
        let err = read_archive(through.as_slice(), None, Limits::default(), None, NOW).unwrap_err();
        assert!(
            err.message.contains("written through a link"),
            "{}",
            err.message
        );
    }

    #[test]
    fn the_text_of_a_source_and_a_line_of_a_dump_have_limits() {
        let mut s = ReadState::default();
        s.holds(TEXTS_CAP as usize).unwrap();
        assert_eq!(s.holds(1).unwrap_err().code, ErrorCode::LimitExceeded);

        let mut scan = DumpScan::default();
        scan.feed(b"INSERT INTO a VALUES\n(1),");
        scan.feed(&[b'x'; DumpScan::LINE_MAX + 1]);
        scan.feed(b"yz");
        assert_eq!(scan.length, DumpScan::LINE_MAX as u64 + 7);
        scan.feed(b"\n(2)");
        assert_eq!(scan.length, 3);
    }

    #[test]
    fn enforces_entry_and_size_limits() {
        let data = sample(&[]);
        let few = Limits {
            max_entries: 3,
            max_total_bytes: MAX_TOTAL_BYTES,
        };
        assert_eq!(
            read_archive(data.as_slice(), None, few, None, NOW)
                .unwrap_err()
                .code,
            ErrorCode::LimitExceeded
        );
        let small = Limits {
            max_entries: MAX_ENTRIES,
            max_total_bytes: 64,
        };
        assert_eq!(
            read_archive(data.as_slice(), None, small, None, NOW)
                .unwrap_err()
                .code,
            ErrorCode::LimitExceeded
        );
        let big = vec![b'x'; (META_CAP + 1) as usize];
        let data = sample(&[Item::File("cpmove-bob/va/bob.example", &big)]);
        let plan = read_archive(data.as_slice(), None, Limits::default(), None, NOW)
            .unwrap()
            .plan;
        assert!(codes(&plan).iter().any(|c| c == "mail-file-too-large"));
        for (path, code) in [
            ("cpmove-bob/dnszones/bob.example.db", "dns-file-too-large"),
            ("cpmove-bob/mysql.sql", "database-file-too-large"),
            ("cpmove-bob/cron/bob", "cron-file-too-large"),
            ("backup/bob.example/ftp.passwd", "ftp-file-too-large"),
            ("web/bob.example/hestia/web.conf", "web-file-too-large"),
            ("cpmove-bob/shadow", "file-too-large"),
        ] {
            assert_eq!(too_large(path), code);
        }
    }

    #[test]
    fn grant_parser_reads_quoting_patterns_and_options_strictly() {
        let sql = "-- comment; not a split\nGRANT SELECT, INSERT, UPDATE (col1, col2) ON `a\\_b`.* TO 'u''x'@'localhost' WITH GRANT OPTION;\n\
            /* block; comment */ GRANT ALL ON `a\\_%`.`t` TO `v`@`%`;\n\
            GRANT USAGE ON *.* TO \"w\"@\"10.0.0.1\" IDENTIFIED BY PASSWORD 'x;y';\n\
            GRANT EXECUTE ON PROCEDURE `a`.`p` TO 'u'@'localhost';\n\
            CREATE USER IF NOT EXISTS 'n'@'localhost';\nSET PASSWORD = 'z';";
        let p = parse_grants(sql);
        assert_eq!(p.grants.len(), 3);
        let g = &p.grants[0];
        assert_eq!((g.user.as_str(), g.host.as_str()), ("u'x", "localhost"));
        assert_eq!(
            g.privileges,
            vec!["SELECT", "INSERT", "UPDATE (COL1, COL2)"]
        );
        assert_eq!(g.database.as_deref(), Some("a_b"));
        assert!(g.with_grant_option);
        assert_eq!(p.grants[1].database, None);
        assert_eq!(p.grants[1].table, "t");
        assert_eq!(p.grants[2].database.as_deref(), Some("*"));
        assert_eq!(
            p.users,
            vec![
                ("u'x".into(), "localhost".into()),
                ("v".into(), "%".into()),
                ("w".into(), "10.0.0.1".into()),
                ("n".into(), "localhost".into())
            ]
        );
        assert_eq!(p.ignored, 2);
        assert_eq!(unescape_db_pattern("a\\_b\\%c"), Some("a_b%c".into()));
        assert_eq!(unescape_db_pattern("a%"), None);
    }

    #[test]
    fn small_parsers_read_cpanel_layouts() {
        let m = parse_userdata_main("---\nmain_domain: a.example\naddon_domains: {}\nparked_domains: []\nsub_domains:\n- x.a.example\n").unwrap();
        assert_eq!(m.main_domain.as_deref(), Some("a.example"));
        assert_eq!(m.sub_domains, vec!["x.a.example"]);
        assert!(parse_userdata_main("- just\n- a list\n").is_err());
        assert_eq!(php_version_hint(Some("alt-php74")).as_deref(), Some("7.4"));
        assert_eq!(php_version_hint(Some("inherit")), None);
        assert_eq!(
            cp_domains(&parse_cp_user_file(
                "DNS2=c.example\nDNS=a.example\nDNS1=b.example\nBAD KEY=x\n"
            )),
            vec!["a.example", "b.example", "c.example"]
        );
        assert_eq!(
            parse_leech_htaccess(
                b"RewriteCond ${LeechProtect:x:%{REMOTE_USER}:%{REMOTE_ADDR}:3} leech\n"
            ),
            LeechHtaccess::Unreadable
        );
        assert_eq!(
            parse_leech_htaccess(b"Options -Indexes\n"),
            LeechHtaccess::None
        );
        let va = parse_valiases(
            "*: :fail: No such user\nsales@a.example: a@b.example, |/bin/evil, /tmp/file, bob\n",
        );
        assert_eq!(va[0].1, vec![Dest::Fail]);
        assert_eq!(
            va[1].1,
            vec![
                Dest::Address("a@b.example".into()),
                Dest::Pipe,
                Dest::File,
                Dest::LocalUser
            ]
        );
        assert_eq!(
            tar_compare_problems("x: Uid differs\ny: Contents differ\n"),
            vec!["y: Contents differ"]
        );
    }

    #[test]
    fn an_absolute_link_into_the_source_home_becomes_relative_to_its_folder() {
        let s = ReadState {
            old_homes: vec!["/home/bob".to_owned(), "/home2/bob".to_owned()],
            ..ReadState::default()
        };
        for (target, dir, want) in [
            (
                "/home/bob/public_html/a.txt",
                "public_html/edge",
                Some("../../public_html/a.txt"),
            ),
            ("/home2/bob/f", "", Some("f")),
            ("/home/bob", "x", Some("..")),
            ("/home/bob/", "", Some(".")),
            // Another account, a name that only starts like the home, a relative link.
            ("/home/bobby/f", "", None),
            ("/home/alice/f", "", None),
            ("public_html/a.txt", "", None),
        ] {
            assert_eq!(
                link_into_home(target, &s, dir).as_deref(),
                want,
                "{target} from {dir}"
            );
        }
        // A path that climbs out after the home stays outside, as before.
        let out = link_into_home("/home/bob/../alice/f", &s, "").unwrap();
        assert_eq!(
            resolve_link("cpmove-bob/homedir", &out).as_deref(),
            Some("cpmove-bob/alice/f")
        );
    }

    #[test]
    fn a_name_tar_quoted_reads_back_as_its_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let read = |s: &str| tar_unquote(s).as_bytes().to_vec();
        assert_eq!(read("./media/a b.txt"), b"./media/a b.txt");
        assert_eq!(read(r"./\330\243x"), "./أx".as_bytes());
        assert_eq!(read(r"back\\slash\ttab\nline"), b"back\\slash\ttab\nline");
        // Not three octal digits, or a lone backslash at the end: kept as written.
        assert_eq!(read(r"\9x\"), b"9x\\");
    }

    #[test]
    fn a_file_closed_to_its_owner_does_not_fail_the_comparison() {
        use std::os::unix::fs::PermissionsExt;
        let home = std::env::temp_dir().join(format!("xpanel-compare-{}", uuid::Uuid::new_v4()));
        let at = |rel: &str| home.join(rel);
        std::fs::create_dir_all(at("modes/shut")).unwrap();
        for rel in [
            "modes/closed.txt",
            "modes/open.txt",
            "modes/shut/inside.txt",
            "modes/أرشيف.txt",
        ] {
            std::fs::write(at(rel), b"x").unwrap();
        }
        let mode = |rel: &str, m| {
            std::fs::set_permissions(at(rel), std::fs::Permissions::from_mode(m)).unwrap();
        };
        mode("modes/closed.txt", 0);
        mode("modes/أرشيف.txt", 0);
        mode("modes/shut", 0o600);
        // tar names itself as it was started: the restore starts `/usr/bin/tar`.
        let end = "/usr/bin/tar: Exiting with failure status due to previous errors\n";
        let run = |code, stderr: String| crate::executor::CommandResult {
            ok: code == 0,
            code,
            stdout: String::new(),
            stderr,
        };
        let denied =
            |rel: &str| format!("/usr/bin/tar: ./{rel}: Cannot open: Permission denied\n{end}");
        let compared = |r: &crate::executor::CommandResult, home: &Path| {
            tar_compare_refusal(r, home).is_none()
        };
        assert!(compared(&run(0, String::new()), &home));
        assert!(compared(&run(1, String::new()), &home));
        assert!(compared(&run(2, denied("modes/closed.txt")), &home));
        // In the C locale tar writes the bytes of a name outside ASCII in octal.
        let quoted: String = "modes/أرشيف.txt"
            .bytes()
            .map(|b| {
                if b.is_ascii() {
                    char::from(b).to_string()
                } else {
                    format!("\\{b:03o}")
                }
            })
            .collect();
        assert!(compared(&run(2, denied(&quoted)), &home));
        // Started by its bare name, tar names itself `tar`.
        let bare = "tar: ./modes/shut/inside.txt: Cannot stat: Permission denied\n\
                    tar: Exiting with failure status due to previous errors\n";
        assert!(compared(&run(2, bare.to_owned()), &home));
        // A file its owner may read, an error of another kind, and a failure tar gave no reason for.
        assert!(!compared(&run(2, denied("modes/open.txt")), &home));
        assert!(!compared(&run(2, denied("modes/gone.txt")), &home));
        assert!(!compared(
            &run(2, format!("/usr/bin/tar: Unexpected EOF in archive\n{end}")),
            &home
        ));
        assert!(!compared(&run(2, end.to_owned()), &home));
        // The reason is what tar said first that is not excused, or how it ended.
        assert_eq!(
            tar_compare_refusal(
                &run(
                    2,
                    format!(
                        "{}/usr/bin/tar: Unexpected EOF in archive\n{end}",
                        denied("modes/closed.txt")
                    )
                ),
                &home
            )
            .as_deref(),
            Some("/usr/bin/tar: Unexpected EOF in archive")
        );
        assert_eq!(
            tar_compare_refusal(&run(-1, String::new()), &home).as_deref(),
            Some("tar ended with status -1")
        );
        mode("modes/shut", 0o700);
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_folder_closed_to_its_owner_takes_what_follows_a_leftover() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("xpanel-closed-{}", uuid::Uuid::new_v4()));
        let (home, archive) = (base.join("home"), base.join("home.tar.gz"));
        // The same site as an earlier copy left it, which a sync finds.
        let site = home.join("web/bob.example");
        let close = |mode: u32| {
            std::fs::set_permissions(&site, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        std::fs::create_dir_all(&site).unwrap();
        std::fs::write(site.join("page.html"), b"before").unwrap();
        close(0o551);
        let gz = flate2::write::GzEncoder::new(
            std::fs::File::create(&archive).unwrap(),
            flate2::Compression::fast(),
        );
        let mut tar = tar::Builder::new(gz);
        for (path, mode) in [
            ("web/", 0o751),
            ("web/bob.example/", 0o551),
            (".leftovers/", 0o700),
            ("web/bob.example/private/", 0o751),
            ("web/bob.example/private/note.txt", 0o644),
            ("web/bob.example/page.html", 0o644),
        ] {
            let mut h = tar::Header::new_gnu();
            h.set_mode(mode);
            h.set_size(0);
            h.set_entry_type(if path.ends_with('/') {
                EntryType::Directory
            } else {
                EntryType::Regular
            });
            tar.append_data(&mut h, path, std::io::empty()).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
        let argv = restore_argv(&archive.to_string_lossy(), &home.to_string_lossy());
        let out = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(site.join("private/note.txt").is_file());
        assert_eq!(std::fs::read(site.join("page.html")).unwrap(), b"");
        let mode = std::fs::metadata(&site).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o551);
        close(0o751);
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// cPanel closes `public_ftp` (mode 0) when it suspends an account. The words are tar's own.
    #[test]
    fn a_folder_closed_to_its_owner_does_not_fail_the_comparison() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        let base = std::env::temp_dir().join(format!("xpanel-shut-{}", uuid::Uuid::new_v4()));
        let home = base.join("home");
        let shut = home.join("public_ftp");
        std::fs::create_dir_all(shut.join("incoming/deep")).unwrap();
        std::fs::write(shut.join("welcome.msg"), b"x").unwrap();
        std::fs::write(shut.join("incoming/deep/file"), b"x").unwrap();
        symlink("welcome.msg", shut.join("link")).unwrap();
        if std::fs::metadata(&home).unwrap().uid() == 0 {
            // Nothing is closed to root, so tar would refuse nothing.
            std::fs::remove_dir_all(&base).unwrap();
            return xpanel_core::testing::skip("root may write and read everywhere");
        }
        let archive = base.join("home.tar");
        let tar = |mode: &str| {
            let out = std::process::Command::new("/usr/bin/tar")
                .env("LC_ALL", "C")
                .args([mode, "--file"])
                .arg(&archive)
                .arg("--directory")
                .arg(&home)
                .arg(".")
                .output()
                .unwrap();
            crate::executor::CommandResult {
                ok: out.status.success(),
                code: out.status.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            }
        };
        assert_eq!(tar("--create").code, 0);
        let mode = |m| {
            std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(m)).unwrap();
        };
        mode(0);
        let closed = tar("--compare");
        let refusal = tar_compare_refusal(&closed, &home);
        mode(0o700);
        assert_eq!(closed.code, 2, "{}", closed.stderr);
        assert!(closed.stderr.contains("Cannot stat"), "{}", closed.stderr);
        assert!(
            closed.stderr.contains("Cannot readlink"),
            "{}",
            closed.stderr
        );
        assert_eq!(refusal, None);
        // The same words about a folder its owner may enter still refuse.
        assert!(tar_compare_refusal(&closed, &home).is_some());
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// An account with one site and no database, so staging it writes no dump.
    fn site_with(mut extra: Vec<Item<'_>>) -> Vec<u8> {
        let mut items = vec![
            Item::File("cpmove-bob/cp/bob", CP),
            Item::File("cpmove-bob/userdata/main", MAIN),
            Item::File("cpmove-bob/userdata/bob.example", UD),
            Item::Dir("cpmove-bob/homedir"),
            Item::File("cpmove-bob/homedir/public_html/index.php", b"<?php echo 1;"),
        ];
        items.append(&mut extra);
        archive(&items)
    }

    #[test]
    fn a_cpanel_autoresponder_is_read_from_its_files_which_stay_in_the_home() {
        let data = site_with(vec![
            Item::File(
                "cpmove-bob/va/bob.example",
                b"info@bob.example: \"|/usr/local/cpanel/bin/autorespond info@bob.example /home/bob/.autorespond\"\nsales@bob.example: \"|/usr/local/cpanel/bin/autorespond sales@bob.example /home/bob/.autorespond\"\n",
            ),
            Item::File(
                "cpmove-bob/homedir/.autorespond/info@bob.example",
                b"From: \"Bob\" <info@bob.example>\nSubject: Away: %subject%\nContent-type: text/html; charset=utf-8\n\n<p>Back soon</p>\n",
            ),
            Item::File(
                "cpmove-bob/homedir/.autorespond/info@bob.example.json",
                b"{\"start\":1800000000,\"stop\":1800086400,\"interval\":8}",
            ),
        ]);
        let (plan, home, _) = staged_home(&data, &[], false).unwrap();
        assert_eq!(
            plan["autoresponders"],
            json!([{
                "address": "info@bob.example", "enabled": true, "subject": "Away: %subject%",
                "body": "", "htmlBody": "<p>Back soon</p>\n",
                "startDate": "2027-01-15T08:00:00.000Z", "endDate": "2027-01-16T08:00:00.000Z",
                "replyIntervalHours": 8,
            }])
        );
        // cPanel's own files are read in passing and stay where they were.
        assert!(home[".autorespond/info@bob.example"].starts_with(b"From: "));
        assert!(home.contains_key(".autorespond/info@bob.example.json"));
        let said = |code: &str, part: &str| {
            plan["warnings"].as_array().unwrap().iter().any(|w| {
                w["code"] == code && w["message"].as_str().is_some_and(|m| m.contains(part))
            })
        };
        assert!(said("autoresponder-tags-kept", "info@bob.example"));
        assert!(said(
            "autoresponder-not-imported",
            "sales@bob.example has no message"
        ));
    }

    #[test]
    fn a_cpanel_accounts_filters_and_those_of_its_mailboxes_are_in_the_plan() {
        let filter = |name: &str| {
            format!(
                "---\nfilter:\n  -\n    actions:\n      -\n        action: save\n        dest: /dev/null\n    enabled: 1\n    filtername: {name}\n    rules:\n      -\n        match: contains\n        opt: or\n        part: '$header_subject:'\n        val: x\nversion: '2.2'\n"
            )
        };
        let (all, one) = (filter("Everyone"), filter("Mine"));
        let (plan, _, _) = staged_home(
            &site_with(vec![
                Item::File(
                    "cpmove-bob/vf/bob.example",
                    b"if x then\nsave /dev/null\nendif\n",
                ),
                Item::File("cpmove-bob/homedir/.cpanel/filter.yaml", all.as_bytes()),
                Item::File(
                    "cpmove-bob/homedir/etc/bob.example/info/filter.yaml",
                    one.as_bytes(),
                ),
            ]),
            &[],
            false,
        )
        .unwrap();
        let filters: Vec<_> = plan["mailFilters"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| (f["mailbox"].as_str(), f["name"].as_str().unwrap()))
            .collect();
        assert_eq!(
            filters,
            [(None, "Everyone"), (Some("info@bob.example"), "Mine")]
        );
        // The domain's Exim filter is what cPanel made of the account's own.
        assert!(!codes(&plan).contains(&"filters-not-imported".to_owned()));
    }

    #[test]
    fn a_task_arrives_as_the_account_itself_can_run_it() {
        for (there, here) in [
            (
                r#"tar czf "a-$(date +'\%F').tgz" web"#,
                r#"tar czf "a-$(date +'%F').tgz" web"#,
            ),
            ("sudo -u www php a.php", "php a.php"),
            (
                "cd /srv && sudo -nH -u www-data php a.php",
                "cd /srv && php a.php",
            ),
            ("sudo -u www bash -c 'php a.php'", "bash -c 'php a.php'"),
        ] {
            assert_eq!(own_command(there), here);
        }
        for kept in [
            "sudo -u root php a.php",
            "sudo service php reload",
            "run --pseudo -u x y",
        ] {
            assert_eq!(own_command(kept), kept);
        }
    }

    #[test]
    fn a_suspended_cpanel_account_arrives_suspended_and_its_cron_names_the_new_home() {
        let data = archive(&[
            Item::File("cpmove-bob/cp/bob", b"USER=bob\nDNS=bob.example\nSUSPENDED=1\n"),
            Item::File("cpmove-bob/userdata/main", b"---\nmain_domain: bob.example\n"),
            Item::File("cpmove-bob/userdata/bob.example", UD),
            Item::File(
                "cpmove-bob/cron/bob",
                b"0 3 * * * /usr/local/bin/ea-php82 /home/bob/public_html/cron.php\n15 4 * * * /home/bob/bin/run.sh >> /home/bobcat/log 2>&1\n5 5 * * * /usr/local/cpanel/scripts/own-task\n",
            ),
            Item::Dir("cpmove-bob/homedir"),
        ]);
        let read =
            read_archive(data.as_slice(), Some("bobby"), Limits::default(), None, NOW).unwrap();
        let plan = &read.plan;
        assert_eq!(plan["account"]["suspended"], true);
        let php = xpanel_os::profiles::detect_os()
            .and_then(|os| os.php_binary("8.2"))
            .unwrap();
        assert_eq!(
            plan["cronJobs"],
            json!([
                { "schedule": "0 3 * * *", "command": format!("{php} /home/bobby/public_html/cron.php") },
                { "schedule": "15 4 * * *", "command": "/home/bobby/bin/run.sh >> /home/bobcat/log 2>&1" },
                { "schedule": "5 5 * * *", "command": "/usr/local/cpanel/scripts/own-task", "held": "cron-source-program" },
            ])
        );
        for (code, message) in [
            ("cron-source-program", "1 cron jobs run a program"),
            ("cron-with-account", "2 cron jobs that ran before"),
            ("cron-paused", "1 cron jobs imported and paused"),
            ("account-suspended", "the account is suspended"),
        ] {
            assert!(
                read.unmapped.iter().any(|u| u["tag"] == "paused"
                    && u["code"] == code
                    && u["message"]
                        .as_str()
                        .is_some_and(|m| m.starts_with(message))),
                "{code} in {:?}",
                read.unmapped
            );
        }
        let live =
            read_archive(sample(&[]).as_slice(), None, Limits::default(), None, NOW).unwrap();
        assert_eq!(live.plan["account"]["suspended"], false);
        assert!(!codes(&live.plan).contains(&"account-suspended".to_owned()));
    }

    #[test]
    fn passenger_lines_are_guarded() {
        let text = passenger_guarded(
            b"Options -Indexes\nPassengerAppRoot \"/home/bob/app\"\n  PassengerStartupFile app.cjs\nPassengerBaseURI /\n# end\npassengerapptype node",
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(text).unwrap(),
            "Options -Indexes\n<IfModule mod_passenger.c>\nPassengerAppRoot \"/home/bob/app\"\n  PassengerStartupFile app.cjs\nPassengerBaseURI /\n</IfModule>\n# end\n<IfModule mod_passenger.c>\npassengerapptype node\n</IfModule>\n"
        );
        assert!(passenger_guarded(b"# Passenger\nOptions -Indexes\n").is_none());
    }

    #[test]
    fn short_php_tags_stay_on_and_encoded_code_is_named() {
        let data = site_with(vec![
            Item::File(
                "cpmove-bob/homedir/public_html/.user.ini",
                b"memory_limit = 64M\n",
            ),
            Item::File(
                "cpmove-bob/homedir/public_html/lib/db.php",
                b"<?\n$password = 'x';\n",
            ),
            Item::File("cpmove-bob/homedir/tools/old.php", b"<? echo 1;"),
            Item::File(
                "cpmove-bob/homedir/public_html/lib/core.php",
                b"<?php //0046a\nif(!extension_loaded('ionCube Loader')){}\n?>\nHR+c",
            ),
            Item::File(
                "cpmove-bob/homedir/public_html/old/a.php",
                b"<?php @Zend;\n3074;\n",
            ),
            Item::File(
                "cpmove-bob/homedir/public_html/old/in/b.php",
                b"<?php @Zend;\n3074;\n",
            ),
            Item::File("cpmove-bob/homedir/tools/c.php", b"<?php @Zend;\n3074;\n"),
            Item::File("cpmove-bob/homedir/public_html/up/a.phtml", b"GIF89a"),
            Item::File("cpmove-bob/homedir/tools/b.phtml", b"GIF89a"),
        ]);
        let (plan, home, _) = staged_home(&data, &[], false).unwrap();
        assert_eq!(home["public_html/lib/db.php"], b"<?\n$password = 'x';\n");
        let ini = String::from_utf8(home["public_html/.user.ini"].clone()).unwrap();
        assert!(
            ini.starts_with("memory_limit = 64M\n") && ini.ends_with("\nshort_open_tag = On\n")
        );
        // No site serves this folder.
        assert!(!home.contains_key("tools/.user.ini"));
        assert_eq!(
            plan["phpEncoded"],
            json!({ "Zend Guard": [["public_html/old"], 2], "ionCube": [["public_html/lib"], 1] })
        );
        assert_eq!(plan["phtml"], json!({ ".phtml": [["public_html/up"], 1] }));
        let named = plan["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["code"] == "php-short-tags")
            .unwrap();
        let said = named["message"].as_str().unwrap();
        assert!(said.contains("public_html opens"), "{named}");
    }

    #[test]
    fn php_settings_of_htaccess_files_reach_the_user_ini_of_each_folder_once() {
        let data = site_with(vec![
            Item::File("cpmove-bob/homedir/public_html/.user.ini", b"memory_limit = 64M\n"),
            Item::File(
                "cpmove-bob/homedir/public_html/.htaccess",
                b"php_value memory_limit 256M\nphp_flag display_errors Off\nphp_admin_value open_basedir /tmp\nOptions -Indexes\n",
            ),
            Item::File(
                "cpmove-bob/homedir/public_html/shop/.htaccess",
                b"<IfModule mod_php7.c>\nphp_value upload_max_filesize 8M\n</IfModule>\n",
            ),
            Item::File(
                "cpmove-bob/homedir/public_html/app/.htaccess",
                b"php_value max_execution_time 90\r\n",
            ),
            Item::File(
                "cpmove-bob/homedir/public_html/odd/.htaccess",
                b"<IfModule mod_x.c>\nphp_value a 1\n",
            ),
            Item::File("cpmove-bob/homedir/public_html/kept/.user.ini", b"; mine\n"),
            Item::File("cpmove-bob/homedir/tools/.htaccess", b"php_flag log_errors on\n"),
        ]);
        const NOTE: &str =
            "; PHP settings this folder had on its old server, kept for PHP-FPM by the import\n";
        // The staged home holds each path once: `staged_home` refuses a second entry.
        let (plan, home, _) = staged_home(&data, &[], false).unwrap();
        let text = |path: &str| String::from_utf8(home[path].clone()).unwrap();
        assert_eq!(
            text("public_html/.htaccess"),
            "<IfModule mod_php.c>\nphp_value memory_limit 256M\nphp_flag display_errors Off\nphp_admin_value open_basedir /tmp\n</IfModule>\nOptions -Indexes\n"
        );
        // The folder's own value stays.
        assert_eq!(
            text("public_html/.user.ini"),
            format!("memory_limit = 64M\n{NOTE}display_errors = Off\n")
        );
        // Lines a PHP module guard holds, and a file whose sections do not pair up, stay.
        assert_eq!(
            text("public_html/shop/.htaccess"),
            "<IfModule mod_php7.c>\nphp_value upload_max_filesize 8M\n</IfModule>\n"
        );
        assert!(!home.contains_key("public_html/shop/.user.ini"));
        assert_eq!(
            text("public_html/odd/.htaccess"),
            "<IfModule mod_x.c>\nphp_value a 1\n"
        );
        assert!(!home.contains_key("public_html/odd/.user.ini"));
        assert_eq!(
            text("public_html/app/.htaccess"),
            "<IfModule mod_php.c>\r\nphp_value max_execution_time 90\r\n</IfModule>\r\n"
        );
        assert_eq!(
            text("public_html/app/.user.ini"),
            format!("{NOTE}max_execution_time = 90\n")
        );
        assert_eq!(text("public_html/kept/.user.ini"), "; mine\n");
        assert_eq!(text("tools/.user.ini"), format!("{NOTE}log_errors = On\n"));
        let said = |code: &str, part: &str| {
            plan["warnings"].as_array().unwrap().iter().any(|w| {
                w["code"] == code && w["message"].as_str().is_some_and(|m| m.contains(part))
            })
        };
        assert!(said(
            "htaccess-php-settings",
            "public_html/.htaccess, public_html/app/.htaccess, tools/.htaccess"
        ));
        assert!(said("htaccess-php-unread", "public_html/odd/.htaccess"));
        assert!(said(
            "php-settings-not-carried",
            "php_admin_value open_basedir (public_html/.htaccess)"
        ));
        assert!(said("php-settings-above-site", "tools/.user.ini"));

        // A sync holds only what changed: it adds no `.user.ini` the import did not have.
        let (_, home, _) = staged_home(&data, &[], true).unwrap();
        assert!(home.contains_key("public_html/.user.ini"));
        assert!(!home.contains_key("public_html/app/.user.ini"));
        assert!(!home.contains_key("tools/.user.ini"));
    }
}
