//! The account `.htaccess` policy: a deliberately bounded per-directory allowlist checked before
//! Apache's own parser sees a candidate, and the plan that moves `php_value`/`php_flag` lines into
//! the domain PHP settings.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::json;
use xpanel_core::{ErrorCode, Result, XpanelError};

pub const MAX_BYTES: usize = 64 * 1024;
const MAX_LINES: usize = 4096;

const DIRECTIVES: [&str; 23] = [
    "rewriteengine",
    "rewritebase",
    "rewritecond",
    "rewriterule",
    "redirect",
    "redirectmatch",
    "errordocument",
    "directoryindex",
    "options",
    "header",
    "requestheader",
    "expiresactive",
    "expiresdefault",
    "expiresbytype",
    "addtype",
    "addcharset",
    "adddefaultcharset",
    "addoutputfilterbytype",
    "require",
    "order",
    "allow",
    "deny",
    "defaulttype",
];
const SECTIONS: [&str; 3] = ["ifmodule", "files", "filesmatch"];
const PRIVACY_MARKERS: [&str; 2] = [
    "# BEGIN xPanel directory-privacy",
    "# END xPanel directory-privacy",
];
const HANDLER_MARKERS: [&str; 2] = ["# BEGIN xPanel handlers", "# END xPanel handlers"];
pub const HANDLERS: [&str; 4] = ["cgi-script", "default-handler", "server-parsed", "type-map"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Issue {
    pub line: usize,
    pub code: &'static str,
    pub message: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    pub valid: bool,
    pub issues: Vec<Issue>,
    pub php_lines: Vec<Issue>,
    pub lines: usize,
}

fn unchanged(code: ErrorCode, message: &str) -> XpanelError {
    let mut e = XpanelError::new(code, message);
    e.detail.insert("stateChanged".to_owned(), json!(false));
    e
}

fn is_control(c: char) -> bool {
    matches!(c as u32, 0x00..=0x08 | 0x0b | 0x0c | 0x0e..=0x1f | 0x7f..=0x9f | 0x2028..=0x202e | 0x2066..=0x2069 | 0xfeff)
}

/// `\r\n`, `\n` and `\r` each end a physical line, as Apache reads them.
pub fn physical_lines(content: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = content;
    loop {
        match rest.find(['\r', '\n']) {
            None => {
                out.push(rest);
                return out;
            }
            Some(i) => {
                out.push(&rest[..i]);
                let skip = if rest[i..].starts_with("\r\n") { 2 } else { 1 };
                rest = &rest[i + skip..];
            }
        }
    }
}

/// Splits Apache arguments without evaluating variables or expressions; `None` on an open quote.
pub fn words(line: &str) -> Option<Vec<String>> {
    let (mut out, mut word, mut quote, mut started) = (Vec::new(), String::new(), None, false);
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == '\\' && matches!(chars.peek(), Some(&n) if n == q || n == '\\') {
                word.push(chars.next().unwrap_or_default());
            } else if c == q {
                quote = None;
            } else {
                word.push(c);
            }
        } else if c == '"' || c == '\'' {
            quote = Some(c);
            started = true;
        } else if c == ' ' || c == '\t' {
            if started {
                out.push(std::mem::take(&mut word));
            }
            word.clear();
            started = false;
        } else {
            word.push(c);
            started = true;
        }
    }
    if quote.is_some() {
        return None;
    }
    if started {
        out.push(word);
    }
    Some(out)
}

fn privacy_line(line: &str) -> bool {
    if line == "AuthType Basic"
        || line == "Require valid-user"
        || crate::directory_privacy::is_section_line(line)
    {
        return true;
    }
    if let Some(name) = line
        .strip_prefix("AuthName \"")
        .and_then(|r| r.strip_suffix('"'))
    {
        return (1..=128).contains(&name.chars().count())
            && !name
                .chars()
                .any(|c| c == '"' || c == '\\' || c.is_control());
    }
    let Some(path) = line
        .strip_prefix("AuthUserFile \"")
        .and_then(|r| r.strip_suffix("/passwd\""))
    else {
        return false;
    };
    let mut parts = path.split('/');
    let (Some(""), Some(home), Some(user), Some(".htpasswds")) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let digits = home.strip_prefix("home").unwrap_or("x");
    let rest: Vec<&str> = parts.collect();
    digits.len() <= 2
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (1..=16).contains(&user.len())
        && user.as_bytes()[0].is_ascii_lowercase()
        && user
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && !rest.is_empty()
        && rest.iter().all(|s| {
            !s.is_empty()
                && *s != "."
                && *s != ".."
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

/// A handler extension the server's own PHP and denied files keep.
pub fn is_system_extension(ext: &str) -> bool {
    let e = ext.to_ascii_lowercase();
    matches!(
        e.as_str(),
        "phtml" | "phar" | "pht" | "phps" | "htaccess" | "htpasswd" | "ini"
    ) || e
        .strip_prefix("php")
        .is_some_and(|d| d.bytes().all(|b| b.is_ascii_digit()))
}

pub fn is_handler_extension(ext: &str) -> bool {
    let b = ext.as_bytes();
    (1..=16).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
}

fn handler_line(line: &str) -> bool {
    if line == "Options +ExecCGI" || line == "Options +IncludesNOEXEC" {
        return true;
    }
    let Some(rest) = line.strip_prefix("AddHandler ") else {
        return false;
    };
    let mut parts = rest.split(' ');
    let handler = parts.next().unwrap_or_default();
    let exts: Vec<&str> = parts.collect();
    HANDLERS.contains(&handler)
        && (1..=16).contains(&exts.len())
        && exts.iter().all(|e| {
            e.strip_prefix('.')
                .is_some_and(|x| is_handler_extension(x) && !is_system_extension(x))
        })
}

fn rewrite_flag(flag: &str) -> bool {
    let f = flag.trim().to_ascii_uppercase();
    matches!(
        f.as_str(),
        "L" | "END" | "NC" | "NE" | "QSA" | "QSD" | "F" | "G" | "R"
    ) || f.strip_prefix("R=").is_some_and(|c| {
        c.len() == 3
            && (b'1'..=b'5').contains(&c.as_bytes()[0])
            && c.bytes().all(|b| b.is_ascii_digit())
    })
}

fn has_scheme(target: &str) -> bool {
    let Some(colon) = target.find(':') else {
        return false;
    };
    let scheme = &target[..colon];
    scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
}

/// Section header `<name ...>` / `</name>`: (closing, lower-cased name).
fn section_head(line: &str) -> Option<(bool, String)> {
    let rest = line.strip_prefix('<')?;
    let (closing, rest) = match rest.strip_prefix('/') {
        Some(r) => (true, r),
        None => (false, rest),
    };
    let name: String = rest
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .collect();
    let next = rest[name.len()..].chars().next();
    (name.starts_with(|c: char| c.is_ascii_alphabetic())
        && matches!(next, Some(c) if c.is_whitespace() || c == '>'))
    .then(|| (closing, name.to_ascii_lowercase()))
}

/// Checks one candidate against the account policy. Limits are errors; rule findings are issues.
pub fn inspect(content: &str) -> Result<Policy> {
    if content.len() > MAX_BYTES {
        return Err(unchanged(
            ErrorCode::LimitExceeded,
            ".htaccess content exceeds 64 KiB",
        ));
    }
    let physical = physical_lines(content);
    if physical.len() > MAX_LINES {
        return Err(unchanged(
            ErrorCode::LimitExceeded,
            ".htaccess content exceeds 4096 lines",
        ));
    }
    let (mut issues, mut php_lines, mut stack) = (Vec::new(), Vec::new(), Vec::<String>::new());
    fn add(issues: &mut Vec<Issue>, line: usize, code: &'static str, message: &'static str) {
        issues.push(Issue {
            line,
            code,
            message,
            key: None,
            value: None,
        });
    }
    if content.chars().any(is_control) {
        add(
            &mut issues,
            1,
            "unsafe_text",
            "Control and bidirectional override characters are not allowed.",
        );
    }
    let (mut logical, mut start, mut privacy, mut handlers) = (String::new(), 1, false, false);
    for (index, raw) in physical.iter().enumerate() {
        if logical.is_empty() {
            start = index + 1;
        }
        match raw.strip_suffix('\\') {
            Some(head) => {
                logical.push_str(head);
                continue;
            }
            None => logical.push_str(raw),
        }
        let owned = std::mem::take(&mut logical);
        let line = owned.trim();
        if PRIVACY_MARKERS.contains(&line) {
            privacy = line == PRIVACY_MARKERS[0];
            continue;
        }
        if privacy {
            if !privacy_line(line) {
                add(
                    &mut issues,
                    start,
                    "directory_privacy",
                    "The directory privacy block may hold only its AuthType, AuthName, AuthUserFile and Require lines.",
                );
            }
            continue;
        }
        if HANDLER_MARKERS.contains(&line) {
            handlers = line == HANDLER_MARKERS[0];
            continue;
        }
        if handlers {
            if !handler_line(line) {
                add(
                    &mut issues,
                    start,
                    "apache_handlers",
                    "The Apache handlers block may hold only reviewed AddHandler mappings and their Options lines.",
                );
            }
            continue;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(tokens) = words(line) else {
            add(
                &mut issues,
                start,
                "quote",
                "An Apache argument has an unterminated quote.",
            );
            continue;
        };
        let name = tokens
            .first()
            .map(|t| t.to_ascii_lowercase())
            .unwrap_or_default();
        if name == "php_value" || name == "php_flag" {
            let value = tokens
                .get(2..)
                .map(|v| v.join(" "))
                .filter(|v| !v.is_empty());
            let entry = Issue {
                line: start,
                code: "php_setting",
                message: "PHP-FPM settings belong in domain PHP configuration, not .htaccess.",
                key: tokens.get(1).cloned(),
                value,
            };
            php_lines.push(entry.clone());
            issues.push(entry);
            continue;
        }
        if line.contains("${") {
            add(
                &mut issues,
                start,
                "config_variable",
                "Apache configuration-variable substitution is not permitted in account files.",
            );
            continue;
        }
        if let Some((closing, kind)) = section_head(line) {
            if !line.ends_with('>') || !SECTIONS.contains(&kind.as_str()) {
                add(
                    &mut issues,
                    start,
                    "section",
                    "This Apache section is not permitted in a per-directory account file.",
                );
                continue;
            }
            if closing {
                if line.to_ascii_lowercase() != format!("</{kind}>")
                    || stack.pop().as_deref() != Some(kind.as_str())
                {
                    add(
                        &mut issues,
                        start,
                        "section_balance",
                        "Apache sections must be correctly nested.",
                    );
                }
                continue;
            }
            if stack.len() >= 8 {
                add(
                    &mut issues,
                    start,
                    "section_depth",
                    "Apache sections may be nested at most 8 levels.",
                );
                continue;
            }
            let args = line[1 + kind.len()..line.len() - 1].trim();
            if args.is_empty()
                || kind != "ifmodule" && args.chars().any(|c| c == '/' || (c as u32) < 0x20)
            {
                add(
                    &mut issues,
                    start,
                    "section_target",
                    "File sections must match file names within this directory.",
                );
            }
            if kind == "ifmodule" {
                let module = args.strip_prefix('!').unwrap_or(args);
                if module.is_empty()
                    || !module
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
                {
                    add(
                        &mut issues,
                        start,
                        "module",
                        "IfModule requires a literal module name.",
                    );
                }
            }
            stack.push(kind);
            continue;
        }
        if !DIRECTIVES.contains(&name.as_str()) {
            add(
                &mut issues,
                start,
                "directive",
                "The directive is not permitted by the account .htaccess policy.",
            );
            continue;
        }
        let arg = |i: usize| tokens.get(i).map(String::as_str).unwrap_or_default();
        if tokens.len() < 2 {
            add(
                &mut issues,
                start,
                "arguments",
                "The directive requires arguments.",
            );
        }
        if name == "options"
            && tokens[1..].iter().any(|v| {
                let l = v.to_ascii_lowercase();
                !(l == "none" || l.strip_prefix(['+', '-']).unwrap_or(&l) == "indexes")
            })
        {
            add(
                &mut issues,
                start,
                "options",
                "Only directory-index visibility may be changed here.",
            );
        }
        if name == "require"
            && !(tokens.len() == 3
                && arg(1).eq_ignore_ascii_case("all")
                && (arg(2).eq_ignore_ascii_case("granted")
                    || arg(2).eq_ignore_ascii_case("denied")))
        {
            add(
                &mut issues,
                start,
                "require",
                "Only literal Require all granted/denied rules are supported here.",
            );
        }
        if name == "rewritecond" && arg(1).eq_ignore_ascii_case("expr") {
            add(
                &mut issues,
                start,
                "rewrite_expression",
                "Configuration expressions are not permitted in account rewrite conditions.",
            );
        }
        if name == "rewriterule" {
            let flags: Vec<&str> = tokens
                .get(3)
                .map(|f| {
                    f.trim_start_matches('[')
                        .trim_end_matches(']')
                        .split(',')
                        .collect()
                })
                .unwrap_or_default();
            if tokens.len() < 3 || tokens.len() > 4 || flags.iter().any(|f| !rewrite_flag(f)) {
                add(
                    &mut issues,
                    start,
                    "rewrite_flags",
                    "Proxy, handler, environment and loop rewrite flags are not permitted here.",
                );
            }
            let target = arg(2).to_ascii_lowercase();
            let redirect = flags.iter().any(|f| {
                let u = f.trim().to_ascii_uppercase();
                u == "R" || u.starts_with("R=")
            });
            if has_scheme(&target)
                && (!(target.starts_with("http://") || target.starts_with("https://")) || !redirect)
            {
                add(
                    &mut issues,
                    start,
                    "rewrite_target",
                    "Absolute rewrite targets require an explicit HTTP redirect flag.",
                );
            }
        }
        if name == "header" || name == "requestheader" {
            let op = if arg(1).eq_ignore_ascii_case("always")
                || arg(1).eq_ignore_ascii_case("onsuccess")
            {
                arg(2)
            } else {
                arg(1)
            };
            let op = op.to_ascii_lowercase();
            if tokens
                .iter()
                .any(|v| v.to_ascii_lowercase().starts_with("expr=") || v.contains("%{"))
                || !matches!(
                    op.as_str(),
                    "set" | "unset" | "append" | "merge" | "add" | "edit" | "edit*"
                )
            {
                add(
                    &mut issues,
                    start,
                    "header_expression",
                    "Only literal header operations are supported here.",
                );
            }
        }
        if name == "addtype" && is_executable_type(arg(1)) {
            add(
                &mut issues,
                start,
                "mime_handler",
                "Executable content handlers cannot be configured in this editor.",
            );
        }
        if name == "addoutputfilterbytype"
            && !(arg(1).eq_ignore_ascii_case("DEFLATE")
                || arg(1).eq_ignore_ascii_case("BROTLI_COMPRESS"))
        {
            add(
                &mut issues,
                start,
                "output_filter",
                "Only the standard compression filters are supported here.",
            );
        }
    }
    if !logical.is_empty() {
        add(
            &mut issues,
            start,
            "continuation",
            "The file ends with an unfinished continuation.",
        );
    }
    if !stack.is_empty() {
        add(
            &mut issues,
            physical.len(),
            "section_balance",
            "An Apache section is not closed.",
        );
    }
    Ok(Policy {
        valid: issues.is_empty(),
        issues,
        php_lines,
        lines: physical.len(),
    })
}

pub fn is_executable_type(mime: &str) -> bool {
    let l = mime.to_ascii_lowercase();
    ["x-httpd", "cgi", "php", "perl", "python", "ruby"]
        .iter()
        .any(|w| l.contains(w))
}

/// The file without its PHP lines and the settings they carried, for the domain PHP writer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhpPlan {
    pub content: String,
    pub settings: BTreeMap<String, String>,
    pub lines: Vec<usize>,
}

pub fn plan_php_migration(content: &str) -> Result<PhpPlan> {
    let fail = |m: &str| Err(unchanged(ErrorCode::Validation, m));
    inspect(content)?;
    let (mut settings, mut lines, mut depth) = (BTreeMap::new(), Vec::new(), 0i32);
    for (index, raw) in physical_lines(content).iter().enumerate() {
        let line = raw.trim();
        if line.ends_with('\\') {
            return fail("continued .htaccess content needs manual review before PHP migration");
        }
        if line.starts_with("</") && line[2..].starts_with(|c: char| c.is_ascii_alphabetic()) {
            depth -= 1;
        } else if line.starts_with('<') && line[1..].starts_with(|c: char| c.is_ascii_alphabetic())
        {
            depth += 1;
        }
        let lower = line.to_ascii_lowercase();
        let php = ["php_value", "php_flag"].iter().any(|p| {
            lower
                .strip_prefix(p)
                .is_some_and(|r| !r.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'))
        });
        if !php {
            continue;
        }
        if depth != 0 {
            return fail("scoped PHP settings cannot be widened to the whole domain");
        }
        let Some(tokens) = words(line) else {
            return fail("PHP setting has invalid quotes");
        };
        let key = tokens.get(1).cloned().unwrap_or_default();
        let key_ok = key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
        if tokens.len() != 3 || !key_ok || settings.contains_key(&key) {
            return fail("PHP migration needs unique literal settings");
        }
        let translated = xpanel_os::web_backend::translate_php_directives(&format!("{line}\n"))?;
        match translated.user_ini.get(&key) {
            Some(v) if translated.dropped.is_empty() && translated.user_ini.len() == 1 => {
                settings.insert(key, v.clone());
                lines.push(index + 1);
            }
            _ => return fail("the PHP setting is not permitted in per-domain configuration"),
        }
    }
    if lines.is_empty() {
        return fail("there are no PHP settings to migrate");
    }
    // Drop the whole records (text and line ending) of the moved lines; every other byte stays.
    let mut updated = String::with_capacity(content.len());
    let (mut rest, mut number) = (content, 1);
    while !rest.is_empty() {
        let end = rest.find(['\r', '\n']).unwrap_or(rest.len());
        let eol = if rest[end..].starts_with("\r\n") {
            2
        } else if end < rest.len() {
            1
        } else {
            0
        };
        if !lines.contains(&number) {
            updated.push_str(&rest[..end + eol]);
        }
        rest = &rest[end + eol..];
        number += 1;
    }
    if !inspect(&updated)?.valid {
        return fail("remaining .htaccess directives require review");
    }
    Ok(PhpPlan {
        content: updated,
        settings,
        lines,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(content: &str) -> Vec<&'static str> {
        inspect(content)
            .unwrap()
            .issues
            .iter()
            .map(|i| i.code)
            .collect()
    }

    #[test]
    fn the_policy_allows_reviewed_lines_and_names_each_refusal() {
        assert!(codes("RewriteEngine On\nRewriteRule ^old$ /new [R=301,L]\nHeader set X-A \"1\"\n<IfModule mod_expires.c>\nExpiresActive On\n</IfModule>\nOptions -Indexes\nRequire all denied\n").is_empty());
        assert!(codes("# BEGIN xPanel directory-privacy\nAuthType Basic\nAuthName \"Area\"\nAuthUserFile \"/home/alice/.htpasswds/public_html/x/passwd\"\nRequire valid-user\n# END xPanel directory-privacy\n").is_empty());
        let block = crate::directory_privacy::render_block("/home/alice", "x", "Area", true);
        let block = block.join("\n");
        assert!(
            codes(&format!(
                "# BEGIN xPanel directory-privacy\n{block}\n# END xPanel directory-privacy\n"
            ))
            .is_empty()
        );
        assert!(codes("# BEGIN xPanel handlers\nOptions +ExecCGI\nAddHandler cgi-script .pl\n# END xPanel handlers\n").is_empty());
        for (text, code) in [
            ("SetHandler x\n", "directive"),
            ("AuthType Basic\n", "directive"),
            ("Options +ExecCGI\n", "options"),
            ("Require ip 1.2.3.4\n", "require"),
            ("RewriteRule ^ http://x [P]\n", "rewrite_flags"),
            ("RewriteRule ^ http://x.example/\n", "rewrite_target"),
            ("RewriteCond expr \"true\"\n", "rewrite_expression"),
            ("Header set X %{HTTP_HOST}e\n", "header_expression"),
            ("AddType application/x-httpd-php .txt\n", "mime_handler"),
            ("<Directory />\n</Directory>\n", "section"),
            ("<Files a/b>\n</Files>\n", "section_target"),
            ("<IfModule x>\n", "section_balance"),
            ("ErrorDocument 404 ${X}\n", "config_variable"),
            ("Header set X \"open\n", "quote"),
            (
                "# BEGIN xPanel handlers\nAddHandler cgi-script .php\n# END xPanel handlers\n",
                "apache_handlers",
            ),
            ("php_value memory_limit 256M\n", "php_setting"),
            ("Redirect 301 / \\", "continuation"),
            ("Header set X \u{202e}\n", "unsafe_text"),
        ] {
            assert!(codes(text).contains(&code), "{text:?} -> {:?}", codes(text));
        }
        assert_eq!(
            inspect(&"#\n".repeat(5000)).unwrap_err().code,
            ErrorCode::LimitExceeded
        );
    }

    #[test]
    fn php_lines_move_out_and_scoped_ones_are_refused() {
        let plan = plan_php_migration("Options -Indexes\r\nphp_value memory_limit 256M\r\nphp_flag display_errors off\r\nHeader set X 1").unwrap();
        assert_eq!(plan.content, "Options -Indexes\r\nHeader set X 1");
        assert_eq!(plan.lines, vec![2, 3]);
        assert_eq!(
            plan.settings.get("memory_limit").map(String::as_str),
            Some("256M")
        );
        assert!(plan.settings.contains_key("display_errors"));
        assert!(
            plan_php_migration("<IfModule x>\nphp_value memory_limit 1M\n</IfModule>\n").is_err()
        );
        assert!(plan_php_migration("Options -Indexes\n").is_err());
    }
}
