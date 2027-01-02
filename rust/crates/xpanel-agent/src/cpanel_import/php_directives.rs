//! The PHP lines of an imported `.htaccess`: `php_value` and `php_flag`, and the handlers that name
//! the PHP of the old server.
//!
//! Apache here hands PHP to PHP-FPM and loads no PHP module, so it knows none of these
//! directives: one of them outside an `<IfModule>` that tests a PHP module stops its folder with
//! a 500. A source that ran PHP inside Apache or LiteSpeed read them. Each run of such lines is
//! put behind `<IfModule mod_php.c>`, every other byte of the file stays, and the settings go
//! to the `.user.ini` beside the file, which PHP-FPM reads for that folder and the ones below.
//! A handler of the old server's PHP is guarded too: it would take the place of PHP-FPM, and
//! Apache sends a file whose handler it does not know to the visitor as text.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::bytes::Regex;
use serde_json::Value;
use xpanel_core::telemetry::BYTES_PER_MB;
use xpanel_core::validation::{MAX_UPLOAD_MB, UPLOAD_SIZE_DIRECTIVES};
use xpanel_core::{DomainKind, PhpHandler, SiteType};
use xpanel_os::types::Domain;
use xpanel_os::validate::{PhpIniScope, parse_ini_size, php_ini_scope, sanitize_php_ini};

use super::source_php::server_wide;
use super::{PlanDomain, ReadResult, clip};

/// The file with its PHP lines guarded, and what became of their settings.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Guarded {
    pub(super) content: Vec<u8>,
    /// Setting and value as a `.user.ini` line holds them, in file order.
    pub(super) carried: Vec<(String, String)>,
    /// The lines whose setting `.user.ini` cannot hold, as `directive name`.
    pub(super) not_carried: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    /// Apache reads no PHP line of the file here.
    Unchanged,
    Guarded(Guarded),
    /// Its sections do not pair up, so which lines Apache reads cannot be told.
    Ambiguous,
}

const DIRECTIVES: [&str; 4] = ["php_value", "php_flag", "php_admin_value", "php_admin_flag"];

/// Whether a handler or a type of a web server runs PHP: `application/x-httpd-php`,
/// `application/x-httpd-ea-php81`, `application/x-httpd-alt-php74___lsphp` or the address of a PHP
/// program. `application/x-httpd-php-source` shows the code on purpose.
pub(super) fn runs_php(handler: &str) -> bool {
    let h = handler.trim_matches(['"', '\'']).to_ascii_lowercase();
    h.contains("php") && !h.ends_with("php-source")
}

/// Whether a line gives its files to the PHP of the old server.
fn php_handler(directive: &str, rest: &str) -> bool {
    matches!(directive, "sethandler" | "forcetype") && runs_php(rest)
}

/// A physical line without its line ending, and that ending.
fn split_eol(line: &[u8]) -> (&[u8], &[u8]) {
    let end = line
        .strip_suffix(b"\r\n")
        .or_else(|| line.strip_suffix(b"\n"))
        .map_or(line.len(), <[u8]>::len);
    line.split_at(end)
}

/// Whether an `<IfModule>` argument names a module that runs PHP inside the web server; none
/// of them is loaded here, so Apache skips such a section.
pub(super) fn php_module(arg: &str) -> bool {
    let a = arg.trim().trim_matches('"').to_ascii_lowercase();
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let php = |s: &str, tail: &str| {
        s.strip_prefix("php")
            .and_then(|r| r.strip_suffix(tail))
            .is_some_and(digits)
    };
    php(a.strip_prefix("mod_").unwrap_or("-"), ".c")
        || php(&a, "_module")
        || matches!(
            a.as_str(),
            "sapi_apache2.c" | "lsapi_module" | "mod_lsapi.c" | "litespeed" | "mod_litespeed.c"
        )
}

/// A PHP line's setting as `.user.ini` writes it; None when it cannot hold the setting.
fn ini_line(directive: &str, rest: &str) -> Option<(String, String)> {
    let (key, value) = rest.split_once(|c: char| c.is_ascii_whitespace())?;
    let key_ok = key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
    let value = value.trim();
    let quoted = value.len() >= 2
        && b"\"'".contains(&value.as_bytes()[0])
        && value.as_bytes()[0] == value.as_bytes()[value.len() - 1];
    let value = if quoted {
        &value[1..value.len() - 1]
    } else {
        value
    };
    if !key_ok || value.chars().any(char::is_control) {
        return None;
    }
    let written = if directive == "php_flag" {
        match value.to_ascii_lowercase().as_str() {
            "on" | "1" | "true" | "yes" => "On".to_owned(),
            "off" | "0" | "false" | "no" => "Off".to_owned(),
            _ => return None,
        }
    } else if !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:/+-".contains(&b))
    {
        value.to_owned()
    } else if !value.contains('\'') {
        format!("'{value}'")
    } else if !value.contains(['"', '\\', '$']) {
        format!("\"{value}\"")
    } else {
        return None;
    };
    Some((key.to_owned(), written))
}

struct PhpLine {
    first: usize,
    last: usize,
    /// Outside every section but `<IfModule>` ones the source's web server took.
    whole_folder: bool,
    directive: String,
    rest: String,
}

pub(super) fn guard(bytes: &[u8]) -> Outcome {
    let lines: Vec<&[u8]> = bytes.split_inclusive(|b| *b == b'\n').collect();
    // Each open section: whether Apache skips it here, and whether its lines hold for the
    // whole folder at the source.
    let mut open: Vec<(String, bool, bool)> = Vec::new();
    let mut paired = true;
    let mut found: Vec<PhpLine> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let first = i;
        let mut text = String::from_utf8_lossy(split_eol(lines[i]).0).into_owned();
        while text.trim_end().ends_with('\\') && i + 1 < lines.len() {
            text.truncate(text.trim_end().len() - 1);
            i += 1;
            text.push_str(&String::from_utf8_lossy(split_eol(lines[i]).0));
        }
        let last = i;
        i += 1;
        let line = text.trim();
        if let Some(close) = line.strip_prefix("</") {
            let name = close.trim_end_matches('>').trim().to_ascii_lowercase();
            paired &= open.pop().is_some_and(|(n, _, _)| n == name) && line.ends_with('>');
            continue;
        }
        if let Some(section) = line.strip_prefix('<') {
            let inner = section.strip_suffix('>').unwrap_or(section);
            paired &= line.ends_with('>');
            let (name, arg) = inner
                .split_once(|c: char| c.is_ascii_whitespace())
                .unwrap_or((inner, ""));
            let name = name.to_ascii_lowercase();
            let (negated, module) = match arg.trim().strip_prefix('!') {
                Some(m) => (true, m),
                None => (false, arg),
            };
            let if_module = name == "ifmodule";
            let skipped = if_module && !negated && php_module(module);
            let whole_folder = if_module && !negated;
            open.push((name, skipped, whole_folder));
            continue;
        }
        let (word, rest) = line
            .split_once(|c: char| c.is_ascii_whitespace())
            .unwrap_or((line, ""));
        let directive = word.to_ascii_lowercase();
        let ours = DIRECTIVES.contains(&directive.as_str()) || php_handler(&directive, rest);
        if !ours || open.iter().any(|(_, skipped, _)| *skipped) {
            continue;
        }
        found.push(PhpLine {
            first,
            last,
            whole_folder: open.iter().all(|(_, _, whole)| *whole),
            directive,
            rest: rest.trim().to_owned(),
        });
    }
    if found.is_empty() {
        return Outcome::Unchanged;
    }
    if !paired || !open.is_empty() {
        return Outcome::Ambiguous;
    }
    let blank = |n: usize| {
        let t = split_eol(lines[n]).0.trim_ascii();
        t.is_empty() || t.starts_with(b"#")
    };
    let (mut carried, mut not_carried) = (Vec::new(), Vec::new());
    let mut content = Vec::with_capacity(bytes.len() + 64 * found.len());
    let (mut next, mut at) = (0, 0);
    while at < found.len() {
        // A run: PHP lines with only blank and comment lines between them.
        let mut end = at;
        while end + 1 < found.len() && (found[end].last + 1..found[end + 1].first).all(blank) {
            end += 1;
        }
        let (first, last) = (found[at].first, found[end].last);
        for line in &lines[next..first] {
            content.extend_from_slice(line);
        }
        let (text, eol) = split_eol(lines[first]);
        let eol = if eol.is_empty() { b"\n" } else { eol };
        let indent = &text[..text.len() - text.trim_ascii_start().len()];
        content.extend_from_slice(indent);
        content.extend_from_slice(b"<IfModule mod_php.c>");
        content.extend_from_slice(eol);
        for line in &lines[first..=last] {
            content.extend_from_slice(line);
        }
        if split_eol(lines[last]).1.is_empty() {
            content.extend_from_slice(eol);
        }
        content.extend_from_slice(indent);
        content.extend_from_slice(b"</IfModule>");
        content.extend_from_slice(eol);
        for line in found[at..=end]
            .iter()
            .filter(|l| l.directive.starts_with("php_"))
        {
            let key = line.rest.split_ascii_whitespace().next().unwrap_or("");
            let named = format!("{} {key}", line.directive);
            let setting = (line.whole_folder && !line.directive.contains("admin"))
                .then(|| ini_line(&line.directive, &line.rest))
                .flatten();
            match setting {
                Some(setting) => {
                    // Apache takes the last line of a setting.
                    carried.retain(|(k, _)| *k != setting.0);
                    carried.push(setting);
                }
                None if !not_carried.contains(&named) => not_carried.push(named),
                None => {}
            }
        }
        next = last + 1;
        at = end + 1;
    }
    for line in &lines[next..] {
        content.extend_from_slice(line);
    }
    Outcome::Guarded(Guarded {
        content,
        carried,
        not_carried,
    })
}

/// Whether a home path may be PHP code of a site; libraries never rely on short tags.
pub(super) fn is_site_code(rel: &str) -> bool {
    let ext = rel.rsplit_once('.').map_or("", |(_, ext)| ext);
    ["php", "phtml", "inc"]
        .iter()
        .any(|e| ext.eq_ignore_ascii_case(e))
        && !rel.starts_with("mail/")
        && !rel
            .split('/')
            .any(|part| matches!(part, ".trash" | "vendor" | "node_modules"))
}

/// Passes a file on and looks for PHP code that opens with a bare `<?`: a space, a line end,
/// `}` or a control word follows it, never `php`, `=` or `xml`. It also sees a file that an encoder
/// made, by the text it begins with.
pub(super) struct PhpScan<R> {
    inner: R,
    /// The end of what has passed, which may hold the start of a tag.
    tail: Vec<u8>,
    /// The first bytes, up to [`HEAD_LEN`].
    head: Vec<u8>,
    short_tags: bool,
    /// The code signs in to MySQL.
    connects: bool,
    /// The code names the character set of that connection.
    names_charset: bool,
}

const HEAD_LEN: usize = 1024;

pub(crate) const ZEND_GUARD: &str = "Zend Guard";
pub(crate) const IONCUBE: &str = "ionCube";

/// More than the longest text looked for.
const OVERLAP: usize = 32;

impl<R: std::io::Read> PhpScan<R> {
    pub(super) fn new(inner: R) -> Self {
        Self {
            inner,
            tail: Vec::new(),
            head: Vec::new(),
            short_tags: false,
            connects: false,
            names_charset: false,
        }
    }

    pub(super) fn short_tags(&self) -> bool {
        self.short_tags
    }

    /// Whether the code signs in to MySQL, and whether it names a character set for that.
    pub(super) fn connection(&self) -> (bool, bool) {
        (self.connects, self.names_charset)
    }

    /// The encoder that made the file. Code that only asks whether a loader is there is not encoded.
    pub(super) fn encoder(&self) -> Option<&'static str> {
        let has = |text: &str| self.head.windows(text.len()).any(|w| w == text.as_bytes());
        if self.head.starts_with(b"<?php @Zend;") {
            Some(ZEND_GUARD)
        } else if self.head.starts_with(b"<?php //") && has("extension_loaded('ionCube Loader')") {
            Some(IONCUBE)
        } else if has("function_exists('sg_load')") && has("ixed.") {
            Some("SourceGuardian")
        } else {
            None
        }
    }
}

static CONNECTS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)mysqli?_p?connect|new\s+mysqli\b").expect("static pattern"));
static NAMES_CHARSET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)set\s+names|set_charset|set\s+character|character_set_client")
        .expect("static pattern")
});

fn opens_short(text: &[u8]) -> bool {
    text.windows(3).enumerate().any(|(at, w)| {
        w.starts_with(b"<?")
            && (matches!(w[2], b' ' | b'\t' | b'\r' | b'\n' | b'}')
                || [
                    "if", "echo", "foreach", "include", "require", "$", "//", "/*",
                ]
                .iter()
                .any(|word| text[at + 2..].starts_with(word.as_bytes())))
    })
}

impl<R: std::io::Read> std::io::Read for PhpScan<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        let room = HEAD_LEN - self.head.len();
        self.head.extend_from_slice(&buf[..n.min(room)]);
        if n > 0 {
            // Only a text cut by the last read needs the bytes before this one.
            self.tail.extend_from_slice(&buf[..n.min(OVERLAP)]);
            for text in [&self.tail[..], &buf[..n]] {
                self.short_tags = self.short_tags || opens_short(text);
                self.connects = self.connects || CONNECTS.is_match(text);
                self.names_charset = self.names_charset || NAMES_CHARSET.is_match(text);
            }
            if n >= OVERLAP {
                self.tail.clear();
                self.tail.extend_from_slice(&buf[n - OVERLAP..n]);
            } else {
                let extra = self.tail.len().saturating_sub(OVERLAP);
                self.tail.drain(..extra);
            }
        }
        Ok(n)
    }
}

/// A PHP site as the pools of its account see it.
struct PhpSite<'a> {
    /// None where the source names none: the site then runs on this server's default version,
    /// whose pool may be any of them.
    version: Option<&'a str>,
    folders: Vec<&'a str>,
    ini: &'a BTreeMap<String, String>,
}

/// The PHP settings each site needs in its own folder: (document root, setting, value). The sites
/// of an account on one PHP version share a pool, which has the values of one of them, so a value
/// that not every one of them has goes to the `.user.ini` of each site that set it.
fn not_shared(sites: &[PhpSite<'_>]) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for site in sites {
        let one_pool = |d: &&PhpSite<'_>| {
            d.version.is_none() || site.version.is_none() || d.version == site.version
        };
        for (key, value) in site.ini {
            let shared = sites
                .iter()
                .filter(one_pool)
                .all(|d| d.ini.get(key) == Some(value));
            if !shared && php_ini_scope(key) == Some(PhpIniScope::User) {
                let folders = site.folders.iter().map(|f| (*f).to_owned());
                out.extend(folders.map(|f| (f, key.clone(), value.clone())));
            }
        }
    }
    out
}

/// [`not_shared`] of the sites an account has here.
pub(super) fn of_single_sites(sites: &[Domain]) -> Vec<(String, String, String)> {
    let pooled = sites.iter().filter(|d| {
        d.kind != DomainKind::Alias
            && d.site_type == SiteType::Php
            && d.php.handler == PhpHandler::Fpm
    });
    let sites: Vec<PhpSite<'_>> = pooled
        .map(|d| PhpSite {
            version: Some(&d.php.version),
            folders: std::iter::once(&d.doc_root)
                .chain(&d.wildcard_doc_root)
                .map(String::as_str)
                .collect(),
            ini: &d.php.ini,
        })
        .collect();
    not_shared(&sites)
}

/// [`not_shared`] of the sites a plan names, before the account has any here. `ini` answers what
/// a site set at the source over what `server_php` gives every site there; a value no site may set
/// here is left out, as the account's state leaves it out.
pub(super) fn of_planned_sites<'i>(
    domains: &[PlanDomain],
    server_php: &Value,
    ini: impl Fn(&str) -> Option<&'i BTreeMap<String, String>>,
) -> Vec<(String, String, String)> {
    let taken = |d: &PlanDomain| -> BTreeMap<String, String> {
        let version = d.php_version.as_deref().unwrap_or_default();
        let mut set = server_wide(server_php, version, false, MAX_UPLOAD_MB);
        set.extend(ini(&d.name).cloned().unwrap_or_default());
        set.into_iter()
            .filter_map(|one| sanitize_php_ini(&BTreeMap::from([one]), None).ok())
            .flatten()
            .collect()
    };
    let own: Vec<(&PlanDomain, BTreeMap<String, String>)> = domains
        .iter()
        .filter(|d| d.kind != "alias")
        .map(|d| (d, taken(d)))
        .collect();
    let sites: Vec<PhpSite<'_>> = own
        .iter()
        .map(|(d, ini)| PhpSite {
            version: d.php_version.as_deref(),
            folders: d.doc_roots().collect(),
            ini,
        })
        .collect();
    not_shared(&sites)
}

/// The `.user.ini` of a folder with the carried settings added; a setting the file already
/// has keeps its value. None when there is nothing to add.
pub(super) fn merged_user_ini(existing: &[u8], carried: &[(String, String)]) -> Option<Vec<u8>> {
    let has = |key: &str| {
        existing.split(|b| *b == b'\n').any(|line| {
            let line = String::from_utf8_lossy(line);
            line.split_once('=').is_some_and(|(k, _)| k.trim() == key)
        })
    };
    let added: Vec<&(String, String)> = carried.iter().filter(|(k, _)| !has(k)).collect();
    if added.is_empty() {
        return None;
    }
    let mut out = existing.to_vec();
    if !out.is_empty() && !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    out.extend_from_slice(
        b"; PHP settings this folder had on its old server, kept for PHP-FPM by the import\n",
    );
    for (key, value) in added {
        out.extend_from_slice(format!("{key} = {value}\n").as_bytes());
    }
    Some(out)
}

/// Whether a `.user.ini` sets an upload size above `limit_mb`.
fn uploads_above(ini: &[u8], limit_mb: u64) -> bool {
    String::from_utf8_lossy(ini).lines().any(|line| {
        line.split_once('=').is_some_and(|(key, value)| {
            UPLOAD_SIZE_DIRECTIVES.contains(&key.trim())
                && parse_ini_size(value.trim().trim_matches(['"', '\'']))
                    .is_some_and(|bytes| bytes > limit_mb * BYTES_PER_MB)
        })
    })
}

/// Names each `.user.ini` that asks for a larger upload than this server lets in: PHP would take
/// it, but nginx answers it with 413.
pub(super) fn note_large_uploads(read: &mut ReadResult, limit_mb: u64) {
    let files: Vec<&str> = read
        .user_ini
        .iter()
        .filter(|f| uploads_above(&f.body, limit_mb))
        .map(|f| f.rel.as_str())
        .collect();
    if files.is_empty() {
        return;
    }
    let names = clip(&files.join(", "), 400);
    read.note("partial", "php-uploads-limited", format!(
        "{names} ask for larger uploads than this server's limit of {limit_mb} MiB; nginx refuses what is above it"
    ));
}

/// The `config.php` of a Moodle whose new folders carry no set-group-ID bit: its own default has it,
/// and a program of an account may not set that bit here, so Moodle could make no folder.
pub(super) fn moodle_folders(text: &[u8]) -> Option<Vec<u8>> {
    static SAID: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^([ \t]*\$CFG->directorypermissions[ \t]*=[ \t]*0)[1-7]([0-7]{3}[ \t]*;)")
            .expect("static regex")
    });
    static SETUP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^[ \t]*require(?:_once)?[^\n]*/lib/setup\.php").expect("static regex")
    });
    static SETS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^[ \t]*\$CFG->directorypermissions[ \t]*=").expect("static regex")
    });
    let at = SETUP.find(text)?.start();
    if SETS.is_match(text) {
        let here = SAID.replace_all(text, &b"${1}${2}"[..]);
        return (here != text).then(|| here.into_owned());
    }
    let (before, after) = text.split_at(at);
    Some([before, b"$CFG->directorypermissions = 0777;\n", after].concat())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn guarded(text: &str) -> Guarded {
        match guard(text.as_bytes()) {
            Outcome::Guarded(g) => g,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_folders_moodle_makes_get_no_group_bit() {
        let here = |text: &str| {
            moodle_folders(text.as_bytes()).map(|text| String::from_utf8(text).unwrap())
        };
        let setup = "require_once(__DIR__ . '/lib/setup.php');\n";
        let said = |mode: &str| format!("<?php\n$CFG->directorypermissions = {mode};\n{setup}");
        assert_eq!(here(&said("02770")), Some(said("0770")));
        assert_eq!(here(&said("0770")), None);
        let hint = "<?php\n//   $CFG->directorypermissions = 02777;\n";
        assert_eq!(
            here(&format!("{hint}{setup}")),
            Some(format!("{hint}$CFG->directorypermissions = 0777;\n{setup}"))
        );
        assert_eq!(here("<?php $CFG = 1;"), None, "no Moodle");
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn a_php_setting_not_every_site_of_a_pool_has_goes_to_the_sites_that_set_it() {
        let site = |name: &str, kind: &str, version: &str, ini: serde_json::Value| -> Domain {
            serde_json::from_value(json!({
                "id": name, "accountId": "a1", "name": name, "kind": kind,
                "docRoot": format!("/home/bob/{name}"), "siteType": "php", "suspended": false,
                "wildcard": false, "pathQuotaMb": "unlimited",
                "php": { "version": version, "handler": "fpm", "ini": ini,
                    "fpm": xpanel_os::types::FpmSettings::default() }
            }))
            .unwrap()
        };
        let mut wild = site(
            "own.example",
            "addon",
            "8.3",
            json!({ "memory_limit": "300M", "display_errors": "Off", "allow_url_fopen": "Off" }),
        );
        wild.wildcard_doc_root = Some("/home/bob/any".to_owned());
        let sites = [
            site("a.example", "alias", "8.3", json!({})),
            site(
                "main.example",
                "primary",
                "8.3",
                json!({ "display_errors": "Off" }),
            ),
            wild,
            // Alone on its version: its pool has its values.
            site(
                "old.example",
                "addon",
                "7.4",
                json!({ "memory_limit": "64M" }),
            ),
        ];
        let want = |folder: &str| {
            (
                folder.to_owned(),
                "memory_limit".to_owned(),
                "300M".to_owned(),
            )
        };
        assert_eq!(
            of_single_sites(&sites),
            [want("/home/bob/own.example"), want("/home/bob/any")]
        );
        assert_eq!(of_single_sites(&sites[..2]), []);
    }

    #[test]
    fn short_tags_are_found_across_reads_and_not_in_other_openings() {
        let found = |text: &[u8], step: usize| {
            struct Steps<'a>(&'a [u8], usize);
            impl std::io::Read for Steps<'_> {
                fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                    let n = self.1.min(self.0.len()).min(buf.len());
                    buf[..n].copy_from_slice(&self.0[..n]);
                    self.0 = &self.0[n..];
                    Ok(n)
                }
            }
            let mut tags = PhpScan::new(Steps(text, step));
            let mut out = Vec::new();
            std::io::Read::read_to_end(&mut tags, &mut out).unwrap();
            assert_eq!(out, text);
            assert_eq!(tags.connection(), (false, false));
            tags.short_tags()
        };
        for step in [1, 2, 5, 9, 4096] {
            for text in [
                "<html><body class=wide><?\n$db = 'x';",
                "<b><? echo 1 ?>",
                "a long line before it <?if($x){?>",
                "<?require 'top.inc'?>",
                "<?$db = 'x';",
                "<?php if ($a) { ?>x<?}?>",
            ] {
                assert!(found(text.as_bytes(), step), "{step} {text}");
            }
            for text in [
                "<?php echo '<?xml version=\"1.0\"?>';",
                "<?PHP\n?><?= $x ?>",
                "<?xml version=\"1.0\"?>",
                "$open = '<?';",
                "",
            ] {
                assert!(!found(text.as_bytes(), step), "{step} {text}");
            }
        }
        let mut file = PhpScan::new(
            &b"<?php //0046a\nif(!extension_loaded('ionCube Loader')){echo 'x';}\n?>\nHR+cPx"[..],
        );
        std::io::copy(&mut file, &mut std::io::sink()).unwrap();
        assert_eq!(file.encoder(), Some("ionCube"));
        assert!(!file.short_tags());
        for (text, connection) in [
            (
                "<?php $l = mysql_pconnect($h, $u, $p); mysql_query('SELECT 1');",
                (true, false),
            ),
            (
                "<?php $l = new mysqli($h); $l->query(\"SET  NAMES cp1256\");",
                (true, true),
            ),
            ("<?php echo 'new mysqlidump';", (false, false)),
        ] {
            let mut file = PhpScan::new(text.as_bytes());
            std::io::copy(&mut file, &mut std::io::sink()).unwrap();
            assert_eq!(file.connection(), connection, "{text}");
        }
        for (text, encoder) in [
            (
                "<?php @Zend;\n3074;\n/* This is not a text file! */",
                Some(ZEND_GUARD),
            ),
            (
                "<?php\nif(!function_exists('sg_load')){$__f='ixed.'.$__v;}\nreturn sg_load('B1AD');",
                Some("SourceGuardian"),
            ),
            (
                "<?php\n// needs it\nif (!extension_loaded('ionCube Loader')) die('x');",
                None,
            ),
            ("<?php echo '@Zend;';", None),
        ] {
            let mut file = PhpScan::new(text.as_bytes());
            std::io::copy(&mut file, &mut std::io::sink()).unwrap();
            assert_eq!(file.encoder(), encoder, "{text}");
        }
        assert!(is_site_code("public_html/a.PHP"));
        for rel in [
            "public_html/a.html",
            "public_html/vendor/x/a.php",
            "mail/a.php",
            "php",
        ] {
            assert!(!is_site_code(rel), "{rel}");
        }
    }

    #[test]
    fn unguarded_php_lines_go_behind_a_guard_and_into_user_ini() {
        let g = guarded(
            "RewriteEngine On\nphp_value memory_limit 300M\n  PHP_Flag display_errors Off\n\n# uploads\nphp_value upload_max_filesize \"64M\"\nOptions -Indexes\nphp_value auto_prepend_file '/home/bob/public_html/waf.php'",
        );
        assert_eq!(
            String::from_utf8(g.content).unwrap(),
            "RewriteEngine On\n<IfModule mod_php.c>\nphp_value memory_limit 300M\n  PHP_Flag display_errors Off\n\n# uploads\nphp_value upload_max_filesize \"64M\"\n</IfModule>\nOptions -Indexes\n<IfModule mod_php.c>\nphp_value auto_prepend_file '/home/bob/public_html/waf.php'\n</IfModule>\n"
        );
        assert_eq!(
            g.carried,
            pairs(&[
                ("memory_limit", "300M"),
                ("display_errors", "Off"),
                ("upload_max_filesize", "64M"),
                ("auto_prepend_file", "/home/bob/public_html/waf.php"),
            ])
        );
        assert!(g.not_carried.is_empty());
    }

    #[test]
    fn a_handler_of_the_old_servers_php_goes_behind_a_guard() {
        let text = "<FilesMatch \"\\.(php|phtml)$\">\n  SetHandler application/x-httpd-alt-php74___lsphp\n</FilesMatch>\n";
        let g = guarded(text);
        assert_eq!(
            String::from_utf8(g.content).unwrap(),
            "<FilesMatch \"\\.(php|phtml)$\">\n  <IfModule mod_php.c>\n  SetHandler application/x-httpd-alt-php74___lsphp\n  </IfModule>\n</FilesMatch>\n"
        );
        assert!(g.carried.is_empty() && g.not_carried.is_empty());
        for other in [
            "SetHandler none\n",
            "SetHandler application/x-httpd-php-source\n",
            "AddHandler application/x-httpd-ea-php81 .php\n",
            "SetHandler \"proxy:unix:/run/app.sock|http://localhost\"\n",
        ] {
            assert_eq!(guard(other.as_bytes()), Outcome::Unchanged, "{other}");
        }
    }

    #[test]
    fn lines_a_php_module_guard_already_holds_stay_byte_for_byte() {
        for text in [
            "<IfModule mod_php7.c>\n  php_value memory_limit 300M\n</IfModule>\n",
            "<ifmodule php_module>\nphp_flag log_errors on\n</ifmodule>\n",
            "<IfModule lsapi_module>\r\n<IfModule mod_env.c>\r\nphp_value a 1\r\n</IfModule>\r\n</IfModule>\r\n",
            "<IfModule LiteSpeed>\nphp_value a 1\n</IfModule>\n<IfModule mod_php.c>\nphp_value a 1\n</IfModule>\n",
            "# php_value memory_limit 300M\nRewriteEngine On\n",
            "php_values 1\nphpvalue x\n",
            // Unpaired sections matter only when a PHP line is read.
            "<IfModule mod_rewrite.c>\nRewriteEngine On\n",
        ] {
            assert_eq!(guard(text.as_bytes()), Outcome::Unchanged, "{text}");
        }
    }

    #[test]
    fn a_mixed_file_keeps_its_guarded_part_and_its_line_endings() {
        let g = guarded(
            "<IfModule mod_php8.c>\r\nphp_value memory_limit 128M\r\n</IfModule>\r\n\tphp_value memory_limit 300M\r\n<IfModule mod_rewrite.c>\r\n  php_flag short_open_tag on \\\r\n\r\n  RewriteEngine On\r\n</IfModule>\r\n",
        );
        assert_eq!(
            String::from_utf8(g.content).unwrap(),
            "<IfModule mod_php8.c>\r\nphp_value memory_limit 128M\r\n</IfModule>\r\n\t<IfModule mod_php.c>\r\n\tphp_value memory_limit 300M\r\n\t</IfModule>\r\n<IfModule mod_rewrite.c>\r\n  <IfModule mod_php.c>\r\n  php_flag short_open_tag on \\\r\n\r\n  </IfModule>\r\n  RewriteEngine On\r\n</IfModule>\r\n"
        );
        assert_eq!(
            g.carried,
            pairs(&[("memory_limit", "300M"), ("short_open_tag", "On")])
        );
    }

    #[test]
    fn settings_user_ini_cannot_hold_are_guarded_and_named() {
        let g = guarded(
            "php_admin_value open_basedir /home/bob\nphp_admin_flag engine off\n<Files \"x.php\">\nphp_value memory_limit 1G\n</Files>\n<IfModule !mod_php.c>\nphp_value a 1\n</IfModule>\nphp_flag b maybe\nphp_value c it's \"x\"\nphp_value d it's\nphp_value memory_limit 300M\nphp_value memory_limit 512M\n",
        );
        assert_eq!(
            g.carried,
            pairs(&[("d", "\"it's\""), ("memory_limit", "512M")])
        );
        assert_eq!(
            g.not_carried,
            [
                "php_admin_value open_basedir",
                "php_admin_flag engine",
                "php_value memory_limit",
                "php_value a",
                "php_flag b",
                "php_value c",
            ]
        );
        let text = String::from_utf8(g.content).unwrap();
        assert_eq!(text.matches("<IfModule mod_php.c>").count(), 4, "{text}");
        assert!(text.contains("<Files \"x.php\">\n<IfModule mod_php.c>\nphp_value memory_limit 1G\n</IfModule>\n</Files>\n"));
    }

    #[test]
    fn sections_that_do_not_pair_up_leave_the_file_alone() {
        for text in [
            "<IfModule mod_rewrite.c>\nphp_value a 1\n",
            "php_value a 1\n</IfModule>\n",
            "<IfModule mod_php.c>\n<Files x>\n</IfModule>\n</Files>\nphp_value a 1\n",
            "<IfModule mod_rewrite.c\nphp_value a 1\n</IfModule>\n",
        ] {
            assert_eq!(guard(text.as_bytes()), Outcome::Ambiguous, "{text}");
        }
    }

    #[test]
    fn an_existing_user_ini_keeps_its_own_values() {
        let carried = pairs(&[("memory_limit", "300M"), ("display_errors", "Off")]);
        assert_eq!(
            String::from_utf8(merged_user_ini(b"; mine\nmemory_limit = 64M", &carried).unwrap())
                .unwrap(),
            "; mine\nmemory_limit = 64M\n; PHP settings this folder had on its old server, kept for PHP-FPM by the import\ndisplay_errors = Off\n"
        );
        assert_eq!(
            merged_user_ini(b"display_errors=On\r\n memory_limit =1G\r\n", &carried),
            None
        );
        assert_eq!(
            String::from_utf8(merged_user_ini(b"", &carried[..1]).unwrap()).unwrap(),
            "; PHP settings this folder had on its old server, kept for PHP-FPM by the import\nmemory_limit = 300M\n"
        );
    }

    #[test]
    fn a_user_ini_that_asks_for_a_larger_upload_than_the_server_takes_is_named() {
        let file = |rel: &str, body: &str| crate::cpanel_import::UserIniFile {
            rel: rel.to_owned(),
            mode: 0o644,
            mtime: 0,
            body: body.as_bytes().to_vec(),
            made: false,
        };
        let mut read = ReadResult {
            plan: json!({ "warnings": [] }),
            unmapped: Vec::new(),
            certificates: Vec::new(),
            dkim: Default::default(),
            user_ini: vec![
                file(
                    "public_html/.user.ini",
                    "memory_limit = 64M\npost_max_size = '512M'\n",
                ),
                file("public_html/shop/.user.ini", "upload_max_filesize=128M\n"),
                file("public_html/app/.user.ini", "; upload_max_filesize\n"),
            ],
        };
        note_large_uploads(&mut read, 128);
        assert_eq!(read.unmapped.len(), 1);
        assert_eq!(read.plan["warnings"][0]["code"], "php-uploads-limited");
        let said = read.plan["warnings"][0]["message"].as_str().unwrap();
        assert!(
            said.starts_with("public_html/.user.ini ask for larger uploads"),
            "{said}"
        );
        assert!(said.contains("128 MiB"), "{said}");
    }
}
