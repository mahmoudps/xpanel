//! What a web server's own configuration says of its sites, whichever panel or hand wrote it. A
//! panel's record of a site holds less than the configuration its web server runs, so a reader
//! takes the folder, the PHP version, the certificate and the passwords from here. The rules an
//! `.htaccess` can hold become lines of one, and [`Site::rest`] names every other rule for the
//! review. Built from the nginx, Apache and OpenLiteSpeed documentation and from the files
//! HestiaCP, CyberPanel, aaPanel and DirectAdmin write.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use xpanel_core::Result;

use super::formats::{Walk, join, php_of, under};
use super::{Notice, PhpPool, PlanDomain, clip, re};
use crate::directory_privacy as privacy;
use crate::htaccess_blocks::{Htaccess, SITE_RULES, site_rules};

/// How deep blocks and included files may lie in one another.
const DEPTH: usize = 16;

/// The most directives one site's configuration may hold with its included files.
const DIRECTIVES: usize = 20_000;

/// One directive, with the ones inside its braces or section.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Directive {
    pub(super) name: String,
    pub(super) args: Vec<String>,
    pub(super) inner: Option<Vec<Directive>>,
}

impl Directive {
    fn new(words: Vec<String>, inner: Option<Vec<Directive>>) -> Option<Self> {
        let mut words = words.into_iter();
        Some(Self {
            name: words.next()?,
            args: words.collect(),
            inner,
        })
    }

    pub(super) fn block(&self) -> &[Directive] {
        self.inner.as_deref().unwrap_or_default()
    }

    pub(super) fn arg(&self, at: usize) -> &str {
        self.args.get(at).map_or("", String::as_str)
    }

    /// Whether `line` of a review stands in this section, or in one that this section holds.
    pub(super) fn heads(&self, line: &str) -> bool {
        let inside = |all: &[Self]| all.iter().any(|d| d.heads(line));
        match transparent(self) || self.name == "http" {
            true => inside(self.block()),
            false => self.inner.is_some() && line.starts_with(&self.shown()),
        }
    }

    /// The directive as one line, for the review.
    fn shown(&self) -> String {
        let mut line = self.name.clone();
        for a in self.args.iter().take(told(&self.name)) {
            line.push(' ');
            line.push_str(a);
        }
        clip(&line, 160)
    }
}

/// How many words after a directive's name the review shows: the value of a variable, or of a
/// header a program gets, can be a secret.
fn told(name: &str) -> usize {
    match name.to_ascii_lowercase().as_str() {
        "set"
        | "setenv"
        | "setenvif"
        | "setenvifnocase"
        | "fastcgi_param"
        | "uwsgi_param"
        | "scgi_param"
        | "proxy_set_header"
        | "grpc_set_header"
        | "passenger_env_var"
        | "passenger_set_header" => 1,
        // What to do with the header comes before its name.
        "requestheader" => 2,
        _ => usize::MAX,
    }
}

/// A line of a configuration as the review shows it, without what [`told`] keeps back.
pub(super) fn masked(line: &str) -> String {
    let words: Vec<&str> = line.split_whitespace().collect();
    let end = words.iter().enumerate().find_map(|(at, word)| {
        let begins = at == 0 || word.starts_with('{') || words[at - 1].ends_with(['{', ';', '>']);
        let kept = told(word.trim_start_matches('{'));
        (begins && kept < usize::MAX).then(|| words.len().min(at + 1 + kept))
    });
    end.map_or_else(|| line.to_owned(), |end| words[..end].join(" "))
}

/// The blocks of a file that are open, the file itself at the bottom.
struct Tree {
    open: Vec<(Vec<String>, Vec<Directive>)>,
    /// Blocks deeper than any server's configuration has them, which are not read.
    past: usize,
}

impl Tree {
    fn new() -> Self {
        Self {
            open: vec![(Vec::new(), Vec::new())],
            past: 0,
        }
    }

    fn add(&mut self, all: impl IntoIterator<Item = Directive>) {
        if self.past == 0
            && let Some((_, here)) = self.open.last_mut()
        {
            here.extend(all);
        }
    }

    fn open(&mut self, head: Vec<String>) {
        if self.past > 0 || self.open.len() > DEPTH {
            self.past += 1;
        } else {
            self.open.push((head, Vec::new()));
        }
    }

    fn close(&mut self) {
        if self.past > 0 {
            self.past -= 1;
        } else if self.open.len() > 1
            && let Some((head, inner)) = self.open.pop()
        {
            self.add(Directive::new(head, Some(inner)));
        }
    }

    /// The directives of the file. An unclosed block still says what it holds.
    fn finish(mut self) -> Vec<Directive> {
        self.past = 0;
        while self.open.len() > 1 {
            self.close();
        }
        self.open.pop().map(|(_, all)| all).unwrap_or_default()
    }
}

/// A folder or a whole site that asks for a password.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Guarded {
    /// The path of the site, `/` for all of it; None where the rule names no single folder.
    pub(super) path: Option<String>,
    pub(super) title: String,
    /// The web server's password file.
    pub(super) file: String,
}

/// `mod_rewrite` lines that do here what the rules of one block did, for the visitors that block
/// answered.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Rules {
    names: Vec<String>,
    secure: Option<bool>,
    lines: Vec<String>,
}

/// A site of the web server.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Site {
    pub(super) names: Vec<String>,
    /// Whether it answers HTTPS alone or plain HTTP alone; None for both, or where a port does
    /// not say.
    pub(super) secure: Option<bool>,
    pub(super) root: Option<String>,
    /// Apache gives PHP its document root as it is written, here with `/` at the end. nginx takes
    /// that one away.
    pub(super) root_slash: bool,
    pub(super) php: Option<String>,
    pub(super) cert: Option<String>,
    pub(super) key: Option<String>,
    /// More of its certificates (`cert`) and their keys (`key`), where it picks one by the name a
    /// visitor asks for.
    pub(super) by_name: Vec<(&'static str, String)>,
    /// Every visitor is sent from HTTP to HTTPS.
    pub(super) force_https: bool,
    pub(super) guarded: Vec<Guarded>,
    /// The file names a folder answers with, in order.
    pub(super) index: Vec<String>,
    /// Its web server handed PHP on by itself, with no Apache behind it: it read no `.htaccess`.
    pub(super) alone: bool,
    /// PHP settings the configuration gives this site alone.
    pub(super) php_values: Vec<(String, String)>,
    pub(super) php_pool: PhpPool,
    pub(super) rules: Vec<Rules>,
    /// Other lines an `.htaccess` holds.
    pub(super) lines: Vec<String>,
    /// Each rule that stays behind, as the configuration words it.
    pub(super) rest: Vec<String>,
    /// The ones among them that kept visitors out, whom this server lets in.
    pub(super) open: Vec<String>,
    /// What it hands on to a program of its own server.
    pub(super) proxies: Vec<Proxy>,
    /// What Phusion Passenger runs for it.
    pub(super) passenger: Vec<Passenger>,
    /// Non-root static-file locations whose missing files return 404 instead of reaching a root fallback.
    /// The boolean is true when the location (`=`, `^~`, `~`, `~*`) outranks plain prefix fallbacks.
    pub(super) static_places: Vec<(bool, Vec<String>)>,
    /// Whether a root-level `try_files` falls back to an internal script or path.
    pub(super) has_root_fallback: bool,
}

/// What a configuration tells Phusion Passenger of the application behind one path of a site.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Passenger {
    pub(super) path: String,
    /// Its settings by their names without `Passenger`, in small letters: Apache's
    /// `PassengerAppRoot` and nginx's `passenger_app_root` are both `approot`.
    pub(super) settings: BTreeMap<String, String>,
    pub(super) variables: BTreeMap<String, String>,
}

impl Passenger {
    /// What the lines of one place say, with the sections that count wherever their place does.
    /// None where they turn it off or only tune it.
    pub(super) fn of(block: &[Directive], path: &str) -> Option<Self> {
        fn gather(block: &[Directive], out: &mut Passenger) {
            for d in block {
                match d.name.as_str() {
                    "setenv" | "passenger_env_var" => {
                        let value = d.args.get(1..).unwrap_or_default().join(" ");
                        out.variables.entry(d.arg(0).to_owned()).or_insert(value);
                    }
                    _ if transparent(d) => gather(d.block(), out),
                    name => {
                        let name = name.replace('_', "");
                        if let Some(name) = name.strip_prefix("passenger") {
                            let value = d.args.join(" ");
                            out.settings.entry(name.to_owned()).or_insert(value);
                        }
                    }
                }
            }
        }
        const NAMING: [&str; 7] = [
            "approot",
            "apptype",
            "startupfile",
            "appstartcommand",
            "nodejs",
            "python",
            "ruby",
        ];
        let mut out = Self {
            path: format!("/{}", path.trim_matches('/')),
            ..Self::default()
        };
        gather(block, &mut out);
        let on = match out.settings.get("enabled") {
            Some(said) => said.eq_ignore_ascii_case("on"),
            None => NAMING.iter().any(|n| out.settings.contains_key(*n)),
        };
        on.then_some(out)
    }
}

/// Whether a directive is one of Phusion Passenger's, in Apache's or in nginx's spelling.
fn of_passenger(name: &str) -> bool {
    name.starts_with("passenger")
}

/// A path of a site whose requests go on, as they came, to a program of the same server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Proxy {
    pub(super) path: String,
    /// The port the program answers on, or the path of its socket.
    pub(super) to: String,
    /// Whether the web server sends a file of the site's folder itself before it asks the program.
    pub(super) files_first: bool,
    /// The configuration's own words.
    pub(super) said: String,
}

impl Proxy {
    /// None where another server answers, or where the program is asked for another path than the
    /// visitor.
    fn of(path: &str, target: &str, files_first: bool, said: String) -> Option<Self> {
        let (scheme, rest) = target.split_once("://")?;
        if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "ws") {
            return None;
        }
        let (to, uri) = match rest.strip_prefix("unix:") {
            Some(socket) => socket.split_once([':', '|']).unwrap_or((socket, "")),
            None => {
                let end = rest.find(['/', '$', '%']).unwrap_or(rest.len());
                let (host, port) = rest[..end].rsplit_once(':')?;
                let local = ["127.0.0.1", "localhost", "[::1]", "0.0.0.0"];
                if !local.contains(&host) || port.parse::<u16>().is_err() {
                    return None;
                }
                (port, &rest[end..])
            }
        };
        let bare = |p: &str| p.trim_end_matches('/').to_owned();
        let same = ["", "$request_uri", "%{REQUEST_URI}"].contains(&uri) || bare(uri) == bare(path);
        same.then(|| Self {
            path: format!("/{}", path.trim_matches('/')),
            to: to.to_owned(),
            files_first,
            said,
        })
    }
}

/// What a reader knows of the server a configuration comes from.
pub(super) struct Source<'a> {
    /// The texts an `include` names; None for a file the reader does not have.
    pub(super) include: &'a dyn Fn(&str) -> Option<Vec<String>>,
    /// Whether a `proxy_pass` or a `location` is the panel's own: its Apache behind nginx, its
    /// statistics and error pages.
    pub(super) own: &'a dyn Fn(&Directive) -> bool,
}

enum Token {
    Word(String),
    Open,
    Close,
    End,
}

fn nginx_tokens(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {}
            '#' => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            '{' => out.push(Token::Open),
            '}' => out.push(Token::Close),
            ';' => out.push(Token::End),
            quote @ ('"' | '\'') => {
                let mut word = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        c if c == quote => break,
                        '\\' if chars.peek().is_some_and(|n| *n == quote || *n == '\\') => {
                            // `\\` stays two characters in a regular expression.
                            if chars.peek() == Some(&'\\') {
                                word.push('\\');
                            }
                            word.extend(chars.next());
                        }
                        c => word.push(c),
                    }
                }
                out.push(Token::Word(word));
            }
            first => {
                let mut word = String::from(first);
                while let Some(&c) = chars.peek() {
                    let variable = c == '{' && word.ends_with('$');
                    if c.is_whitespace() || c == ';' || (c == '{' && !variable) {
                        break;
                    }
                    word.push(c);
                    chars.next();
                    if variable {
                        for c in chars.by_ref() {
                            word.push(c);
                            if c == '}' {
                                break;
                            }
                        }
                    }
                }
                out.push(Token::Word(word));
            }
        }
    }
    out
}

/// The directives of an nginx configuration, with the files it includes in their places.
pub(super) fn nginx(text: &str, source: &Source<'_>) -> Vec<Directive> {
    let mut left = DIRECTIVES;
    nginx_at(text, source, 0, &mut left)
}

fn nginx_at(text: &str, source: &Source<'_>, depth: usize, left: &mut usize) -> Vec<Directive> {
    let mut tree = Tree::new();
    let mut words: Vec<String> = Vec::new();
    for token in nginx_tokens(text) {
        if *left == 0 {
            break;
        }
        match token {
            Token::Word(w) => words.push(w),
            Token::End => {
                *left -= 1;
                let Some(d) = Directive::new(std::mem::take(&mut words), None) else {
                    continue;
                };
                if d.name == "include"
                    && depth < DEPTH
                    && !stock_include(d.arg(0))
                    && let Some(texts) = (source.include)(d.arg(0))
                {
                    for text in texts {
                        tree.add(nginx_at(&text, source, depth + 1, left));
                    }
                } else {
                    tree.add([d]);
                }
            }
            Token::Open => {
                *left -= 1;
                tree.open(std::mem::take(&mut words));
            }
            Token::Close => {
                words.clear();
                tree.close();
            }
        }
    }
    tree.finish()
}

/// The `server` blocks of nginx or the `VirtualHost` sections of Apache, wherever they lie.
pub(super) fn hosts(all: &[Directive]) -> Vec<&Directive> {
    let mut out = Vec::new();
    for d in all {
        match d.name.as_str() {
            "server" if d.inner.is_some() => out.push(d),
            "virtualhost" => out.push(d),
            "http" | "ifmodule" | "ifdefine" | "ifversion" | "iffile" => {
                out.extend(hosts(d.block()));
            }
            _ => {}
        }
    }
    out
}

/// The sites of an nginx configuration.
pub(super) fn nginx_sites(text: &str, source: &Source<'_>) -> Vec<Site> {
    let all = nginx(text, source);
    hosts(&all)
        .into_iter()
        .map(|h| one_host(h, source))
        .collect()
}

/// A condition or a target of nginx as `mod_rewrite` words it, or None for a variable it has no
/// word for. `$1` of a rule's own expression is the last condition's group here.
fn variables(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        let (before, tail) = rest.split_at(at);
        // `%` names a server variable here.
        out.push_str(&before.replace('%', "\\%"));
        let tail = &tail[1..];
        let (name, after) = match tail.strip_prefix('{') {
            Some(t) => t.split_once('}')?,
            None => {
                let digit = tail.starts_with(|c: char| c.is_ascii_digit());
                let end = if digit {
                    1
                } else {
                    tail.find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                        .unwrap_or(tail.len())
                };
                tail.split_at(end)
            }
        };
        match name {
            n if n.len() == 1 && n.as_bytes()[0].is_ascii_digit() => {
                out.push('%');
                out.push_str(n);
            }
            "uri" | "document_uri" => out.push_str("%{REQUEST_URI}"),
            "request_uri" => out.push_str("%{REQUEST_URI}"),
            "host" | "http_host" | "server_name" => out.push_str("%{HTTP_HOST}"),
            "scheme" => out.push_str("%{REQUEST_SCHEME}"),
            "request_method" => out.push_str("%{REQUEST_METHOD}"),
            "remote_addr" => out.push_str("%{REMOTE_ADDR}"),
            "http_user_agent" => out.push_str("%{HTTP_USER_AGENT}"),
            "http_referer" => out.push_str("%{HTTP_REFERER}"),
            "http_cookie" => out.push_str("%{HTTP_COOKIE}"),
            "args" | "query_string" => out.push_str("%{QUERY_STRING}"),
            "request_filename" => out.push_str("%{REQUEST_FILENAME}"),
            "document_root" => out.push_str("%{DOCUMENT_ROOT}"),
            _ => return None,
        }
        rest = after;
    }
    out.push_str(&rest.replace('%', "\\%"));
    Some(out)
}

/// A pattern or a target as one argument of an Apache directive.
fn argument(text: &str) -> Option<String> {
    if text.is_empty() || text.contains(['"', '\n', '\r']) || text.ends_with('\\') {
        return None;
    }
    Some(if text.contains(char::is_whitespace) {
        format!("\"{text}\"")
    } else {
        text.to_owned()
    })
}

fn condition(subject: &str, negated: bool, pattern: &str, flags: &str) -> Option<String> {
    let not = if negated { "!" } else { "" };
    let pattern = argument(&format!("{not}{pattern}"))?;
    let flags = if flags.is_empty() {
        String::new()
    } else {
        format!(" [{flags}]")
    };
    Some(format!("RewriteCond {subject} {pattern}{flags}"))
}

const URI: &str = "%{REQUEST_URI}";
const FILE: &str = "%{REQUEST_FILENAME}";
/// A visitor who did not come over HTTPS.
const PLAIN_HTTP: &str = "RewriteCond %{HTTPS} !on";

/// A request no rule has changed yet. An `.htaccess` is read again after each change of the path,
/// where the configuration of a server goes through its rules once.
const FIRST_PASS: &str = "RewriteCond %{ENV:REDIRECT_STATUS} ^$";

/// Whether a rule for the paths of `pattern` would take the path of the site it leads to again.
fn again(pattern: &str, target: &str) -> bool {
    static VARIABLE: OnceLock<Regex> = OnceLock::new();
    let path = target.split('?').next().unwrap_or(target);
    let path = re(&VARIABLE, r"[$%](?:\{[^}]*\}|\w+)").replace_all(path, "x");
    let path = path.trim_start_matches('/');
    // An expression that cannot be tried may take it.
    Regex::new(&format!("(?i){pattern}")).map_or(true, |r| {
        r.is_match(path) || r.is_match(&format!("/{path}"))
    })
}

/// The conditions and the rule after them as lines, or None where a word would break its line.
fn rule_lines(conditions: Vec<String>, rule: String) -> Option<Vec<String>> {
    let mut lines = conditions;
    lines.push(rule);
    let one_line = |l: &String| !l.contains(char::is_control);
    lines.iter().all(one_line).then_some(lines)
}

/// What a redirect does with the visitors it takes.
enum Sends {
    Elsewhere,
    /// Every visitor of the site to its HTTPS side.
    ToHttps,
    /// Some of them: the ones who came over plain HTTP.
    PlainToHttps,
    /// To the address they asked for, for ever: the source had another block or server before it.
    Nowhere,
}

/// Whether an expression takes every path, so that its first group is the path.
fn whole_path(pattern: &str) -> bool {
    // A path a certificate is proven with stays out of a redirect here too.
    let pattern = pattern
        .replace("(?!.well-known)", "")
        .replace("(?!\\.well-known)", "");
    let p = pattern.strip_prefix('^').unwrap_or(&pattern);
    let p = p.strip_suffix('$').unwrap_or(p);
    matches!(
        p,
        "" | "/"
            | ".*"
            | "/.*"
            | "(.*)"
            | "(.+)"
            | "/(.*)"
            | "/(.+)"
            | "/?(.*)"
            | "(/.*)"
            | "(/.+)"
    )
}

/// Whether a visitor of `host` meets the conditions that ask for the site's name.
fn meets(conditions: &[String], host: &str) -> bool {
    let mut group = false;
    for line in conditions {
        let words = apache_words(line);
        let [_, subject, pattern, flags @ ..] = words.as_slice() else {
            continue;
        };
        let named = matches!(subject.as_str(), "%{HTTP_HOST}" | "%{SERVER_NAME}");
        let (not, pattern) = match pattern.strip_prefix('!') {
            Some(p) => (true, p),
            None => (false, pattern.as_str()),
        };
        let met = match pattern.strip_prefix('=') {
            _ if !named => true,
            Some(name) => name.eq_ignore_ascii_case(host) != not,
            None => Regex::new(&format!("(?i){pattern}")).map_or(true, |r| r.is_match(host) != not),
        };
        group |= met;
        if flags.iter().any(|f| f.contains("OR")) {
            continue;
        }
        if !group {
            return false;
        }
        group = false;
    }
    true
}

/// Whether a condition asks for the scheme a visitor came with.
fn asks_scheme(condition: &str) -> bool {
    [
        "{HTTPS}",
        "{SERVER_PORT}",
        "{REQUEST_SCHEME}",
        "X-Forwarded-Proto",
    ]
    .iter()
    .any(|w| condition.contains(w))
}

/// Whether a condition asks only by which address a visitor came, or spares the path a
/// certificate is proven at.
fn asks_address(condition: &str) -> bool {
    asks_scheme(condition)
        || ["{HTTP_HOST}", "{SERVER_NAME}", "well-known"]
            .iter()
            .any(|w| condition.contains(w))
}

/// One of the site's names as an expression over the host a visitor asked for.
fn name_pattern(name: &str) -> String {
    let escaped = |n: &str| regex::escape(n);
    if let Some(p) = name.strip_prefix("~*").or_else(|| name.strip_prefix('~')) {
        format!("(?:{p})")
    } else if let Some(n) = name.strip_prefix("*.") {
        format!(".+\\.{}", escaped(n))
    } else if let Some(n) = name.strip_prefix('.') {
        format!("(?:.+\\.)?{}", escaped(n))
    } else if let Some(n) = name.strip_suffix(".*") {
        format!("{}\\..+", escaped(n))
    } else {
        escaped(name)
    }
}

/// `ErrorDocument` for a page of the site, where Apache knows the code.
fn error_line(code: &str, page: &str) -> Option<String> {
    let known = matches!(
        code.parse().ok()?,
        400..=417 | 421..=424 | 426 | 428 | 429 | 431 | 451 | 500..=508 | 510 | 511
    );
    let plain = page.starts_with('/')
        && !page.contains(|c: char| matches!(c, '$' | '"') || c.is_whitespace() || c.is_control());
    (known && plain).then(|| format!("ErrorDocument {code} {page}"))
}

/// Whether an expression names only files whose name starts with a dot, which this server
/// answers to nobody, and the two texts panels refuse beside them.
fn dot_files(pattern: &str) -> bool {
    let start = pattern.strip_prefix('^').unwrap_or(pattern);
    let name = start.strip_prefix('/').unwrap_or(start);
    if name.len() == pattern.len() {
        return false;
    }
    let (list, grouped) = match name.strip_prefix('(') {
        Some(l) => (l.strip_prefix("?:").unwrap_or(l), true),
        None => (name, false),
    };
    let mut names = vec![String::new()];
    let mut depth = 0;
    let mut chars = list.chars();
    while let Some(c) = chars.next() {
        match c {
            '(' => depth += 1,
            // The end of the list: another one after it is no part of it.
            ')' if depth == 0 => {
                if !grouped || chars.any(|c| c == '|') {
                    return false;
                }
                break;
            }
            ')' => depth -= 1,
            '|' if depth == 0 => {
                names.push(String::new());
                continue;
            }
            _ => {}
        }
        names.last_mut().expect("one name").push(c);
    }
    names.iter().all(|n| {
        let text = n.replace('\\', "");
        n.starts_with("\\.") || matches!(text.trim_end_matches('$'), "LICENSE" | "README.md")
    })
}

/// The conditions of `if (...)`.
fn if_conditions(args: &[String]) -> Option<Vec<String>> {
    let text = args.join(" ");
    let text = text.trim();
    let text = text.strip_prefix('(')?.strip_suffix(')')?.trim();
    let mut words = text.splitn(3, char::is_whitespace).map(str::trim);
    let (first, second) = (words.next()?, words.next());
    let test = first.trim_start_matches('!');
    if matches!(test, "-e" | "-f" | "-d") {
        let not = first.starts_with('!');
        let subject = variables(&args_after(text, first))?;
        let one = |t: &str, flags: &str| condition(&subject, not, t, flags);
        return Some(match (test, not) {
            ("-e", true) => vec![one("-f", "")?, one("-d", "")?],
            ("-e", false) => vec![one("-f", "OR")?, one("-d", "")?],
            (t, _) => vec![one(t, "")?],
        });
    }
    let subject = variables(first)?;
    if !first.starts_with('$') || subject.contains(char::is_whitespace) {
        return None;
    }
    let operator = second?;
    let value = args_after(&args_after(text, first), operator);
    let value = value.trim_matches(['"', '\'']);
    let negated = operator.starts_with('!');
    let (pattern, flags) = match operator.trim_start_matches('!') {
        "=" => (format!("^{}$", regex::escape(value)), ""),
        "~" => (value.to_owned(), ""),
        "~*" => (value.to_owned(), "NC"),
        _ => return None,
    };
    Some(vec![match first {
        "$request_uri" | "${request_uri}" => asked(negated, &pattern, flags)?,
        _ => condition(&subject, negated, &pattern, flags)?,
    }])
}

/// What a visitor asked for, with its query and before it is decoded.
const ASKED: &str = "%{THE_REQUEST}";

/// A condition on the address a visitor asked for, which Apache has as one text in the first line
/// of the request alone. A pattern that line cannot be held against is tried on the path, unless
/// it speaks of the query. One with a group stays there too: a target cannot take a group that may
/// hold a query.
fn asked(negated: bool, pattern: &str, flags: &str) -> Option<String> {
    let query = pattern.contains("\\?");
    let group = pattern.replace("(?", "").replace("\\(", "").contains('(');
    match request_line(pattern).filter(|_| query || !group) {
        Some(line) => condition(ASKED, negated, &line, flags),
        None if query => None,
        None => condition(URI, negated, pattern, flags),
    }
}

/// An expression over an address as one over the line `GET <address> HTTP/1.1`. None for one with
/// an anchor in its middle, or with a choice that one of its anchors belongs to a part of.
fn request_line(pattern: &str) -> Option<String> {
    let (start, body) = match pattern.strip_prefix('^') {
        Some(body) => (true, body),
        None => (false, pattern),
    };
    let (end, body) = match body.strip_suffix('$') {
        Some(b) if !b.ends_with('\\') => (true, b),
        _ => (false, body),
    };
    let (mut depth, mut list, mut choice) = (0, false, false);
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            ']' => list = false,
            _ if list => {}
            '[' => {
                list = true;
                // A bracket or `^` right after it belongs to the list.
                let rest = chars.as_str();
                let skip = rest.starts_with('^') as usize;
                let skip = skip + usize::from(rest[skip..].starts_with(']'));
                chars = rest[skip..].chars();
            }
            '(' => depth += 1,
            ')' => depth -= 1,
            '|' => choice |= depth == 0,
            '^' | '$' => return None,
            _ => {}
        }
    }
    let body = match choice {
        true if start || end => return None,
        true => format!("(?:{body})"),
        false => body.to_owned(),
    };
    let before = if start { "" } else { "\\S*" };
    let after = if end { "" } else { "\\S*" };
    Some(format!("^\\S+\\s{before}{body}{after}\\sHTTP/"))
}

/// What follows the word `first` in `text`.
fn args_after(text: &str, first: &str) -> String {
    text.trim_start()
        .strip_prefix(first)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

/// Whether `if (...)` holds for a visitor who did not come over HTTPS.
fn if_plain_http(args: &[String]) -> bool {
    let text: String = args.concat().replace(['(', ')', '"', '\'', ' '], "");
    matches!(
        text.as_str(),
        "$server_port!~443"
            | "$server_port!=443"
            | "$server_port=80"
            | "$scheme=http"
            | "$scheme!=https"
            | "$https!=on"
    )
}

/// The path a `location` answers.
enum Place<'a> {
    Exact(&'a str),
    Prefix(&'a str),
    Pattern(&'a str, bool),
    Named(&'a str),
}

impl<'a> Place<'a> {
    fn of(d: &'a Directive) -> Self {
        match (d.arg(0), d.arg(1)) {
            ("=", p) => Self::Exact(p),
            ("^~", p) => Self::Prefix(p),
            ("~", p) => Self::Pattern(p, false),
            ("~*", p) => Self::Pattern(p, true),
            (p, _) if p.starts_with('@') => Self::Named(p),
            (p, _) => match p.strip_prefix("~*").or_else(|| p.strip_prefix('~')) {
                Some(pattern) => Self::Pattern(pattern, p.starts_with("~*")),
                None => match p.strip_prefix('=') {
                    Some(p) => Self::Exact(p),
                    None => Self::Prefix(p.strip_prefix("^~").unwrap_or(p)),
                },
            },
        }
    }

    /// What a request's path must match, or None when no expression can say it.
    fn conditions(&self) -> Option<Vec<String>> {
        match self {
            Self::Prefix("/") => Some(Vec::new()),
            _ => Some(vec![self.test(false)?]),
        }
    }

    /// The condition on a request's path that holds here, or `elsewhere`.
    fn test(&self, elsewhere: bool) -> Option<String> {
        self.test_or(elsewhere, false)
    }

    /// The same, where `or` says that the next condition will do as well.
    fn test_or(&self, elsewhere: bool, or: bool) -> Option<String> {
        let (pattern, any_case) = match self {
            Self::Exact(p) => (format!("^{}$", regex::escape(p)), false),
            Self::Prefix(p) => (format!("^{}", regex::escape(p)), false),
            Self::Pattern(p, any_case) => ((*p).to_owned(), *any_case),
            Self::Named(_) => return None,
        };
        let flags = match (any_case, or) {
            (true, true) => "NC,OR",
            (true, false) => "NC",
            (false, true) => "OR",
            (false, false) => "",
        };
        condition(URI, elsewhere, &pattern, flags)
    }

    /// Conditions that leave out the requests this place would match and another location of
    /// `block` answers: a longer path below it and, for the whole site, every expression. An
    /// expression comes after every exact path, `location = /index.php` beside `location ~ \.php$`.
    fn others(&self, d: &'a Directive, block: &'a [Directive]) -> Option<Vec<String>> {
        let here = match self {
            Self::Prefix(here) => here,
            Self::Pattern(p, any_case) => {
                let own = RegexBuilder::new(p).case_insensitive(*any_case).build();
                let exact = block.iter().filter(|x| x.name == "location").map(Self::of);
                return exact
                    .filter(|x| match x {
                        // What cannot be read here may match.
                        Self::Exact(path) => own.as_ref().map_or(true, |own| own.is_match(path)),
                        _ => false,
                    })
                    .map(|x| x.test(true))
                    .collect();
            }
            Self::Exact(_) | Self::Named(_) => return Some(Vec::new()),
        };
        let whole = *here == "/";
        let within = if whole { d.block() } else { &[] };
        block
            .iter()
            .chain(within)
            .filter(|x| x.name == "location" && !std::ptr::eq(*x, d))
            .map(Place::of)
            .filter(|p| match p {
                _ if p.hidden_files() => false,
                Self::Exact(q) | Self::Prefix(q) => q != here && q.starts_with(here),
                Self::Pattern(..) => whole,
                Self::Named(_) => false,
            })
            .map(|p| p.test(true))
            .collect()
    }

    /// The one folder it names, for a password that covers it.
    fn folder(&self) -> Option<String> {
        static FOLDER: OnceLock<Regex> = OnceLock::new();
        let path = match self {
            Self::Prefix(p) => p,
            // aaPanel writes `^/admin*` for the folder `/admin`.
            Self::Pattern(p, _) => {
                let found = re(
                    &FOLDER,
                    r"^\^((?:/[A-Za-z0-9_-]+(?:\\?\.[A-Za-z0-9_-]+)*)+)/?(?:\*|\.\*|\(/\|\$\)|\(\.\*\))?\$?$",
                )
                .captures(p)?;
                return Some(found[1].replace('\\', ""));
            }
            Self::Exact(_) | Self::Named(_) => return None,
        };
        Some(match path.trim_end_matches('/') {
            "" => "/".to_owned(),
            p => p.to_owned(),
        })
    }

    /// After the rules of the server itself (0): exact paths, expressions in their order, then the
    /// longest prefix, the order in which nginx chooses a location.
    fn rank(&self) -> (u8, usize) {
        match self {
            Self::Exact(_) => (1, 0),
            Self::Pattern(..) => (2, 0),
            Self::Prefix(p) => (3, usize::MAX - p.len()),
            Self::Named(_) => (4, 0),
        }
    }

    /// Files whose name starts with a dot, which this server answers to nobody.
    fn hidden_files(&self) -> bool {
        match self {
            Self::Pattern(p, _) => p.starts_with("\\.well-known") || dot_files(p),
            Self::Prefix(p) | Self::Exact(p) => p.starts_with("/."),
            Self::Named(_) => false,
        }
    }
}

/// Directives that say how nginx works and nothing a visitor of the site could miss.
fn quiet(name: &str) -> bool {
    // Who asks for a visitor's certificate lets nobody in without one.
    if name == "ssl_verify_client" {
        return false;
    }
    matches!(
        name,
        "listen"
            | "access_log"
            | "error_log"
            | "log_not_found"
            | "log_subrequest"
            | "charset"
            | "expires"
            | "etag"
            | "if_modified_since"
            | "http2"
            | "http3"
            | "quic_retry"
            | "keepalive_timeout"
            | "keepalive_requests"
            | "reset_timedout_connection"
            | "send_timeout"
            | "sendfile"
            | "aio"
            | "directio"
            | "tcp_nopush"
            | "tcp_nodelay"
            | "types"
            | "default_type"
            | "merge_slashes"
            | "server_tokens"
            | "server_name_in_redirect"
            | "port_in_redirect"
            | "absolute_redirect"
            | "disable_symlinks"
            | "recursive_error_pages"
            | "resolver"
            | "resolver_timeout"
            | "internal"
            | "satisfy"
            | "set"
            | "break"
            | "chunked_transfer_encoding"
            | "underscores_in_headers"
    ) || [
        "ssl_",
        "gzip",
        "brotli",
        "zstd",
        "open_file_cache",
        "client_body_",
        "client_header_",
        "large_client_header",
        "fastcgi_",
        "proxy_",
        "uwsgi_",
        "postpone_",
        "output_buffers",
    ]
    .iter()
    .any(|start| name.starts_with(start))
}

/// The variables every nginx hands to PHP, which this server sets itself.
fn stock_param(name: &str) -> bool {
    name.starts_with("HTTP_")
        || matches!(
            name,
            "QUERY_STRING"
                | "REQUEST_METHOD"
                | "CONTENT_TYPE"
                | "CONTENT_LENGTH"
                | "SCRIPT_NAME"
                | "SCRIPT_FILENAME"
                | "REQUEST_URI"
                | "DOCUMENT_URI"
                | "DOCUMENT_ROOT"
                | "SERVER_PROTOCOL"
                | "REQUEST_SCHEME"
                | "HTTPS"
                | "GATEWAY_INTERFACE"
                | "SERVER_SOFTWARE"
                | "REMOTE_ADDR"
                | "REMOTE_PORT"
                | "REMOTE_USER"
                | "SERVER_ADDR"
                | "SERVER_PORT"
                | "SERVER_NAME"
                | "REDIRECT_STATUS"
                | "PATH_INFO"
                | "PATH_TRANSLATED"
        )
}

/// `SetEnv` for a variable of the site's own programs. The two PHP itself reads would change the
/// limits this server sets for the site.
fn variable_line(name: &str, value: &str) -> Option<String> {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let of_php = matches!(name, "PHP_VALUE" | "PHP_ADMIN_VALUE");
    let plain = !name.is_empty() && !of_php && name.chars().all(word);
    let kept = !value.contains(|c: char| matches!(c, '"' | '\\' | '$') || c.is_control());
    (plain && kept).then(|| format!("SetEnv {name} \"{value}\""))
}

/// The line for the character set a configuration names for pages that name none. `off` is so here.
pub(super) fn charset_line(name: &str) -> Option<String> {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-_.:+".contains(&b);
    let named = !name.is_empty() && name.bytes().all(plain) && !name.eq_ignore_ascii_case("off");
    named.then(|| format!("AddDefaultCharset {name}"))
}

/// Whether an `add_header` tells of nginx's own work only.
fn header_of_nginx(d: &Directive) -> bool {
    let value = d.arg(1);
    d.name == "add_header"
        && (["$upstream_", "$srcache_", "$skip_cache", "$proxy_cache"]
            .iter()
            .any(|v| value.contains(v))
            // How long a browser keeps a file, which a page of its own can say of itself.
            || d.arg(0).eq_ignore_ascii_case("cache-control")
                && !["no-store", "private"].iter().any(|w| value.contains(w)))
}

/// The endings `css|js|png` of a `location ~* \.(css|js|png)$`, which stands for every such file.
fn file_endings(said: &str) -> Option<String> {
    let pattern = said.strip_prefix("location ~")?;
    let (before, ends) = pattern.trim_start_matches('*').rsplit_once(r"\.(")?;
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '|';
    let ends = ends.strip_suffix(")$")?;
    let any_case = if pattern.starts_with('*') { "?i:" } else { "" };
    (matches!(before.trim(), "" | "^.+" | "^.*" | ".*") && ends.chars().all(plain))
        .then(|| format!("{any_case}{ends}"))
}

/// A header of every answer as a line of an `.htaccess`, or None where a word would not stay one.
fn header_line(name: &str, value: &str) -> Option<String> {
    let token = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    let plain = !name.is_empty()
        && name.chars().all(token)
        && !value.contains(|c: char| matches!(c, '"' | '%' | '\\' | '$') || c.is_control());
    plain.then(|| format!("Header always set {name} \"{value}\""))
}

/// Whether the `listen` lines of a block name HTTPS alone or plain HTTP alone.
fn listens(block: &[Directive]) -> Option<bool> {
    let mut found = block.iter().filter(|d| d.name == "listen").map(|d| {
        let port = d.arg(0).rsplit(':').next().unwrap_or_default();
        match port {
            _ if d.args.iter().any(|a| a == "ssl" || a == "quic") => Some(true),
            "443" => Some(true),
            "80" => Some(false),
            _ => None,
        }
    });
    let first = found.next()??;
    found.all(|other| other == Some(first)).then_some(first)
}

/// The files every nginx keeps for PHP and media types.
fn stock_include(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    [
        "fastcgi",
        "proxy_params",
        "proxy.conf",
        "mime.types",
        "enable-php",
        "pathinfo",
        "phpmyadmin.inc",
        "phppgadmin.inc",
        "options-ssl-nginx",
        "ssl-params",
        "snakeoil",
    ]
    .iter()
    .any(|start| name.starts_with(start))
}

const PASSES_SIGN_IN: &str = "CGIPassAuth On";

struct Nginx<'a> {
    site: Site,
    source: &'a Source<'a>,
    /// The `@name` blocks a `try_files` can end in.
    named: Vec<(&'a str, &'a [Directive])>,
    /// The rewrite rules with the place each one has.
    rules: Vec<((u8, usize), Vec<String>)>,
    /// The PHP versions of folders that name their own.
    folder_php: Vec<(String, String)>,
}

/// Where a directive stands.
#[derive(Clone)]
struct At<'a> {
    /// `location ...` as the configuration words it, empty in the `server` block.
    said: String,
    folder: Option<String>,
    rank: (u8, usize),
    /// None when no expression can say which requests come here.
    conditions: Option<Vec<String>>,
    /// Conditions that leave out what another location answers.
    others: Option<Vec<String>>,
    root: Option<&'a str>,
    /// The path of the site this place lies in, unless that is the whole site.
    inside: Option<String>,
}

impl At<'_> {
    /// The path of the site all of whose requests come here, longer paths of its own aside.
    fn path(&self) -> Option<&str> {
        let whole = self.said.is_empty() || self.rank.0 == 3;
        self.folder.as_deref().filter(|_| whole)
    }
}

fn nginx_site(block: &[Directive], source: &Source<'_>) -> Site {
    let names = block.iter().filter(|d| d.name == "server_name");
    let mut n = Nginx {
        site: Site {
            names: names.flat_map(|d| d.args.iter().cloned()).collect(),
            secure: listens(block),
            ..Site::default()
        },
        source,
        named: Vec::new(),
        rules: Vec::new(),
        folder_php: Vec::new(),
    };
    for d in block.iter().filter(|d| d.name == "location") {
        if let Place::Named(name) = Place::of(d) {
            n.named.push((name, d.block()));
        }
    }
    let at = At {
        said: String::new(),
        folder: Some("/".to_owned()),
        rank: (0, 0),
        conditions: Some(Vec::new()),
        others: Some(Vec::new()),
        root: block
            .iter()
            .find(|d| d.name == "root")
            .map(|d| d.args.first().map_or("", String::as_str)),
        inside: None,
    };
    let index = block.iter().rev().find(|d| d.name == "index");
    n.site.index = index.map_or(Vec::new(), |d| d.args.clone());
    n.block(block, &at, 0);
    n.rules.sort_by_key(|(rank, _)| *rank);
    let mut site = n.site;
    for (folder, php) in n.folder_php {
        if site.php.as_ref().is_some_and(|own| *own != php) {
            site.rest.push(format!("{folder} runs PHP {php}"));
        } else {
            site.php = Some(php);
        }
    }
    site.push_rules(n.rules.into_iter().flat_map(|(_, lines)| lines));
    site.rest.dedup();
    // A place that asks nobody else for its paths sends files.
    let sends = block.iter().any(|d| {
        let place = Place::of(d);
        let whole = matches!(place, Place::Prefix("/") | Place::Named(_));
        d.name == "location" && !whole && !place.hidden_files() && !passes(d)
    });
    for proxy in site.proxies.iter_mut().filter(|p| p.path == "/") {
        proxy.files_first |= sends;
    }
    site
}

impl<'a> Nginx<'a> {
    fn rest(&mut self, at: &At<'_>, what: &str) {
        let line = if at.said.is_empty() {
            what.to_owned()
        } else {
            format!("{}: {what}", at.said)
        };
        if !self.site.rest.contains(&line) {
            self.site.rest.push(line);
        }
    }

    fn php(&mut self, at: &At<'_>, version: Option<String>) {
        match (&at.inside, version) {
            (Some(folder), Some(php)) => self.folder_php.push((folder.clone(), php)),
            (None, Some(php)) if self.site.php.is_none() => self.site.php = Some(php),
            _ => {}
        }
    }

    /// nginx hands a visitor's `Authorization` to PHP, and Apache keeps it back unless told.
    fn sign_in(&mut self, at: &At<'_>) {
        if at.inside.is_none() && !self.site.lines.iter().any(|l| l == PASSES_SIGN_IN) {
            self.site.lines.push(PASSES_SIGN_IN.to_owned());
        }
    }

    /// Adds one rule for the requests that come to `at`, or names `d` for the review.
    fn rule(
        &mut self,
        at: &At<'_>,
        more: Option<Vec<String>>,
        rule: Option<String>,
        d: &Directive,
    ) {
        // A path without a file of its own is no picture or script another location sends.
        let missing = |m: &String| m.starts_with("RewriteCond %{REQUEST_FILENAME} !");
        let others = match &more {
            Some(more) if more.iter().any(missing) => Some(Vec::new()),
            _ => at.others.clone(),
        };
        let lines = match (&at.conditions, others, more, rule) {
            (Some(place), Some(others), Some(more), Some(rule)) => {
                rule_lines([place.clone(), others, more].concat(), rule)
            }
            _ => None,
        };
        match lines {
            Some(lines) => self.rules.push((at.rank, lines)),
            None => self.rest(at, &d.shown()),
        }
    }

    /// A request that goes on to another program: one of this server, or a line for the review.
    fn pass(&mut self, d: &Directive, at: &At<'_>, files_first: bool, place: String) {
        let said = if place.is_empty() {
            d.shown()
        } else {
            format!("{place}: {}", d.shown())
        };
        // Only a path, and no expression, names all the requests that come to it.
        let proxy = at
            .path()
            .filter(|_| d.name == "proxy_pass")
            .and_then(|path| Proxy::of(path, d.arg(0), files_first, said.clone()));
        match proxy {
            Some(proxy) => self.site.proxies.push(proxy),
            None => self.site.rest.push(said),
        }
    }

    fn block(&mut self, block: &'a [Directive], at: &At<'a>, depth: usize) {
        if depth > DEPTH {
            return;
        }
        self.addresses(block, at);
        self.password(block, at);
        let runs = at.path().and_then(|path| Passenger::of(block, path));
        if let Some(runs) = runs {
            self.site.runs(runs);
        }
        if let Some(d) = block.iter().find(|d| d.name == "internal") {
            // A request of the server itself comes here with the status of the one before it.
            let outside = FIRST_PASS.to_owned();
            let rule = "RewriteRule ^ - [R=404,L]".to_owned();
            self.rule(at, Some(vec![outside]), Some(rule), d);
        }
        let refused = block
            .iter()
            .any(|d| d.name == "deny" && d.arg(0) == "all" || d.name == "return");
        for d in block {
            let own_file = at.said.is_empty();
            match d.name.as_str() {
                "server_name" => {}
                "root" if own_file => self.site.root = d.args.first().cloned(),
                "root" | "alias" => {
                    let same =
                        |a: &str, b: &str| a.trim_end_matches('/') == b.trim_end_matches('/');
                    let root = at.root.or(self.site.root.as_deref());
                    match root {
                        // nginx in front of Apache names the folder for the files it sends itself.
                        None if d.name == "root" => self.site.root = d.args.first().cloned(),
                        Some(r) if d.name == "root" && same(r, d.arg(0)) => {}
                        _ => self.rest(at, &d.shown()),
                    }
                }
                "ssl_certificate" if own_file => self.site.cert = d.args.first().cloned(),
                "ssl_certificate_key" if own_file => self.site.key = d.args.first().cloned(),
                "index" if own_file => {}
                "index" if at.folder.as_deref() == Some("/") => self.site.index = d.args.clone(),
                "index" if self.site.answers_with(&d.args) => {}
                "allow" | "deny" | "auth_basic" | "auth_basic_user_file" => {}
                "charset" if own_file => self.site.lines.extend(charset_line(d.arg(0))),
                "fastcgi_pass" => {
                    self.site.alone = true;
                    self.php(at, d.args.iter().find_map(|a| php_of(a)));
                    self.sign_in(at);
                }
                "fastcgi_param" if stock_param(d.arg(0)) => {}
                // What one folder's programs get is no setting of the site.
                "fastcgi_param" if at.inside.is_some() => self.rest(at, &d.shown()),
                "fastcgi_param" if matches!(d.arg(0), "PHP_VALUE" | "PHP_ADMIN_VALUE") => {
                    self.php_values(d.arg(1));
                }
                "fastcgi_param" => {
                    let start = format!("SetEnv {} ", d.arg(0));
                    let line = variable_line(d.arg(0), d.arg(1));
                    let set = self.site.lines.iter().find(|l| l.starts_with(&start));
                    match (line, set) {
                        (Some(line), None) => self.site.lines.push(line),
                        (Some(line), Some(set)) if line == *set => {}
                        _ => self.rest(at, &d.shown()),
                    }
                }
                "include" => {
                    let php = d.args.first().and_then(|a| enabled_php(a));
                    if php.is_some() {
                        self.sign_in(at);
                    }
                    self.php(at, php);
                    if !stock_include(d.arg(0)) {
                        self.rest(at, &d.shown());
                    }
                }
                "proxy_pass" | "grpc_pass" | "uwsgi_pass" | "scgi_pass" | "memcached_pass" => {
                    if !(self.source.own)(d) {
                        self.pass(d, at, false, at.said.clone());
                    }
                }
                "error_page" => self.error_page(d, at),
                "add_header" => self.header(d, at),
                "return" => self.answer(d, at, Vec::new()),
                "rewrite" => self.rewrite(d, at, Vec::new()),
                "try_files" => self.try_files(d, at),
                "valid_referers" => {}
                "if" => self.condition(d, at),
                "location" => {
                    let place = Place::of(d);
                    let named = matches!(place, Place::Named(_));
                    if named || (self.source.own)(d) || (place.hidden_files() && !passes(d)) {
                        continue;
                    }
                    // An expression inside another location takes paths of that one alone.
                    let conditions = match (&place, &at.conditions) {
                        (Place::Pattern(..), outer) => outer
                            .clone()
                            .zip(place.conditions())
                            .map(|(outer, own)| [outer, own].concat()),
                        _ => place.conditions(),
                    };
                    let others = place.others(d, block);
                    let beats_subfallback = matches!(place, Place::Exact(_) | Place::Pattern(..))
                        || d.arg(0) == "^~"
                        || d.arg(0).starts_with("^~");
                    if static_location(&place, d, at.root.or(self.site.root.as_deref()))
                        && let (Some(place_conds), Some(other_conds)) = (&conditions, &others)
                        && !place_conds.is_empty()
                    {
                        let conds = [place_conds.clone(), other_conds.clone()].concat();
                        let entry = (beats_subfallback, conds);
                        if !self.site.static_places.contains(&entry) {
                            self.site.static_places.push(entry);
                        }
                    }
                    let sub_exact = match &place {
                        Place::Exact(p) if *p != "/" && *p != "/index.php" => Some((*p).to_owned()),
                        _ => None,
                    };
                    let inner = At {
                        said: d.shown(),
                        folder: place.folder(),
                        rank: place.rank(),
                        conditions,
                        others,
                        root: at.root,
                        inside: at
                            .inside
                            .clone()
                            .or(place.folder().filter(|f| f != "/"))
                            .or(sub_exact),
                    };
                    self.block(d.block(), &inner, depth + 1);
                }
                "ssl_verify_client" => match d.arg(0) {
                    "off" => {}
                    "on" => self.site.open.push(match at.said.as_str() {
                        "" => d.shown(),
                        said => format!("{said}: {}", d.shown()),
                    }),
                    _ => self.rest(at, &d.shown()),
                },
                name if quiet(name) || at.path().is_some() && of_passenger(name) => {}
                // A refused path needs nothing else said of it.
                _ if refused && !own_file => {}
                _ => self.rest(at, &d.shown()),
            }
        }
    }

    /// `allow` and `deny`, of which the first that matches an address decides.
    fn addresses(&mut self, block: &[Directive], at: &At<'_>) {
        let says =
            |name: &str, word: &str| block.iter().any(|d| d.name == name && d.arg(0) == word);
        if says("satisfy", "any") && block.iter().any(|d| d.name == "auth_basic") {
            // The password is asked of every visitor here, and the review says who came without.
            for d in block.iter().filter(|d| d.name == "allow") {
                self.rest(at, &d.shown());
            }
            return;
        }
        let refuses = block.iter().any(|d| d.name == "deny");
        let apart = if refuses {
            self.let_in(block, at)
        } else {
            Vec::new()
        };
        let mut allowed: Vec<String> = Vec::new();
        for d in block
            .iter()
            .filter(|d| matches!(d.name.as_str(), "allow" | "deny"))
        {
            let who = d.arg(0);
            if d.name == "allow" {
                match (who, address_pattern(who)) {
                    ("all", _) => return,
                    (_, Some(p)) => allowed.push(p),
                    // Its visitors are refused with the rest here, and the review says so.
                    (_, None) => self.rest(at, &d.shown()),
                }
                continue;
            }
            let mut conditions: Option<Vec<String>> = allowed
                .iter()
                .map(|p| condition("%{REMOTE_ADDR}", true, p, ""))
                .collect();
            if who != "all" {
                let this =
                    address_pattern(who).and_then(|p| condition("%{REMOTE_ADDR}", false, &p, ""));
                conditions = conditions.zip(this).map(|(mut c, this)| {
                    c.push(this);
                    c
                });
            }
            let conditions = conditions.map(|c| [apart.clone(), c].concat());
            self.rule(at, conditions, Some("RewriteRule ^ - [F]".to_owned()), d);
            if who == "all" {
                return;
            }
        }
    }

    /// Conditions that leave the locations of `block` with an `allow` of their own out of what the
    /// block itself refuses, which nginx does not add to theirs. A location without such lines
    /// that takes some of their paths is refused as before.
    fn let_in(&mut self, block: &[Directive], at: &At<'_>) -> Vec<String> {
        let own = |d: &Directive| {
            let mut lines = d.block().iter();
            lines.any(|x| matches!(x.name.as_str(), "allow" | "deny"))
        };
        let locations = || block.iter().filter(|d| d.name == "location");
        let mut out = Vec::new();
        for d in locations() {
            let place = Place::of(d);
            let Some(allow) = d.block().iter().find(|x| x.name == "allow") else {
                continue;
            };
            let refused: Vec<Place<'_>> = locations()
                .filter(|x| !own(x))
                .map(Place::of)
                .filter(|other| match (&place, other) {
                    (Place::Prefix(a), Place::Prefix(b) | Place::Exact(b)) => {
                        a != b && b.starts_with(a)
                    }
                    (Place::Prefix(_), Place::Pattern(..)) => d.arg(0) != "^~",
                    _ => false,
                })
                .collect();
            let last = refused.len();
            let tests: Option<Vec<String>> = std::iter::once((&place, true))
                .chain(refused.iter().map(|other| (other, false)))
                .enumerate()
                .map(|(n, (place, elsewhere))| place.test_or(elsewhere, n < last))
                .collect();
            match tests {
                Some(tests) => out.extend(tests),
                None => self.rest(at, &format!("{}: {}", d.shown(), allow.shown())),
            }
        }
        out
    }

    fn password(&mut self, block: &[Directive], at: &At<'_>) {
        let last = |name: &str| block.iter().rev().find(|d| d.name == name);
        let Some(title) = last("auth_basic") else {
            return;
        };
        if title.arg(0) == "off" {
            // This server lets a certificate be renewed through a password by itself.
            if !at.said.contains("well-known") {
                self.rest(at, &title.shown());
            }
            return;
        }
        self.site.guarded.push(Guarded {
            path: at.folder.clone(),
            title: title.arg(0).to_owned(),
            file: last("auth_basic_user_file").map_or(String::new(), |d| d.arg(0).to_owned()),
        });
    }

    fn php_values(&mut self, text: &str) {
        for line in text.split('\n') {
            if let Some((name, value)) = line.trim().trim_end_matches(';').split_once('=') {
                let value = value.trim().trim_matches('"');
                self.site
                    .php_values
                    .push((name.trim().to_owned(), value.to_owned()));
            }
        }
    }

    fn error_page(&mut self, d: &Directive, at: &At<'_>) {
        let Some((page, codes)) = d.args.split_last() else {
            return;
        };
        // `497` is nginx's own answer to HTTP on an HTTPS port.
        let codes: Vec<&String> = codes.iter().filter(|c| *c != "497").collect();
        if codes.is_empty() {
            return;
        }
        let lines: Option<Vec<String>> = codes.iter().map(|code| error_line(code, page)).collect();
        match lines {
            Some(lines) if at.said.is_empty() => self.site.lines.extend(lines),
            _ => self.rest(at, &d.shown()),
        }
    }

    fn header(&mut self, d: &Directive, at: &At<'_>) {
        if header_of_nginx(d) {
            return;
        }
        match (header_line(d.arg(0), d.arg(1)), file_endings(&at.said)) {
            (Some(line), _) if at.said.is_empty() => self.site.lines.push(line),
            (Some(line), Some(ends)) => self.site.lines.push(format!(
                "<FilesMatch \"\\.({ends})$\">\n<IfModule mod_headers.c>\n{line}\n</IfModule>\n</FilesMatch>"
            )),
            _ => self.rest(at, &d.shown()),
        }
    }

    /// Whether a redirect to `target` is to be written as a rule. One to the site's own address
    /// over HTTPS is a setting here, and one that leads back to itself is named.
    fn leaves(
        &mut self,
        target: &str,
        whole: bool,
        at: &At<'_>,
        more: &mut Vec<String>,
        d: &Directive,
    ) -> bool {
        let everywhere = whole && at.folder.as_deref() == Some("/");
        match self.site.sends(target, whole, everywhere, more) {
            Sends::Elsewhere => return true,
            Sends::ToHttps => self.site.force_https = true,
            Sends::PlainToHttps => {
                if !more.iter().any(|m| m == PLAIN_HTTP) {
                    more.insert(0, PLAIN_HTTP.to_owned());
                }
                return true;
            }
            Sends::Nowhere => self.rest(at, &d.shown()),
        }
        false
    }

    fn answer(&mut self, d: &Directive, at: &At<'_>, mut more: Vec<String>) {
        let (code, target) = match d.args.as_slice() {
            [target] if target.contains("://") || target.starts_with('$') => {
                ("302", target.as_str())
            }
            [code] => (code.as_str(), ""),
            [code, target] => (code.as_str(), target.as_str()),
            _ => return self.rest(at, &d.shown()),
        };
        if !target.is_empty() && !self.leaves(target, true, at, &mut more, d) {
            return;
        }
        // The groups of a target are those of the last condition that is met.
        let before = at.conditions.iter().flatten().chain(&more).rev();
        let met: Vec<String> = before
            .map(|c| apache_words(c))
            .find(|words| words.get(2).is_some_and(|p| !p.starts_with('!')))
            .unwrap_or_default();
        let (subject, pattern) = match met.as_slice() {
            [_, subject, pattern, ..] => (subject.as_str(), pattern.as_str()),
            _ => ("", ""),
        };
        static GROUP: OnceLock<Regex> = OnceLock::new();
        if subject == ASKED && re(&GROUP, r"\$\{?\d").is_match(target) {
            return self.rest(at, &d.shown());
        }
        let groups = match subject {
            URI | FILE => Groups::of(pattern),
            _ => Groups::Plain,
        };
        let rule = match (code, target) {
            ("403" | "444", "") => Some("RewriteRule ^ - [F]".to_owned()),
            ("404", "") => Some("RewriteRule ^ - [R=404,L]".to_owned()),
            ("410", "") => Some("RewriteRule ^ - [G]".to_owned()),
            ("301" | "302" | "303" | "307" | "308", t) if !t.is_empty() => redirect(
                t,
                code,
                !t.contains("$request_uri") && !t.contains("$is_args"),
                groups,
            ),
            _ => None,
        };
        self.rule(at, Some(more), rule, d);
    }

    fn rewrite(&mut self, d: &Directive, at: &At<'_>, mut more: Vec<String>) {
        let [pattern, target, flag @ ..] = d.args.as_slice() else {
            return;
        };
        let flag = flag.first().map_or("", String::as_str);
        let bare = target.strip_suffix('?').unwrap_or(target);
        if !self.leaves(bare, whole_path(pattern), at, &mut more, d) {
            return;
        }
        // The path is matched as a condition: there it starts with `/`, as nginx sees it.
        let mut conditions = Some(std::mem::take(&mut more));
        match condition(URI, false, pattern, "") {
            Some(c) => conditions.as_mut().expect("just made").push(c),
            None => conditions = None,
        }
        // A `?` at its end keeps the request's own query away.
        let (target, own_query) = match target.strip_suffix('?') {
            Some(t) => (t, false),
            None => (target.as_str(), true),
        };
        let away = target.contains("://") || target.starts_with("$scheme");
        let groups = Groups::of(pattern);
        let rule = match flag {
            "permanent" => redirect(target, "301", !own_query, groups),
            "redirect" => redirect(target, "302", !own_query, groups),
            _ if away => redirect(target, "302", !own_query, groups),
            _ => {
                if again(pattern, target) {
                    conditions = conditions.map(|c| [vec![FIRST_PASS.to_owned()], c].concat());
                }
                inside(target, own_query, if flag.is_empty() { "" } else { "L" })
            }
        };
        self.rule(at, conditions, rule, d);
    }

    fn try_files(&mut self, d: &Directive, at: &At<'_>) {
        let Some((last, tried)) = d.args.split_last() else {
            return;
        };
        // Outside a location it answers only what no location took.
        let at = &match at.said.is_empty() {
            true => At {
                rank: (4, 0),
                ..at.clone()
            },
            false => at.clone(),
        };
        let missing = || {
            Some(vec![
                condition(FILE, true, "-f", "")?,
                condition(FILE, true, "-d", "")?,
            ])
        };
        let is_root = at.said.is_empty() || at.folder.as_deref() == Some("/");
        let mut all_tried_known = true;
        // `$uri.html` and its like: another file answers for the path.
        for t in tried
            .iter()
            .filter(|t| !matches!(t.as_str(), "$uri" | "$uri/"))
        {
            let other = t
                .strip_prefix("$uri")
                .filter(|s| s.starts_with('.') || s.starts_with("/index"));
            let Some(suffix) = other.filter(|s| !s.contains(char::is_whitespace)) else {
                all_tried_known = false;
                self.rest(at, &d.shown());
                continue;
            };
            let conditions = missing().zip(condition(
                &format!("%{{DOCUMENT_ROOT}}%{{REQUEST_URI}}{suffix}"),
                false,
                "-f",
                "",
            ));
            let conditions = conditions.map(|(mut c, file)| {
                c.push(file);
                c
            });
            let rule = format!("RewriteRule ^ %{{REQUEST_URI}}{suffix} [L]");
            self.rule(at, conditions, Some(rule), d);
        }
        let checks_file = tried.iter().any(|t| t == "$uri");
        let checks_dir = tried.iter().any(|t| t == "$uri/");
        if last.starts_with('=') {
            let status_rule = match last.as_str() {
                "=404" => Some("RewriteRule ^ - [R=404,L]"),
                "=403" => Some("RewriteRule ^ - [F]"),
                "=410" => Some("RewriteRule ^ - [G]"),
                _ => None,
            };
            if all_tried_known
                && let Some(rule) = status_rule
                && (checks_file || checks_dir)
                && (!is_root || !(checks_file && checks_dir) || last != "=404")
            {
                let mut conds = Vec::new();
                if checks_file && let Some(c) = condition(FILE, true, "-f", "") {
                    conds.push(c);
                }
                if checks_dir && let Some(c) = condition(FILE, true, "-d", "") {
                    conds.push(c);
                }
                if !conds.is_empty() {
                    self.rule(at, Some(conds), Some(rule.to_owned()), d);
                }
            } else if status_rule.is_none() {
                self.rest(at, &d.shown());
            }
            return;
        }
        if matches!(last.as_str(), "$uri" | "$uri/") {
            return;
        }
        if let Some((_, block)) = self.named.iter().find(|(name, _)| name == last) {
            let block: &'a [Directive] = block;
            if is_root && block.iter().any(|inner| inner.name == "rewrite") {
                self.site.has_root_fallback = true;
            }
            for inner in block {
                match inner.name.as_str() {
                    "rewrite" => self.rewrite(inner, at, missing().unwrap_or_default()),
                    "return" => self.answer(inner, at, missing().unwrap_or_default()),
                    "proxy_pass" if (self.source.own)(inner) => {}
                    "proxy_pass" => self.pass(inner, at, true, last.clone()),
                    name if quiet(name) => {}
                    "include" if stock_include(inner.arg(0)) => {}
                    _ => self.rest(at, &format!("{last}: {}", inner.shown())),
                }
            }
            return;
        }
        // The script that answers every path without a file of its own.
        let (path, query) = last.split_once('?').unwrap_or((last, ""));
        let path = path.strip_suffix("$is_args$args").unwrap_or(path);
        let path = path.strip_suffix("$is_args$query_string").unwrap_or(path);
        let query = query
            .trim_end_matches("$args")
            .trim_end_matches("$query_string")
            .trim_end_matches('&');
        let target = if query.is_empty() {
            path.to_owned()
        } else {
            format!("{path}?{query}")
        };
        let rule = inside(&target, true, "END");
        if rule.is_some() && is_root {
            self.site.has_root_fallback = true;
        }
        self.rule(at, missing(), rule, d);
    }

    fn condition(&mut self, d: &'a Directive, at: &At<'a>) {
        let says: Vec<&Directive> = d
            .block()
            .iter()
            .filter(|x| !quiet(&x.name) && !header_of_nginx(x))
            .collect();
        // The rule against files put beside a certificate's proof guards nothing of the site.
        let proof = d.args.iter().any(|a| a.contains("well-known"));
        let more = match if_plain_http(&d.args) {
            true => Some(vec![PLAIN_HTTP.to_owned()]),
            false => if_conditions(&d.args),
        };
        let is_root = at.said.is_empty() || at.folder.as_deref() == Some("/");
        let checks_missing = more
            .as_ref()
            .is_some_and(|m| m.iter().any(|c| c == "RewriteCond %{REQUEST_FILENAME} !-f"));
        for x in says {
            match (&more, x.name.as_str()) {
                _ if proof => {}
                (Some(more), "return") => self.answer(x, at, more.clone()),
                (Some(more), "rewrite") => {
                    if is_root && checks_missing {
                        self.site.has_root_fallback = true;
                    }
                    self.rewrite(x, at, more.clone());
                }
                _ => self.rest(at, &format!("{} {{ {} }}", d.shown(), x.shown())),
            }
        }
    }
}

/// Whether `d` is a non-root nginx location that serves static files directly without proxying,
/// executing PHP, rewriting, or refusing requests. When a site also has a root `try_files`
/// fallback, missing files matching this location return 404 in nginx instead of hitting the fallback.
fn static_location(place: &Place<'_>, d: &Directive, site_root: Option<&str>) -> bool {
    if matches!(place, Place::Prefix("/") | Place::Named(_)) {
        return false;
    }
    let same_root =
        |r: &str| site_root.is_some_and(|own| own.trim_end_matches('/') == r.trim_end_matches('/'));
    !d.block().iter().any(|x| {
        matches!(
            x.name.as_str(),
            "proxy_pass"
                | "grpc_pass"
                | "uwsgi_pass"
                | "scgi_pass"
                | "memcached_pass"
                | "fastcgi_pass"
                | "try_files"
                | "rewrite"
                | "return"
                | "deny"
                | "internal"
                | "alias"
                | "location"
                | "if"
                | "error_page"
        ) || (x.name == "root" && !same_root(x.arg(0)))
            || (x.name == "include"
                && (!stock_include(x.arg(0))
                    || enabled_php(x.arg(0)).is_some()
                    || x.arg(0).ends_with(".inc")))
            || of_passenger(&x.name)
    })
}

/// Whether a location that names hidden files sends them on or answers from another place, and
/// does not only refuse or open them.
fn passes(d: &Directive) -> bool {
    d.block()
        .iter()
        .any(|x| matches!(x.name.as_str(), "proxy_pass" | "fastcgi_pass" | "rewrite"))
}

/// Where an address leads: its scheme, or None for the one the visitor came with, its host, or
/// None for the one he asked for, and the path.
fn address(target: &str) -> Option<(Option<bool>, Option<String>, &str)> {
    let (secure, rest) = [
        ("https://", Some(true)),
        ("http://", Some(false)),
        ("$scheme://", None),
        ("%{REQUEST_SCHEME}://", None),
    ]
    .iter()
    .find_map(|(start, secure)| Some((*secure, target.strip_prefix(start)?)))?;
    let asked = [
        "$host",
        "$http_host",
        "$server_name",
        "${host}",
        "%{HTTP_HOST}",
        "%{SERVER_NAME}",
    ]
    .iter()
    .find_map(|h| rest.strip_prefix(h));
    Some(match asked {
        Some(path) => (secure, None, path),
        None => {
            let end = rest.find(['/', '$', '%', '?']).unwrap_or(rest.len());
            let (host, path) = rest.split_at(end);
            (secure, Some(host.to_ascii_lowercase()), path)
        }
    })
}

/// What the groups of an expression over a path can hold.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Groups {
    /// Letters, digits and signs an address holds as they are.
    Plain,
    /// Any character, decoded.
    Any,
}

impl Groups {
    fn of(pattern: &str) -> Self {
        static ANY: OnceLock<Regex> = OnceLock::new();
        // `.`, a list of what is left out and the classes that say the same.
        let any = re(&ANY, r"(?:^|[^\\])(?:\\\\)*(?:\.|\[\^|\\[SDW])");
        match any.is_match(pattern) || !pattern.is_ascii() {
            true => Self::Any,
            false => Self::Plain,
        }
    }
}

/// A rule that sends the visitor to `target` with status `code`. Apache has the request's path
/// decoded and writes the whole target encoded again, or, with `NE`, none of it: None for a target
/// whose parts need both.
fn redirect(target: &str, code: &str, drop_query: bool, groups: Groups) -> Option<String> {
    static GROUP: OnceLock<Regex> = OnceLock::new();
    let target = target
        .replace("$is_args$args", "")
        .replace("$is_args$query_string", "");
    let to = argument(&variables(&target)?)?;
    let query = if drop_query && !target.contains('?') {
        ",QSD"
    } else if target.contains('?') && !drop_query {
        ",QSA"
    } else {
        ""
    };
    let group = groups == Groups::Any && re(&GROUP, r"(?:^|[^\\])%\d").is_match(&to);
    let decoded = group || to.contains(URI) || to.contains(FILE);
    if !decoded {
        return Some(format!("RewriteRule ^ {to} [R={code},L,NE{query}]"));
    }
    // The request's own query is encoded, and is left as it is where nothing is added to it.
    let own = to.split_once('?').map_or("", |(_, q)| q);
    let mixed = own != "%{QUERY_STRING}" && own.contains("%{QUERY_STRING}");
    let encoded = to.contains("\\%") || to.contains('#') || mixed || query == ",QSA";
    (!encoded).then(|| format!("RewriteRule ^ {to} [R={code},L{query}]"))
}

/// The rule that sends the visitors of `from` to `to`, the other one of a site's name and its `www`.
fn name_rule(from: &str, to: &str, code: &str, keep_path: bool) -> Option<Vec<String>> {
    if !matches!(code, "301" | "302" | "303" | "307" | "308") {
        return None;
    }
    let to = match keep_path {
        true => format!("{}$request_uri", to.trim_end_matches('/')),
        false => to.to_owned(),
    };
    let asked = format!("^{}$", name_pattern(from));
    let asked = condition("%{HTTP_HOST}", false, &asked, "NC")?;
    rule_lines(vec![asked], redirect(&to, code, false, Groups::Plain)?)
}

/// A rule that answers with another path of the site.
fn inside(target: &str, own_query: bool, last: &str) -> Option<String> {
    if !target.starts_with(['/', '$']) {
        return None;
    }
    let to = argument(&variables(target)?)?;
    let mut flags: Vec<&str> = Vec::new();
    if !last.is_empty() {
        flags.push(last);
    }
    match (own_query, target.contains('?')) {
        (true, true) => flags.push("QSA"),
        (false, false) => flags.push("QSD"),
        _ => {}
    }
    Some(if flags.is_empty() {
        format!("RewriteRule ^ {to}")
    } else {
        format!("RewriteRule ^ {to} [{}]", flags.join(","))
    })
}

/// The PHP version of aaPanel's `enable-php-82.conf`; `00` is a site without PHP.
fn enabled_php(path: &str) -> Option<String> {
    static ENABLED: OnceLock<Regex> = OnceLock::new();
    let found = re(
        &ENABLED,
        r"(?:^|/)enable-php-([5-9])(\d)(?:-[a-z]+)?\.conf$",
    )
    .captures(path)?;
    Some(format!("{}.{}", &found[1], &found[2]))
}

/// An address or a network as an expression over `REMOTE_ADDR`, where one can say it.
fn address_pattern(who: &str) -> Option<String> {
    let (address, bits) = match who.split_once('/') {
        Some((a, b)) => (a, Some(b.parse::<u8>().ok()?)),
        None => (who, None),
    };
    let ip: std::net::IpAddr = address.parse().ok()?;
    match (ip, bits) {
        (std::net::IpAddr::V4(ip), bits) => {
            let part = ip.octets();
            let kept = match bits.unwrap_or(32) {
                32 => 4,
                24 => 3,
                16 => 2,
                8 => 1,
                _ => return None,
            };
            let text: Vec<String> = part[..kept].iter().map(u8::to_string).collect();
            let end = if kept == 4 { "$" } else { "\\." };
            Some(format!("^{}{end}", text.join("\\.")))
        }
        (std::net::IpAddr::V6(ip), None | Some(128)) => Some(format!("^{ip}$")),
        _ => None,
    }
}

/// The files a folder answers with here, in order.
const USUAL: [&str; 3] = ["index.php", "index.html", "index.htm"];

/// The line above what an import puts into a site's `.htaccess`.
pub(super) const HEAD: &str = "# From the configuration of the old web server\n";

impl Site {
    /// Says that the rules were for the visitors of one scheme of a site that answers both.
    pub(super) fn set_secure(&mut self, secure: bool) {
        for r in &mut self.rules {
            r.secure = Some(secure);
        }
    }

    /// The lines of [`Site::htaccess`], which are then no longer left behind in [`Site::named`].
    pub(super) fn take_htaccess(&mut self) -> Vec<String> {
        let lines = self.htaccess();
        self.rules.clear();
        self.index.clear();
        self.lines.clear();
        self.php_values.clear();
        lines
    }

    /// Adds what another part of the configuration says of the same site: its HTTP side beside
    /// its HTTPS side, or nginx in front of Apache. What was said first stays.
    pub(super) fn add(&mut self, other: Site) {
        if *self == Site::default() {
            *self = other;
            return;
        }
        fn new<T: PartialEq>(all: &mut Vec<T>, more: Vec<T>) {
            for x in more {
                if !all.contains(&x) {
                    all.push(x);
                }
            }
        }
        new(&mut self.names, other.names);
        self.root = self.root.take().or(other.root);
        self.php = self.php.take().or(other.php);
        self.php_pool.workers = self.php_pool.workers.or(other.php_pool.workers);
        self.php_pool.seconds = self.php_pool.seconds.or(other.php_pool.seconds);
        self.cert = self.cert.take().or(other.cert);
        self.key = self.key.take().or(other.key);
        new(&mut self.by_name, other.by_name);
        self.force_https |= other.force_https;
        self.root_slash |= other.root_slash;
        self.alone |= other.alone;
        for g in other.guarded {
            if !self
                .guarded
                .iter()
                .any(|x| x.path == g.path && g.path.is_some())
            {
                self.guarded.push(g);
            }
        }
        if self.index.is_empty() {
            self.index = other.index;
        }
        new(&mut self.php_values, other.php_values);
        self.secure = self.secure.filter(|s| other.secure == Some(*s));
        // The rules of one block are a sequence: the same one serves the visitors of both.
        for more in other.rules {
            let all = |a: &[String], b: &[String]| a.iter().all(|n| b.contains(n));
            let same = self.rules.iter_mut().find(|r| {
                let names = all(&r.names, &more.names) && all(&more.names, &r.names);
                r.lines == more.lines && (names || r.secure == more.secure)
            });
            match same {
                Some(r) => {
                    r.secure = r.secure.filter(|s| more.secure == Some(*s));
                    new(&mut r.names, more.names);
                }
                None => self.rules.push(more),
            }
        }
        new(&mut self.lines, other.lines);
        new(&mut self.rest, other.rest);
        new(&mut self.open, other.open);
        new(&mut self.proxies, other.proxies);
        for more in other.passenger {
            self.runs(more);
        }
        new(&mut self.static_places, other.static_places);
        self.has_root_fallback |= other.has_root_fallback;
    }

    /// Adds what Passenger runs behind a path. What was said of the path first stays.
    pub(super) fn runs(&mut self, more: Passenger) {
        match self.passenger.iter_mut().find(|p| p.path == more.path) {
            Some(known) => {
                for (name, value) in more.settings {
                    known.settings.entry(name).or_insert(value);
                }
                for (name, value) in more.variables {
                    known.variables.entry(name).or_insert(value);
                }
            }
            None => self.passenger.push(more),
        }
    }

    /// Whether each of `names` answers for a folder of this site as it is.
    fn answers_with(&self, names: &[String]) -> bool {
        names.iter().all(|n| match self.index.is_empty() {
            true => USUAL.contains(&n.as_str()),
            false => self.index.contains(n),
        })
    }

    pub(super) fn push_rules(&mut self, lines: impl IntoIterator<Item = String>) {
        let mut lines = lines.into_iter().peekable();
        if lines.peek().is_none() {
            return;
        }
        if self.rules.is_empty() {
            self.rules.push(Rules {
                names: self.names.clone(),
                secure: self.secure,
                lines: Vec::new(),
            });
        }
        self.rules[0].lines.extend(lines);
    }

    /// Leads the visitors of `from`, a name of the site, to `to`, another name of it, before any
    /// other rule. False where no rule can say it.
    pub(super) fn lead(&mut self, from: &str, to: &str, code: &str, keep_path: bool) -> bool {
        let Some(lines) = name_rule(from, to, code, keep_path) else {
            return false;
        };
        let (names, secure) = (self.names.clone(), self.secure);
        let rule = Rules {
            names,
            secure,
            lines,
        };
        self.rules.insert(0, rule);
        true
    }

    /// Gives a site of one block the names it answers to in another form.
    pub(super) fn set_names(&mut self, names: Vec<String>) {
        for r in &mut self.rules {
            r.names.clone_from(&names);
        }
        self.names = names;
    }

    /// The `mod_rewrite` lines of all its blocks. A block that answered some of the site's names,
    /// or one scheme, has its rules here for those visitors alone.
    pub(super) fn rewrites(&self) -> Vec<String> {
        let mut units: Vec<Vec<String>> = Vec::new();
        for r in &self.rules {
            let mut scope = Vec::new();
            let has = |n: &String| r.names.iter().any(|x| x.eq_ignore_ascii_case(n));
            if !self.names.iter().all(has) {
                let names: Vec<String> = r.names.iter().map(|n| name_pattern(n)).collect();
                let names = format!("^(?:{})$", names.join("|"));
                scope.extend(condition("%{HTTP_HOST}", false, &names, "NC"));
            }
            match r.secure {
                Some(false) if self.secure.is_none() => scope.push(PLAIN_HTTP.to_owned()),
                Some(true) if self.secure.is_none() => {
                    scope.push("RewriteCond %{HTTPS} on".to_owned());
                }
                _ => {}
            }
            let mut unit = Vec::new();
            for line in &r.lines {
                if unit.is_empty() {
                    unit.extend(scope.iter().filter(|s| *s != line).cloned());
                }
                unit.push(line.clone());
                if line.starts_with("RewriteRule ") {
                    let finished = std::mem::take(&mut unit);
                    if !units.contains(&finished) {
                        units.push(finished);
                    }
                }
            }
            if !unit.is_empty() && !units.contains(&unit) {
                units.push(unit);
            }
        }
        if self.has_root_fallback && !self.static_places.is_empty() {
            let is_fallback_unit = |u: &Vec<String>| {
                let rule = u.last().map_or("", String::as_str);
                let is_internal = (rule.starts_with("RewriteRule ^ /")
                    || rule.starts_with("RewriteRule ^ \"/"))
                    && (rule.contains("[END") || rule.contains("[L"));
                let has_missing_file = u.iter().any(|c| c == "RewriteCond %{REQUEST_FILENAME} !-f");
                is_internal && has_missing_file
            };
            let is_root_fallback_unit = |u: &Vec<String>| {
                let has_uri_scope = u
                    .iter()
                    .any(|c| c.starts_with("RewriteCond %{REQUEST_URI} ") && !c.contains(" !"));
                is_fallback_unit(u) && !has_uri_scope
            };
            let make_guards = |want_high: bool, existing: &[Vec<String>]| {
                let mut out = Vec::new();
                for (beats_sub, conds) in &self.static_places {
                    if *beats_sub != want_high {
                        continue;
                    }
                    let mut guard = conds.clone();
                    guard.push("RewriteCond %{REQUEST_FILENAME} !-f".to_owned());
                    guard.push("RewriteCond %{REQUEST_FILENAME} !-d".to_owned());
                    guard.push("RewriteRule ^ - [R=404,L]".to_owned());
                    if !existing.contains(&guard) && !out.contains(&guard) {
                        out.push(guard);
                    }
                }
                out
            };
            let high_guards = make_guards(true, &units);
            if !high_guards.is_empty() {
                let at = units
                    .iter()
                    .position(is_fallback_unit)
                    .unwrap_or(units.len());
                units.splice(at..at, high_guards);
            }
            let low_guards = make_guards(false, &units);
            if !low_guards.is_empty() {
                let at = units
                    .iter()
                    .position(is_root_fallback_unit)
                    .unwrap_or(units.len());
                units.splice(at..at, low_guards);
            }
        }
        units.into_iter().flatten().collect()
    }

    /// What a redirect to `target` does with the visitors `more` describes. `whole` says that it
    /// takes any path, `everywhere` that it does so in the whole site.
    fn sends(&self, target: &str, whole: bool, everywhere: bool, more: &[String]) -> Sends {
        let Some((secure, host, path)) = address(target) else {
            return Sends::Elsewhere;
        };
        let same_path = match path {
            "$request_uri"
            | "/$request_uri"
            | "${request_uri}"
            | "$uri"
            | "$document_uri"
            | "$uri$is_args$args"
            | "$uri$is_args$query_string"
            | "%{REQUEST_URI}" => true,
            "$1" | "/$1" | "/$1$is_args$args" => whole,
            "" | "/" => everywhere,
            _ => false,
        };
        let own = host.is_none_or(|h| {
            self.names.iter().any(|n| n.eq_ignore_ascii_case(&h)) && meets(more, &h)
        });
        if !same_path || !own {
            return Sends::Elsewhere;
        }
        let from_plain = self.secure != Some(true) || more.iter().any(|m| asks_scheme(m));
        match secure {
            Some(true) if from_plain && everywhere && more.iter().all(|m| asks_address(m)) => {
                Sends::ToHttps
            }
            Some(true) if from_plain => Sends::PlainToHttps,
            _ if more.is_empty() => Sends::Nowhere,
            _ => Sends::Elsewhere,
        }
    }

    /// The notices for a site whose files are read where they lie, so that nothing of its
    /// configuration becomes a line of an `.htaccess`.
    pub(super) fn named(&self, name: &str) -> Vec<(&'static str, Notice)> {
        let mut out = Vec::<(&'static str, Notice)>::new();
        for g in &self.guarded {
            let what = g.path.as_deref().unwrap_or("a part of the site");
            out.push(("protected-directory-open", open_notice(what, name).into()));
        }
        if !self.open.is_empty() {
            out.push((
                "protected-directory-open",
                let_in_notice(name, &self.open).into(),
            ));
        }
        let mut rest = self.rest.clone();
        rest.extend(told_lines(&self.htaccess()));
        if !rest.is_empty() {
            out.push(("web-config-not-imported", rest_notice(name, &rest)));
        }
        out
    }

    /// The names of `index` an `.htaccess` can hold.
    fn index_names(&self) -> Vec<&str> {
        self.index
            .iter()
            .map(String::as_str)
            .filter(|n| !n.is_empty() && !n.contains(['$', '"', '/']))
            .filter(|n| !n.contains(char::is_whitespace))
            .collect()
    }

    /// The lines of an `.htaccess` that do what the configuration did.
    pub(super) fn htaccess(&self) -> Vec<String> {
        let mut out = Vec::new();
        let rewrites = self.rewrites();
        if !rewrites.is_empty() {
            out.push("<IfModule mod_rewrite.c>".to_owned());
            out.push("RewriteEngine On".to_owned());
            out.extend(rewrites);
            out.push("</IfModule>".to_owned());
        }
        let named = self.index_names();
        // Names after the usual ones change nothing for a folder that has one of those.
        let differs =
            named.iter().zip(USUAL).any(|(have, usual)| *have != usual) && !named.is_empty();
        if differs {
            out.push(format!("DirectoryIndex {}", named.join(" ")));
        }
        for (header, line) in self.lines.iter().map(|l| (l.starts_with("Header "), l)) {
            if header {
                out.extend([
                    "<IfModule mod_headers.c>".to_owned(),
                    line.clone(),
                    "</IfModule>".to_owned(),
                ]);
            } else {
                out.push(line.clone());
            }
        }
        for (name, value) in &self.php_values {
            let plain = |t: &str| !t.is_empty() && !t.contains(['"', '\n', '\'', '\\']);
            let system = SYSTEM_PHP.contains(&name.as_str());
            if !system && !panel_php_value(name) && plain(name) && plain(value) {
                out.push(format!("php_value {name} \"{value}\""));
            }
        }
        out
    }
}

/// Gives the site `name`, served from `folder` of the new home, what the web server's own
/// configuration said of it at the source: its passwords, and its rules as lines of the folder's
/// `.htaccess`, which the reader held before the walk. `passwords` reads one of the web server's
/// password files. `places` are the names of the account with their folders: a site in the folder
/// of this one keeps its own ways. What stays behind is named in the review.
pub(super) fn carry(
    w: &mut Walk<'_>,
    name: &str,
    folder: &str,
    site: &Site,
    places: &[(String, String)],
    passwords: &dyn Fn(&str) -> Option<String>,
) -> Result<()> {
    for (setting, value) in &site.php_values {
        if SYSTEM_PHP.contains(&setting.as_str()) {
            let own = w.s.system_php.entry(name.to_owned()).or_default();
            own.insert(setting.clone(), value.clone());
        }
    }
    if site.php_pool != PhpPool::default() {
        w.s.php_pools.insert(name.to_owned(), site.php_pool);
    }
    w.s.applications.site(name, site);
    let mut rest = site.rest.clone();
    let within = |outer: &str| -> Vec<&str> {
        let inner = places.iter().filter(|(_, own)| {
            own != folder && (own == outer || under(own, outer).is_some_and(|rel| !rel.is_empty()))
        });
        inner.map(|(name, _)| name.as_str()).collect()
    };
    let inner = within(folder);
    let lines: Vec<String> = site
        .htaccess()
        .into_iter()
        // A site without files has no program to sign in to.
        .filter(|line| line != PASSES_SIGN_IN || w.holds_any(folder))
        .filter(|line| {
            // A panel names its error pages for every site, whether they are there or not.
            let page = line
                .strip_prefix("ErrorDocument ")
                .and_then(|l| l.split_once(" /"));
            page.is_none_or(|(_, page)| w.holds(&join(folder, page)))
        })
        .collect();
    let lines = lead_past(lines, &inner);
    let index = site.index_names();
    // The pages a folder opens with were the old web server's to say, whatever the file said.
    if site.alone && !index.is_empty() && w.htaccess(folder).is_some_and(names_index) {
        w.edit_htaccess(folder, |text| with_index(text, &index.join(" ")));
    }
    let mut spread: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for inner in &inner {
        // A sign-in passed on to PHP is no rule of the site, and the character set is what the
        // stock settings of Enterprise Linux give every site.
        let all = told_lines(&lines).filter(|l| {
            !l.starts_with("Rewrite")
                && l != "SetEnvIf Authorization"
                && !l.eq_ignore_ascii_case("AddDefaultCharset UTF-8")
        });
        spread.entry(inner).or_default().extend(all);
    }
    if !lines.is_empty() {
        let mut own = String::from(HEAD);
        for line in &lines {
            own.push_str(line);
            own.push('\n');
        }
        let done = w.edit_htaccess(folder, |text| match text.contains(&own) {
            true => text.to_owned(),
            false => format!("{own}{text}"),
        });
        if !done {
            rest.extend(told_lines(&lines));
            spread.clear();
        } else if lines.iter().any(|l| l.starts_with("RewriteRule ")) {
            let notice = format!(
                "the rules of {name} in the old web server's own configuration are kept in the .htaccess of its folder {folder}"
            );
            w.s.warn("web-config-kept", notice, None);
        }
    }
    if lines.iter().any(|l| l.starts_with("RewriteRule ")) {
        let of_inner = |f: &str| {
            places.iter().any(|(_, own)| {
                own != folder
                    && under(own, folder).is_some()
                    && (f == own || under(f, own).is_some())
            })
        };
        let apart =
            w.s.own_rewrites
                .iter()
                .filter(|f| *f != folder && under(f, folder).is_some() && !of_inner(f));
        let apart: Vec<&str> = apart.map(String::as_str).collect();
        if !apart.is_empty() {
            let rules: Vec<String> = told_lines(&lines)
                .filter(|l| l.starts_with("Rewrite"))
                .collect();
            w.s.warn(
                "web-config-not-everywhere",
                apart_notice(name, &apart, &rules),
                None,
            );
        }
    }
    if !site.open.is_empty() {
        let notice = let_in_notice(name, &site.open);
        w.s.warn("protected-directory-open", notice, None);
    }
    for g in &site.guarded {
        let path = g.path.as_deref().map(|p| p.trim_matches('/'));
        let guarded = path.map(|p| join(folder, p));
        // A path without a folder of its own is no place for Directory Privacy.
        let Some(guarded) = guarded.filter(|f| path == Some("") || w.holds_any(f)) else {
            let what = g.path.as_deref().unwrap_or("a part of the site");
            w.s.warn("protected-directory-open", open_notice(what, name), None);
            continue;
        };
        let text = passwords(&g.file).unwrap_or_default();
        let users: Vec<(&str, &str)> = text
            .lines()
            .filter_map(|l| l.trim().split_once(':'))
            .filter(|(user, _)| !user.is_empty() && !user.starts_with('#'))
            .map(|(user, hash)| (user, hash.split(':').next().unwrap_or(hash)))
            .collect();
        if users.is_empty() {
            w.s.warn(
                "protected-directory-users",
                format!("{guarded} of {name} is protected here, and the users of its password file are not known; add them in Directory Privacy"),
                None,
            );
        }
        let names: Vec<String> = users.iter().map(|(user, _)| (*user).to_owned()).collect();
        for inner in within(&guarded) {
            let all = spread.entry(inner).or_default();
            all.push("AuthType Basic".to_owned());
        }
        w.protect(name, &guarded, &g.title, &names, |user| {
            let found = users.iter().find(|(name, _)| *name == user);
            found.map(|(_, hash)| (*hash).to_owned())
        })?;
    }
    if !rest.is_empty() {
        w.s.warn("web-config-not-imported", rest_notice(name, &rest), None);
    }
    // Sites the same lines count for are named together.
    let mut said: BTreeMap<Vec<String>, Vec<&str>> = BTreeMap::new();
    for (inner, lines) in spread.into_iter().filter(|(_, lines)| !lines.is_empty()) {
        said.entry(lines).or_default().push(inner);
    }
    for (lines, inner) in said {
        w.s.warn(
            "web-config-not-imported",
            spread_notice(name, &inner, &lines),
            None,
        );
    }
    Ok(())
}

fn says_index(line: &str) -> bool {
    let word = line.split_whitespace().next();
    word.is_some_and(|w| w.eq_ignore_ascii_case("DirectoryIndex"))
}

fn names_index(text: &str) -> bool {
    text.lines().any(says_index)
}

/// `text` with the `names` in place of those its own `DirectoryIndex` lines give.
fn with_index(text: &str, names: &str) -> String {
    text.split_inclusive('\n')
        .map(|line| match says_index(line) {
            true => format!("DirectoryIndex {names}\n"),
            false => line.to_owned(),
        })
        .collect()
}

/// The lines of a site for the `.htaccess` of its folder: the visitors of the sites `inner`, which
/// lie in that folder, pass its rules by.
pub(super) fn lead_past(mut lines: Vec<String>, inner: &[&str]) -> Vec<String> {
    let rules = lines.iter().filter(|l| l.starts_with("RewriteRule "));
    if !inner.is_empty()
        && let count @ 1.. = rules.count()
        && let Some(at) = lines.iter().position(|l| l == "RewriteEngine On")
    {
        lines.splice(at + 1..at + 1, pass_by(inner, count));
    }
    lines
}

/// The notice for the sites `inner` that lie in the folder of `name` and get its `lines` as well.
pub(super) fn spread(
    name: &str,
    inner: &[&str],
    lines: &[String],
) -> Option<(&'static str, Notice)> {
    let all: Vec<String> = told_lines(lines)
        .filter(|l| !l.starts_with("Rewrite"))
        .collect();
    let any = !inner.is_empty() && !all.is_empty();
    any.then(|| ("web-config-not-imported", spread_notice(name, inner, &all)))
}

fn spread_notice(name: &str, inner: &[&str], lines: &[String]) -> Notice {
    let text = format!(
        "the folder of {} lies in the folder of {name}; move it beside that folder if these settings of that site, which now count for it too, should not:",
        clip(&inner.join(", "), 300)
    );
    Notice::with(text, lines, 1000)
}

/// The notice for the folders `apart` of a site whose `.htaccess` has rewrite rules of its own:
/// there Apache passes by the `rules` that came from the server's configuration.
fn apart_notice(name: &str, apart: &[&str], rules: &[String]) -> Notice {
    let text = format!(
        "the rules of {name} from the old web server's own configuration now stand in the .htaccess of its folder, which does not count in these folders with rewrite rules of their own: {}; write the rules into the .htaccess of each folder that needs them:",
        clip(&apart.join(", "), 500)
    );
    Notice::with(text, rules, 1000)
}

/// The folders whose `.htaccess` Apache reads for a site in `folder` before its own.
pub(super) fn outer_folders(folder: &str) -> impl Iterator<Item = &str> {
    let inside = folder.match_indices('/').map(|(at, _)| &folder[..at]);
    std::iter::once("")
        .chain(inside)
        .filter(move |f| *f != folder)
}

/// OpenLiteSpeed reads no `.htaccess` above the folder of a site, and Apache does: a site in
/// `folder` starts its own rules, and is open to everyone, where an outer folder of the source has
/// rules or lets in only some, so that those do not count for it. The reader held the files of all
/// these folders; a sync that brings only some of them reads the others in the home here.
pub(super) fn own_rules(w: &mut Walk<'_>, folder: &str) {
    for f in outer_folders(folder).chain([folder]) {
        w.htaccess_from_home(f);
    }
    let says = |text: &str, word: &str| {
        let starts = |l: &str| l.trim_start().to_ascii_lowercase().starts_with(word);
        text.lines().any(starts)
    };
    // The protection of a folder that the import adds is named where it reaches another site.
    let own = |f: &str| {
        w.htaccess(f)
            .map_or(String::new(), |t| Htaccess::parse(t).own_text())
    };
    let outer: Vec<String> = outer_folders(folder).map(own).collect();
    let inner = own(folder);
    let starts = |word: &str| outer.iter().any(|t| says(t, word)) && !says(&inner, word);
    let (rewrite, access) = (starts("rewrite"), starts("require "));
    if w.htaccess(folder).is_none() && !rewrite && !access {
        return;
    }
    w.edit_htaccess(folder, |text| {
        let doc = Htaccess::parse(text);
        let protection = doc.block_lines(privacy::BLOCK).is_some();
        doc.with_block(SITE_RULES, &site_rules(rewrite, access, protection))
    });
}

/// The names of the account's `domains` with the folder each is served from.
pub(super) fn places(domains: &[PlanDomain]) -> Vec<(String, String)> {
    let own = domains.iter().map(|d| (d.name.clone(), d.doc_root.clone()));
    let below = domains.iter().filter_map(|d| {
        let folder = d.wildcard_doc_root.clone()?;
        Some((format!("*.{}", d.name), folder))
    });
    own.chain(below).collect()
}

/// A rule before the `count` ones of a site that leads the visitors of `names` past them: their
/// sites lie in its folder, where its `.htaccess` counts as well.
fn pass_by(names: &[&str], count: usize) -> Vec<String> {
    // Apache reads a line of at most 8 KB, and a name has up to 253 characters.
    let groups: Vec<&[&str]> = names.chunks(25).collect();
    let mut lines = Vec::new();
    for (at, group) in groups.iter().enumerate() {
        let names: Vec<String> = group.iter().map(|n| name_pattern(n)).collect();
        let or = if at + 1 < groups.len() { ",OR" } else { "" };
        lines.push(format!(
            r"RewriteCond %{{HTTP_HOST}} ^(?:www\.)?(?:{})(?::\d+)?$ [NC{or}]",
            names.join("|")
        ));
    }
    lines.push(format!("RewriteRule ^ - [S={count}]"));
    lines
}

/// The lines of an `.htaccess` that say something of the site, as the review shows them.
fn told_lines(lines: &[String]) -> impl Iterator<Item = String> {
    let said =
        |l: &&str| !l.starts_with(['<', '#']) && !["RewriteEngine On", PASSES_SIGN_IN].contains(l);
    lines
        .iter()
        .flat_map(|l| l.lines())
        .filter(said)
        .map(masked)
}

pub(super) fn open_notice(what: &str, name: &str) -> String {
    format!(
        "{what} of {name} asks for a password at the source and could not be protected here; protect it before the site is served"
    )
}

fn let_in_notice(name: &str, open: &[String]) -> String {
    format!(
        "{name} let in only some visitors at the source, by rules that this server does not have: {}; every visitor gets in here, so protect it before the site is served",
        clip(&open.join("; "), 1000)
    )
}

pub(super) fn rest_notice(name: &str, rest: &[String]) -> Notice {
    let named: Vec<String> = rest.iter().map(|r| clip(r, 160)).collect();
    let text = format!(
        "{name} had rules in the old web server's own configuration that are not imported; set up here what the site needs of them:"
    );
    Notice::with(text, &named, 1500)
}

/// The words of an Apache line, without their quotes.
fn apache_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            continue;
        }
        let mut word = String::new();
        if c == '"' || c == '\'' {
            while let Some(n) = chars.next() {
                match n {
                    n if n == c => break,
                    '\\' if chars.peek() == Some(&c) => word.extend(chars.next()),
                    n => word.push(n),
                }
            }
        } else {
            word.push(c);
            while let Some(n) = chars.next_if(|n| !n.is_whitespace()) {
                word.push(n);
            }
        }
        words.push(word);
    }
    words
}

/// The directives of an Apache configuration, with the files it includes in their places. A
/// directive's name is in lower case.
pub(super) fn apache(text: &str, source: &Source<'_>) -> Vec<Directive> {
    let mut left = DIRECTIVES;
    apache_at(text, source, 0, &mut left)
}

fn apache_at(text: &str, source: &Source<'_>, depth: usize, left: &mut usize) -> Vec<Directive> {
    let joined = text.replace("\\\r\n", " ").replace("\\\n", " ");
    let mut tree = Tree::new();
    for line in joined.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if *left == 0 {
            break;
        }
        *left -= 1;
        if line.starts_with("</") {
            tree.close();
            continue;
        }
        let section = line.strip_prefix('<').and_then(|l| l.strip_suffix('>'));
        let mut words = apache_words(section.unwrap_or(line));
        if let Some(name) = words.first_mut() {
            *name = name.to_ascii_lowercase();
        }
        if section.is_some() {
            tree.open(words);
            continue;
        }
        let Some(d) = Directive::new(words, None) else {
            continue;
        };
        if matches!(d.name.as_str(), "include" | "includeoptional")
            && depth < DEPTH
            && let Some(texts) = (source.include)(d.arg(0))
        {
            for text in texts {
                tree.add(apache_at(&text, source, depth + 1, left));
            }
        } else {
            tree.add([d]);
        }
    }
    tree.finish()
}

/// The sites of an Apache configuration.
pub(super) fn apache_sites(text: &str, source: &Source<'_>) -> Vec<Site> {
    let all = apache(text, source);
    hosts(&all)
        .into_iter()
        .map(|h| one_host(h, source))
        .collect()
}

/// What lines of a site say, as a panel's custom part of its `VirtualHost` holds them. `names`
/// are the names the site answers to.
pub(super) fn apache_site(block: &[Directive], names: &[String], source: &Source<'_>) -> Site {
    let mut site = Site {
        names: names.to_vec(),
        ..Site::default()
    };
    apache_lines(&mut site, block, source, Reads::Host);
    site
}

fn apache_lines(site: &mut Site, block: &[Directive], source: &Source<'_>, reads: Reads) {
    site.root = root_of(block);
    site.root_slash = site.root.as_ref().is_some_and(|r| r.ends_with('/'));
    let spot = Spot {
        folder: Some("/"),
        paths: None,
        said: "",
        reads: reads.of(block),
        depth: 0,
    };
    apache_block(site, block, source, spot);
    site.rest.dedup();
}

/// How the rewrite rules of a place see a request.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reads {
    /// Those of a `VirtualHost`: once, before the file of the path is known.
    Host,
    /// Those of a `Directory`, as the ones of an `.htaccess`.
    Folder,
    /// Those of OpenLiteSpeed: once, with the file known.
    LiteSpeed,
    /// Not at all, after `RewriteEngine Off`.
    Off,
}

impl Reads {
    /// The same for the lines of `block`, of which the last word on the engine counts for all.
    fn of(self, block: &[Directive]) -> Self {
        fn off(block: &[Directive]) -> Option<bool> {
            block.iter().rev().find_map(|d| match d.name.as_str() {
                "rewriteengine" => Some(d.arg(0).eq_ignore_ascii_case("off")),
                _ if transparent(d) => off(d.block()),
                _ => None,
            })
        }
        if off(block) == Some(true) {
            Self::Off
        } else {
            self
        }
    }
}

/// Where lines of Apache stand.
#[derive(Clone, Copy)]
struct Spot<'a> {
    /// The path of the site they count for; None where no single one can be named.
    folder: Option<&'a str>,
    /// The expression over the paths they count for, of a `LocationMatch`.
    paths: Option<&'a str>,
    /// The section around them as the configuration words it, empty for the whole site.
    said: &'a str,
    reads: Reads,
    depth: usize,
}

impl Spot<'_> {
    fn words(&self, line: &str) -> String {
        match self.said {
            "" => line.to_owned(),
            said => format!("{said}: {line}"),
        }
    }
}

/// Sections whose lines count wherever the section itself does.
fn transparent(d: &Directive) -> bool {
    match d.name.as_str() {
        "ifmodule" => !d.arg(0).starts_with('!'),
        "ifversion" => !older_apache(d),
        _ => false,
    }
}

/// Whether a section does no more than hand its files to PHP.
fn hands_to_php(block: &[Directive]) -> bool {
    block.iter().all(|d| match d.name.as_str() {
        "sethandler" | "addhandler" => d
            .args
            .iter()
            .any(|a| a.contains("php") || a.contains("fcgi://") || a.eq_ignore_ascii_case("none")),
        "if" | "ifmodule" => hands_to_php(d.block()),
        _ => false,
    })
}

/// A `Files` or `FilesMatch` section that says nothing but that nobody opens these files, as the
/// lines of an `.htaccess`.
fn closed_files(d: &Directive) -> Option<String> {
    fn closed(block: &[Directive]) -> bool {
        let last =
            |d: &Directive, word: &str| d.args.last().is_some_and(|a| a.eq_ignore_ascii_case(word));
        block.iter().any(|d| d.name != "order")
            && block.iter().all(|d| match d.name.as_str() {
                "order" => true,
                "deny" => last(d, "all"),
                "require" => last(d, "denied"),
                "requireall" | "ifmodule" => closed(d.block()),
                _ => false,
            })
    }
    let (kind, pattern) = match (d.name.as_str(), d.args.as_slice()) {
        ("files", [name]) => ("Files", name),
        ("files", [tilde, pattern]) if tilde == "~" => ("FilesMatch", pattern),
        ("filesmatch", [pattern]) => ("FilesMatch", pattern),
        _ => return None,
    };
    let pattern = argument(pattern).filter(|_| closed(d.block()))?;
    let pattern = pattern.trim_matches('"');
    Some(format!(
        "<{kind} \"{pattern}\">\nRequire all denied\n</{kind}>"
    ))
}

/// Whether an `IfVersion` is for an Apache before 2.4.
fn older_apache(d: &Directive) -> bool {
    matches!(d.arg(0), "<" | "<=" | "!>=" | "!>")
}

fn root_of(block: &[Directive]) -> Option<String> {
    block.iter().find_map(|d| match d.name.as_str() {
        "documentroot" => d.args.first().cloned(),
        "ifdefine" => root_of(d.block()),
        _ if transparent(d) => root_of(d.block()),
        _ => None,
    })
}

/// The names of a `VirtualHost`, its own first.
fn names_of(block: &[Directive]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for d in block {
        match d.name.as_str() {
            "servername" => {
                let name = d.arg(0);
                let name = name.split_once("://").map_or(name, |(_, n)| n);
                let name = name.split_once(':').map_or(name, |(n, _)| n);
                out.insert(0, name.to_owned());
            }
            "serveralias" => out.extend(d.args.iter().cloned()),
            _ if transparent(d) => out.extend(names_of(d.block())),
            _ => {}
        }
    }
    out
}

/// Whether a `VirtualHost` answers HTTPS alone or plain HTTP alone; None for a port another
/// server can stand before.
fn secure_host(host: &Directive) -> Option<bool> {
    fn encrypts(block: &[Directive]) -> bool {
        block.iter().any(|d| {
            d.name == "sslengine" && d.arg(0).eq_ignore_ascii_case("on")
                || transparent(d) && encrypts(d.block())
        })
    }
    let port = |p: &str| {
        let all = |a: &String| a.rsplit(':').next() == Some(p);
        !host.args.is_empty() && host.args.iter().all(all)
    };
    match port("443") || encrypts(host.block()) {
        true => Some(true),
        false => port("80").then_some(false),
    }
}

/// PHP settings that only the server's own files can make: no `.user.ini` holds them.
const SYSTEM_PHP: [&str; 4] = [
    "allow_url_fopen",
    "disable_classes",
    "disable_functions",
    "file_uploads",
];

/// The PHP settings a PHP-FPM pool gives its sites (`php_admin_value[memory_limit] = 300M`).
pub(super) fn pool_values(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines()
        .filter_map(|l| l.trim().strip_prefix("php_")?.split_once('='))
        .filter_map(|(name, value)| {
            let (kind, name) = name.trim().split_once('[')?;
            let known = matches!(kind, "value" | "flag" | "admin_value" | "admin_flag");
            let name = name.strip_suffix(']').filter(|_| known)?.trim();
            Some((name, value.trim().trim_matches('"')))
        })
}

/// PHP settings a panel gives every site: this server has its own for each.
fn panel_php_value(name: &str) -> bool {
    matches!(
        name,
        "open_basedir"
            | "sendmail_path"
            | "upload_tmp_dir"
            | "sys_temp_dir"
            | "session.save_path"
            | "session.save_handler"
            | "soap.wsdl_cache_dir"
            | "error_log"
            | "doc_root"
            | "mail.log"
            | "mail.force_extra_parameters"
            | "mail.add_x_header"
    )
}

fn apache_block(site: &mut Site, block: &[Directive], source: &Source<'_>, spot: Spot<'_>) {
    if spot.depth > DEPTH {
        return;
    }
    let folder = spot.folder;
    let below = Spot {
        depth: spot.depth + 1,
        ..spot
    };
    let rest = |site: &mut Site, d: &Directive| {
        let line = spot.words(&d.shown());
        if !site.rest.contains(&line) {
            site.rest.push(line);
        }
    };
    let find = |name: &str| block.iter().rev().find(|d| d.name == name);
    if find("authtype").is_some_and(|d| !d.arg(0).eq_ignore_ascii_case("none"))
        && let Some(file) = find("authuserfile")
    {
        site.guarded.push(Guarded {
            path: folder.map(str::to_owned),
            title: find("authname").map_or(String::new(), |d| d.arg(0).to_owned()),
            file: file.arg(0).to_owned(),
        });
    }
    if let Some(runs) = folder.and_then(|path| Passenger::of(block, path)) {
        site.runs(runs);
    }
    apache_access(site, block, spot, &rest);
    let mut conditions: Vec<String> = Vec::new();
    for d in block {
        match d.name.as_str() {
            "servername" | "serveralias" | "documentroot" => {}
            "sslcertificatefile" => site.cert = d.args.first().cloned(),
            "sslcertificatekeyfile" => site.key = d.args.first().cloned(),
            _ if transparent(d) => apache_block(site, d.block(), source, below),
            "ifversion" => {}
            // Every Apache of the last ten years has these modules.
            "ifmodule"
                if ["authz_core", "rewrite", "headers", "ssl"]
                    .iter()
                    .any(|m| d.arg(0).contains(m)) => {}
            // Lines for some requests, or for a server started in one way: no one here can say
            // whether they counted.
            "ifmodule" | "ifdefine" | "iffile" | "if" | "elseif" | "else" | "limit"
            | "limitexcept" => {
                let own = Spot {
                    folder: None,
                    paths: None,
                    said: &spot.words(&d.shown()),
                    ..below
                };
                apache_block(site, d.block(), source, own);
            }
            "directory" | "directorymatch" | "location" | "locationmatch" | "proxy" => {
                if (source.own)(d) {
                    continue;
                }
                let path = d.args.last().map_or("", String::as_str);
                let paths = (d.name == "locationmatch" || d.name == "location" && d.arg(0) == "~")
                    .then_some(path);
                let reads = Reads::Folder.of(d.block());
                let place = match (d.name.as_str(), &site.root) {
                    ("location", _) if d.args.len() == 1 => Some(path.to_owned()),
                    ("directory", Some(root)) => path
                        .trim_end_matches('/')
                        .strip_prefix(root.trim_end_matches('/'))
                        .filter(|p| p.is_empty() || p.starts_with('/'))
                        .map(|p| {
                            if p.is_empty() {
                                "/".to_owned()
                            } else {
                                p.to_owned()
                            }
                        }),
                    _ => None,
                };
                let whole = place.as_deref() == Some("/");
                let words = d.shown();
                let above = site.root.as_deref().is_some_and(|root| {
                    d.name == "directory"
                        && root.starts_with(&format!("{}/", path.trim_end_matches('/')))
                });
                if above {
                    // A folder the site lies in: who may come in is said again closer to it.
                    let access = [
                        "require",
                        "requireall",
                        "requireany",
                        "allow",
                        "deny",
                        "order",
                    ];
                    let block: Vec<Directive> = d
                        .block()
                        .iter()
                        .filter(|x| !access.contains(&x.name.as_str()))
                        .cloned()
                        .collect();
                    let own = Spot {
                        folder: Some("/"),
                        paths,
                        said: "",
                        reads,
                        ..below
                    };
                    apache_block(site, &block, source, own);
                } else {
                    let own = Spot {
                        folder: place.as_deref(),
                        paths,
                        said: if whole { "" } else { &words },
                        reads,
                        ..below
                    };
                    apache_block(site, d.block(), source, own);
                }
            }
            "files" | "filesmatch" => {
                let php = d
                    .block()
                    .iter()
                    .find_map(|x| x.args.iter().find_map(|a| php_of(a)));
                if site.php.is_none() {
                    site.php = php;
                }
                // Refused files whose name starts with a dot are refused here as well.
                let hidden = match d.args.as_slice() {
                    [name] if d.name == "files" => name.starts_with('.'),
                    all => all.last().is_some_and(|p| dot_files(p)),
                };
                let handler = hands_to_php(d.block());
                if hidden || handler || (source.own)(d) {
                } else if folder == Some("/")
                    && let Some(lines) = closed_files(d)
                {
                    site.lines.push(lines);
                } else {
                    rest(site, d);
                }
            }
            "sethandler" | "addhandler" | "proxypassmatch" | "fcgiwrapper"
                if d.args
                    .iter()
                    .any(|a| php_of(a).is_some() || a.contains("php")) =>
            {
                if site.php.is_none() {
                    site.php = d.args.iter().find_map(|a| php_of(a));
                }
            }
            "php_value" | "php_admin_value" | "php_flag" | "php_admin_flag" => {
                let value = d.args.iter().skip(1).cloned().collect::<Vec<_>>();
                if panel_php_value(d.arg(0)) {
                } else if folder == Some("/") && !value.is_empty() {
                    site.php_values.push((d.arg(0).to_owned(), value.join(" ")));
                } else {
                    rest(site, d);
                }
            }
            "directoryindex" => {
                if folder == Some("/") {
                    site.index = d.args.clone();
                } else if !site.answers_with(&d.args) {
                    rest(site, d);
                }
            }
            "redirect" | "redirectmatch" | "redirectpermanent" | "redirecttemp"
                if folder == Some("/") && whole_redirect(site, d, &rest) => {}
            // An `.htaccess` holds these words as they are.
            "errordocument"
                if folder == Some("/")
                    && d.args.len() == 2
                    && error_line(d.arg(0), d.arg(1)).is_none()
                    && d.arg(1).starts_with('/') =>
            {
                rest(site, d);
            }
            "setenv" if folder == Some("/") => match variable_line(d.arg(0), d.arg(1)) {
                Some(line) => site.lines.push(line),
                None => rest(site, d),
            },
            "header" | "errordocument" | "redirect" | "redirectmatch" | "redirectpermanent"
            | "redirecttemp" | "addtype" | "addcharset" | "adddefaultcharset" | "setenvif"
            | "setenvifnocase"
                if folder == Some("/") =>
            {
                let words: Option<Vec<String>> = d.args.iter().map(|a| argument(a)).collect();
                match words {
                    Some(words) if !words.is_empty() => {
                        let name = match d.name.as_str() {
                            "header" => "Header",
                            "errordocument" => "ErrorDocument",
                            "redirect" => "Redirect",
                            "redirectmatch" => "RedirectMatch",
                            "redirectpermanent" => "RedirectPermanent",
                            "redirecttemp" => "RedirectTemp",
                            "addtype" => "AddType",
                            "addcharset" => "AddCharset",
                            "setenvif" => "SetEnvIf",
                            "setenvifnocase" => "SetEnvIfNoCase",
                            _ => "AddDefaultCharset",
                        };
                        site.lines.push(format!("{name} {}", words.join(" ")));
                    }
                    _ => rest(site, d),
                }
            }
            "rewriteengine" | "rewriteoptions" | "rewritebase" => {}
            "rewritecond" | "rewriterule" if spot.reads == Reads::Off => {}
            "rewritecond" => conditions.push(rewrite_condition(d, spot.reads)),
            "rewriterule" if folder == Some("/") => {
                let conditions = std::mem::take(&mut conditions);
                rewrite_rule(site, conditions, d, spot.reads, |site, d| rest(site, d));
            }
            "alias" | "aliasmatch" | "scriptalias" | "scriptaliasmatch" | "proxypass"
            | "proxypassmatch" | "proxypassreverse" => {
                // In the section of a path the address stands alone.
                let (path, target) = match d.args.as_slice() {
                    [target] => (folder, target.as_str()),
                    [path, target, ..] => (Some(path.as_str()), target.as_str()),
                    [] => (None, ""),
                };
                let proxy = path
                    .filter(|_| d.name == "proxypass")
                    .and_then(|path| Proxy::of(path, target, false, spot.words(&d.shown())));
                match proxy {
                    _ if (source.own)(d) || d.name == "proxypassreverse" => {}
                    Some(proxy) => site.proxies.push(proxy),
                    None => rest(site, d),
                }
            }
            // Read together, before the other lines.
            "require" | "requireall" | "requireany" | "requirenone" | "order" | "satisfy"
            | "allow" | "deny" => {}
            // A list of a folder's files, which no visitor gets here.
            "options" => {
                if d.args
                    .iter()
                    .any(|o| matches!(o.trim_start_matches('+'), "Indexes" | "All"))
                {
                    rest(site, d);
                }
            }
            "include" | "includeoptional" => {
                if !stock_include(d.arg(0)) && !(source.own)(d) {
                    rest(site, d);
                }
            }
            "sslverifyclient" if d.arg(0).eq_ignore_ascii_case("none") => {}
            "sslverifyclient" | "sslrequire"
                if d.name == "sslrequire" || d.arg(0).eq_ignore_ascii_case("require") =>
            {
                site.open.push(spot.words(&d.shown()));
            }
            name if apache_quiet(name) || folder.is_some() && of_passenger(name) => {}
            _ => rest(site, d),
        }
    }
}

/// Who may come in: `Require all denied`, `Deny from all` and the addresses they let in. What a
/// password asks is read with the password file.
fn apache_access(
    site: &mut Site,
    block: &[Directive],
    spot: Spot<'_>,
    rest: &impl Fn(&mut Site, &Directive),
) {
    fn gather<'a>(block: &'a [Directive], out: &mut Vec<&'a Directive>) {
        for d in block {
            match d.name.as_str() {
                "requireall" | "requireany" => gather(d.block(), out),
                "requirenone" => out.push(d),
                "require" | "allow" | "deny" | "order" | "satisfy" if !d.args.is_empty() => {
                    out.push(d);
                }
                _ => {}
            }
        }
    }
    let mut lines = Vec::new();
    gather(block, &mut lines);
    let is = |d: &Directive, name: &str, word: &str| {
        d.name == name && d.args.last().is_some_and(|a| a.eq_ignore_ascii_case(word))
    };
    let any = |name: &str, word: &str| lines.iter().any(|d| is(d, name, word));
    let asks = lines.iter().any(|d| {
        d.name == "require" && matches!(d.arg(0), "valid-user" | "user" | "group" | "ldap-user")
    });
    let last_denies = any("order", "allow,deny");
    let everyone = any("allow", "all");
    let refusal = lines.iter().find(|d| {
        is(d, "require", "denied")
            || is(d, "deny", "all") && (last_denies || !everyone)
            // Whom no `Allow` names stays out.
            || is(d, "order", "allow,deny") && !everyone
    });
    // Lines that name some of the visitors.
    let some: Vec<&&Directive> = lines
        .iter()
        .filter(|d| match d.name.as_str() {
            "allow" | "deny" => !is(d, "allow", "all") && !is(d, "deny", "all"),
            "require" => !matches!(
                d.arg(0),
                "all" | "valid-user" | "user" | "group" | "ldap-user"
            ),
            "requirenone" => true,
            _ => false,
        })
        .collect();
    // `Require method` closes nothing to a visitor who opens a page.
    let word = |d: &Directive| d.arg(0).to_ascii_lowercase();
    let guests =
        |d: &Directive| d.name == "require" && !matches!(word(d).as_str(), "not" | "method");
    let closed = match refusal {
        Some(d) => Some(*d),
        None if any("require", "granted") => None,
        None => some.iter().find(|d| guests(d)).map(|d| **d),
    };
    let Some(refusal) = closed.filter(|_| !asks) else {
        // Open to the rest, or to everyone with the password: whom it named is told.
        let told = |d: &Directive| asks || d.name != "allow";
        for d in some.into_iter().filter(|d| told(d)) {
            rest(site, d);
        }
        return;
    };
    let at = |pattern: &str| condition(URI, false, pattern, "").map(|c| vec![c]);
    let place = match (spot.folder, spot.paths) {
        (Some("/"), _) => Some(Vec::new()),
        (Some(p), _) => {
            let path = regex::escape(p.trim_end_matches('/'));
            at(&format!("^{path}(/|$)"))
        }
        (None, Some(paths)) => at(paths),
        (None, None) => None,
    };
    let Some(mut conditions) = place else {
        rest(site, refusal);
        return;
    };
    for d in some {
        let words = d.args.iter().skip(1);
        let patterns: Option<Vec<String>> = match (d.name.as_str(), d.arg(0)) {
            ("allow", _) | ("require", "ip") => words.map(|w| address_pattern(w)).collect(),
            _ => None,
        };
        match patterns {
            Some(all) => conditions.extend(
                all.iter()
                    .filter_map(|p| condition("%{REMOTE_ADDR}", true, p, "")),
            ),
            // Its visitors are refused with the rest here, and the review says so.
            None => rest(site, d),
        }
    }
    match rule_lines(conditions, "RewriteRule ^ - [F]".to_owned()) {
        Some(lines) => site.push_rules(lines),
        None => rest(site, refusal),
    }
}

/// Reads a `Redirect` that takes the whole site, or leads back to the site's own address. False
/// for one an `.htaccess` holds as it is.
fn whole_redirect(site: &mut Site, d: &Directive, rest: &impl Fn(&mut Site, &Directive)) -> bool {
    let (code, words) = match d.name.as_str() {
        "redirectpermanent" => ("301", d.args.as_slice()),
        "redirecttemp" => ("302", d.args.as_slice()),
        _ => match (d.arg(0).to_ascii_lowercase().as_str(), d.args.len()) {
            ("permanent", 3) => ("301", &d.args[1..]),
            ("temp", 3) => ("302", &d.args[1..]),
            ("seeother", 3) => ("303", &d.args[1..]),
            (_, 3) => (d.arg(0), &d.args[1..]),
            _ => ("302", d.args.as_slice()),
        },
    };
    let [from, to] = words else {
        return false;
    };
    let matched = d.name == "redirectmatch";
    let whole = if matched {
        whole_path(from)
    } else {
        from == "/"
    };
    let target = if matched {
        // The group of a whole path has its slash in one form and not in the other.
        match from.trim_start_matches('^').starts_with('(') {
            true => to.replace("$1", "/$1").replace("//$1", "/$1"),
            false => to.clone(),
        }
    } else if whole {
        format!("{}/$1", to.trim_end_matches('/'))
    } else {
        match to.strip_suffix(from.as_str()) {
            Some(start) => format!("{start}%{{REQUEST_URI}}"),
            None => to.clone(),
        }
    };
    match site.sends(&target, whole, whole, &[]) {
        Sends::ToHttps => site.force_https = true,
        Sends::PlainToHttps | Sends::Nowhere => rest(site, d),
        Sends::Elsewhere if !whole => return false,
        Sends::Elsewhere => {
            let known = matches!(code, "301" | "302" | "303" | "307" | "308");
            let rule = argument(&target)
                .filter(|t| known && !t.contains('%'))
                .map(|t| format!("RewriteRule ^/?(.*)$ {t} [R={code},L]"));
            match rule.and_then(|r| rule_lines(Vec::new(), r)) {
                Some(lines) => site.push_rules(lines),
                None => rest(site, d),
            }
        }
    }
    true
}

/// `name` with the directive's words, quoted where they need it.
fn raw(name: &str, d: &Directive) -> String {
    let mut out = name.to_owned();
    for a in &d.args {
        out.push(' ');
        if a.is_empty() || a.contains(char::is_whitespace) {
            out.push_str(&format!("\"{a}\""));
        } else {
            out.push_str(a);
        }
    }
    out
}

/// A `RewriteCond` for an `.htaccess`. In a `VirtualHost` the file of a request is not known yet:
/// its name there is the path, and the rules put the folder of the site before it themselves.
fn rewrite_condition(d: &Directive, reads: Reads) -> String {
    let mut d = d.clone();
    if reads == Reads::Host
        && let Some(subject) = d.args.first_mut()
    {
        let joined = format!("%{{DOCUMENT_ROOT}}{FILE}");
        let text = subject
            .replace("%{SCRIPT_FILENAME}", FILE)
            .replace(&format!("%{{DOCUMENT_ROOT}}/{FILE}"), &joined);
        let parts: Vec<String> = text.split(&joined).map(|p| p.replace(FILE, URI)).collect();
        *subject = parts.join(FILE);
    }
    raw("RewriteCond", &d)
}

/// A `RewriteRule` of the server's own configuration. Outside a folder's section the path it
/// matches starts with a slash an `.htaccess` does not see.
fn rewrite_rule(
    site: &mut Site,
    conditions: Vec<String>,
    d: &Directive,
    reads: Reads,
    rest: impl Fn(&mut Site, &Directive),
) {
    let target = d.arg(1);
    let mut conditions = conditions;
    let whole = whole_path(d.arg(0));
    if let Some(proxy) = proxied_rule(d, &conditions) {
        site.proxies.push(proxy);
        return;
    }
    match site.sends(target, whole, whole, &conditions) {
        Sends::ToHttps => {
            site.force_https = true;
            return;
        }
        Sends::PlainToHttps => {
            if !conditions.iter().any(|c| asks_scheme(c)) {
                conditions.insert(0, PLAIN_HTTP.to_owned());
            }
        }
        Sends::Nowhere => return rest(site, d),
        Sends::Elsewhere => {}
    }
    let mut flags = d.arg(2).trim_matches(['[', ']']).split(',').map(str::trim);
    let proxied = flags.clone().any(|f| matches!(f, "P" | "proxy"));
    let away = target.contains("://") || flags.any(|f| f.starts_with(['R', 'F', 'G']));
    let pattern = d.arg(0);
    let once = match reads {
        Reads::Host => true,
        Reads::LiteSpeed => !away && target != "-" && again(pattern, target),
        Reads::Folder | Reads::Off => false,
    };
    if once {
        conditions.insert(0, FIRST_PASS.to_owned());
    }
    let slash = pattern
        .strip_prefix("^/")
        .map(|p| format!("^/?{}", p.strip_prefix('?').unwrap_or(p)));
    // A group of the whole path holds its slash there, and here the target gives it back.
    let path_group = pattern.trim_start_matches('^').starts_with('(');
    let with_slash = |text: &str| text.replace("/$1", "$1").replace("$1", "/$1");
    let mut words = d.args.clone();
    let pattern = match slash {
        _ if reads == Reads::Folder => Some(pattern.to_owned()),
        Some(p) => Some(p),
        // Without the slash named, a group of the whole path would lose it.
        None if !pattern.contains('(') || !target.contains('$') => Some(pattern.to_owned()),
        None if reads == Reads::Host && away && whole && path_group => {
            words[1] = with_slash(target);
            conditions.iter_mut().for_each(|c| *c = with_slash(c));
            Some("^(.*)$".to_owned())
        }
        None => None,
    };
    match pattern {
        Some(p) if !proxied => {
            let rule = Directive {
                args: std::iter::once(p)
                    .chain(words.into_iter().skip(1))
                    .collect(),
                ..Directive::default()
            };
            match rule_lines(conditions, raw("RewriteRule", &rule)) {
                Some(lines) if d.args.len() > 1 => site.push_rules(lines),
                _ => rest(site, d),
            }
        }
        _ => rest(site, d),
    }
}

/// A `RewriteRule` that hands every request to a program of this server, or every one that no file
/// answers.
fn proxied_rule(d: &Directive, conditions: &[String]) -> Option<Proxy> {
    let mut flags = d.arg(2).trim_matches(['[', ']']).split(',').map(str::trim);
    if !flags.any(|f| matches!(f, "P" | "proxy")) || !whole_path(d.arg(0)) {
        return None;
    }
    let target = d.arg(1);
    let bare = ["$1", "%{REQUEST_URI}"]
        .iter()
        .find_map(|end| target.strip_suffix(end));
    let of_files = |c: &&String| c.ends_with(" !-f") || c.ends_with(" !-d");
    // A socket of the program's own page is asked for beside its pages.
    let upgrades = |c: &&String| c.to_ascii_lowercase().contains("upgrade");
    let files_first = conditions.iter().any(|c| of_files(&c));
    if !conditions.iter().all(|c| of_files(&c) || upgrades(&c)) {
        return None;
    }
    Proxy::of("/", bare.unwrap_or(target), files_first, d.shown())
}

/// What the lines of an `.htaccess` hand on to a program of their own server.
pub(super) fn proxied(block: &[Directive]) -> Vec<Proxy> {
    let mut site = Site::default();
    let source = Source {
        include: &|_| None,
        own: &|_| false,
    };
    apache_lines(&mut site, block, &source, Reads::Folder);
    site.proxies
}

fn apache_quiet(name: &str) -> bool {
    // Who may come in, and as whom.
    if matches!(
        name,
        "sslverifyclient" | "sslrequire" | "sslrequiressl" | "sslusername"
    ) {
        return false;
    }
    matches!(
        name,
        "serveradmin"
            | "customlog"
            | "transferlog"
            | "errorlog"
            | "loglevel"
            | "logformat"
            | "usecanonicalname"
            | "suexecusergroup"
            | "suexec_usergroup"
            | "assignuserid"
            | "maxclientsvhost"
            | "allowoverride"
            | "protocols"
            | "keepalive"
            | "timeout"
            | "setoutputfilter"
            | "authtype"
            | "authname"
            | "authuserfile"
            | "authgroupfile"
            | "authbasicprovider"
            | "http2push"
            | "proxypreservehost"
            | "proxyrequests"
            | "proxytimeout"
            | "requestreadtimeout"
            | "serversignature"
            | "servertokens"
            | "traceenable"
            | "fileetag"
            | "enablesendfile"
            | "enablemmap"
    ) || [
        "ssl", "expires", "deflate", "brotli", "fcgid", "action", "lsapi",
    ]
    .iter()
    .any(|start| name.starts_with(start))
}

/// The directives of an OpenLiteSpeed configuration: `name value`, `name value { ... }` and
/// `name <<<END ... END`. A directive's name is in lower case and its value is one word.
pub(super) fn litespeed(text: &str) -> Vec<Directive> {
    let mut tree = Tree::new();
    let mut lines = text.lines().take(DIRECTIVES);
    while let Some(line) = lines.next() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "}" {
            tree.close();
            continue;
        }
        let (name, value) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let value = value.trim();
        let name = name.to_ascii_lowercase();
        if let Some(value) = value.strip_suffix('{').or((name == "{").then_some("")) {
            tree.open(vec![name, value.trim().to_owned()]);
            continue;
        }
        let value = match value.strip_prefix("<<<") {
            Some(end) => {
                let end = end.trim();
                let body: Vec<&str> = lines.by_ref().take_while(|l| l.trim() != end).collect();
                body.join("\n")
            }
            None => value.to_owned(),
        };
        tree.add(Directive::new(vec![name, value], None));
    }
    tree.finish()
}

/// The site of an OpenLiteSpeed `vhost.conf`, whose `$VH_ROOT` is `home` and `$VH_NAME` `name`.
pub(super) fn litespeed_site(text: &str, home: &str, name: &str) -> Site {
    let full = |t: &str| t.replace("$VH_ROOT", home).replace("$VH_NAME", name);
    let all = litespeed(text);
    let mut site = Site::default();
    for d in all
        .iter()
        .filter(|d| matches!(d.name.as_str(), "vhdomain" | "vhaliases"))
    {
        let names = d.arg(0).split(',').map(|n| full(n.trim()));
        site.names.extend(names.filter(|n| !n.is_empty()));
    }
    let root = all.iter().find(|d| d.name == "docroot");
    let root = root.map_or(String::new(), |d| full(d.arg(0)));
    // A `realm` names the password file, a `context` the folder that asks for it.
    let realm = |wanted: &str| -> String {
        all.iter()
            .find(|d| d.name == "realm" && d.arg(0) == wanted)
            .and_then(|d| d.block().iter().find(|x| x.name == "userdb"))
            .and_then(|d| d.block().iter().find(|x| x.name == "location"))
            .map(|d| full(d.arg(0)))
            .unwrap_or_default()
    };
    let guard = |path: Option<&str>, block: &[Directive]| {
        let wanted = block
            .iter()
            .find(|d| d.name == "realm" && d.inner.is_none())?;
        let title = block.iter().find(|d| d.name == "authname");
        (!wanted.arg(0).is_empty()).then(|| Guarded {
            path: path.map(str::to_owned),
            title: title.map_or(String::new(), |d| d.arg(0).to_owned()),
            file: realm(wanted.arg(0)),
        })
    };
    site.guarded.extend(guard(Some("/"), &all));
    // The address of each program that visitors are handed on to, by the name rules know it by.
    let programs: BTreeMap<&str, &str> = all
        .iter()
        .filter(|d| d.name == "extprocessor")
        .filter_map(|d| {
            let of = |name: &str| d.block().iter().find(|x| x.name == name);
            of("type").filter(|x| x.arg(0) == "proxy")?;
            let address = of("address")?.arg(0);
            let address = address.trim_start_matches("http://");
            Some((d.arg(0), address))
        })
        .collect();
    let mut used = Vec::new();
    for d in &all {
        let value = d.arg(0);
        let inside = |name: &str| {
            d.block()
                .iter()
                .find(|x| x.name == name)
                .map_or("", |x| x.arg(0))
        };
        match d.name.as_str() {
            "docroot" => site.root = Some(full(value)),
            "vhdomain" | "vhaliases" => {}
            "index" => {
                site.index = inside("indexfiles")
                    .split(',')
                    .map(|n| n.trim().to_owned())
                    .filter(|n| !n.is_empty())
                    .collect();
            }
            "extprocessor" => match inside("type") {
                "lsapi" => {
                    static LSPHP: OnceLock<Regex> = OnceLock::new();
                    let found = re(&LSPHP, r"/lsphp([5-9])(\d)/").captures(inside("path"));
                    site.php = found.map(|c| format!("{}.{}", &c[1], &c[2]));
                    site.php_pool.workers = inside("maxconns").parse().ok().filter(|n| *n > 0);
                }
                kind => site.rest.push(format!(
                    "extprocessor {value}: {kind} {}",
                    inside("address")
                )),
            },
            "phpinioverride" => {
                for x in d.block() {
                    let (name, value) =
                        x.arg(0).split_once(char::is_whitespace).unwrap_or_default();
                    if !name.is_empty() && !panel_php_value(name) {
                        site.php_values
                            .push((name.to_owned(), value.trim().trim_matches('"').to_owned()));
                    }
                }
            }
            "vhssl" => {
                let file = |name: &str| Some(full(inside(name))).filter(|f| !f.is_empty());
                site.cert = file("certfile");
                site.key = file("keyfile");
                match inside("clientverify") {
                    "" | "0" => {}
                    "2" => site.open.push("vhssl: clientVerify 2".to_owned()),
                    asked => site.rest.push(format!("vhssl: clientVerify {asked}")),
                }
            }
            "errorpage" => {
                let url = inside("url");
                match error_line(value, url) {
                    Some(line) => site.lines.push(line),
                    None => site.rest.push(format!("errorpage {value}: {url}")),
                }
            }
            "rewrite" => {
                let off = d
                    .block()
                    .iter()
                    .any(|x| x.name == "enable" && x.arg(0) == "0");
                for x in d.block().iter().filter(|x| !off && x.name == "rules") {
                    let mut rules = x.arg(0).to_owned();
                    for (program, address) in &programs {
                        let named = format!("://{program}/");
                        if rules.contains(&named) {
                            rules = rules.replace(&named, &format!("://{address}/"));
                            used.push(*program);
                        }
                    }
                    litespeed_rules(&mut site, &rules, name);
                }
            }
            "context" => {
                site.guarded.extend(guard(Some(value), d.block()));
                let kind = inside("type");
                let moved = !matches!(kind, "" | "null" | "NULL");
                let handler = inside("handler");
                let words = format!("context {value}: {kind} {handler}");
                let proxy = programs
                    .get_key_value(handler)
                    .filter(|_| kind == "proxy")
                    .and_then(|(program, address)| {
                        used.push(*program);
                        Proxy::of(value, &format!("http://{address}"), false, words)
                    });
                if let Some(proxy) = proxy {
                    site.proxies.push(proxy);
                } else if !value.contains("well-known") && moved {
                    site.rest.push(
                        format!("context {value}: {kind} {}", inside("handler"))
                            .trim()
                            .to_owned(),
                    );
                }
                let at = |path: &str| match path.replace("$DOC_ROOT", &root) {
                    p if p.starts_with('/') => p.trim_end_matches('/').to_owned(),
                    p => join(&root, p.trim_end_matches('/')),
                };
                let (place, expression) = match value.strip_prefix("exp:") {
                    Some(p) => (p.trim().to_owned(), true),
                    None => (format!("^{}", regex::escape(value)), false),
                };
                let location = full(inside("location"));
                let elsewhere = !location.is_empty()
                    && (expression || at(&location) != at(value.trim_start_matches('/')));
                if !value.contains("well-known") && !moved && elsewhere {
                    site.rest
                        .push(format!("context {value}: location {location}"));
                }
                if inside("allowbrowse") == "0" {
                    let refused = condition(URI, false, &place, "")
                        .and_then(|c| rule_lines(vec![c], "RewriteRule ^ - [F]".to_owned()));
                    match refused {
                        Some(lines) => site.push_rules(lines),
                        None => site.rest.push(format!("context {value}: allowBrowse 0")),
                    }
                }
                if !value.contains("well-known") {
                    let lists = d.block().iter().find(|x| x.name == "accesscontrol");
                    let lists = lists.map_or(d.block(), Directive::block);
                    litespeed_access(&mut site, Some((value, &place)), lists);
                    for line in inside("extraheaders").lines().map(str::trim) {
                        match litespeed_header(line).filter(|_| value == "/") {
                            _ if line.is_empty() => {}
                            Some(header) => site.lines.push(header),
                            None => site
                                .rest
                                .push(format!("context {value}: extraHeaders {line}")),
                        }
                    }
                    let more = d.block().iter().filter(|x| !litespeed_quiet(x));
                    let named = more.map(|x| format!("context {value}: {}", litespeed_shown(x)));
                    site.rest.extend(named);
                }
            }
            "accesscontrol" => litespeed_access(&mut site, None, d.block()),
            "websocket" => site
                .rest
                .push(format!("websocket {value}: {}", inside("address"))),
            "hotlinkctrl" => {
                if inside("enablehotlinkctrl") == "1" {
                    site.rest.push("hotlinkCtrl".to_owned());
                }
            }
            _ if litespeed_quiet(d) => {}
            _ => site.rest.push(litespeed_shown(d)),
        }
    }
    // A program that a path of the site leads to is named with that path.
    let named = |line: &String| {
        used.iter()
            .any(|name| line.starts_with(&format!("extprocessor {name}: ")))
    };
    site.rest.retain(|line| !named(line));
    site.rest.dedup();
    site
}

/// Whom an access list of OpenLiteSpeed refuses, as rules for the site or for one `context`: its
/// path and that path as an expression. Of the entries that fit a visitor the narrowest decides,
/// and one that none fits comes in.
fn litespeed_access(site: &mut Site, context: Option<(&str, &str)>, lists: &[Directive]) {
    // An entry with the bits of its network and its expression, which "all" does without.
    type Listed = (String, u8, Option<String>);
    let entries = |name: &str| -> Vec<Listed> {
        let list = lists.iter().find(|x| x.name == name);
        let words = list.map_or("", |x| x.arg(0)).split([',', ' ', '\t', '\n']);
        let words = words.map(str::trim).filter(|w| !w.is_empty());
        words
            .map(|word| {
                // `T` behind an address is one that the server trusts.
                let who = word.strip_suffix('T').unwrap_or(word);
                if who == "*" || who.eq_ignore_ascii_case("all") {
                    return (word.to_owned(), 0, None);
                }
                let short = who.trim_end_matches('*').trim_end_matches('.');
                let parts = short.split('.').count();
                let who = match short.contains([':', '/']) || parts > 3 {
                    true => who.to_owned(),
                    false => format!("{short}{}/{}", ".0".repeat(4 - parts), parts * 8),
                };
                let bits = who.split_once('/').and_then(|(_, b)| b.parse().ok());
                (word.to_owned(), bits.unwrap_or(128), address_pattern(&who))
            })
            .collect()
    };
    let said = |word: &str| match context {
        Some((path, _)) => format!("context {path}: accessControl {word}"),
        None => format!("accessControl {word}"),
    };
    let (allowed, denied) = (entries("allow"), entries("deny"));
    for (word, bits, who) in &denied {
        let mut conditions = Vec::new();
        conditions.extend(context.map(|(_, place)| condition(URI, false, place, "")));
        for (_, _, inner) in allowed.iter().filter(|(_, inner, _)| inner > bits) {
            let inner = inner.as_deref();
            conditions.extend(inner.map(|p| condition("%{REMOTE_ADDR}", true, p, "")));
        }
        conditions
            .extend((*bits > 0).then(|| condition("%{REMOTE_ADDR}", false, who.as_deref()?, "")));
        let conditions: Option<Vec<String>> = conditions.into_iter().collect();
        match conditions.and_then(|c| rule_lines(c, "RewriteRule ^ - [F]".to_owned())) {
            Some(lines) => site.push_rules(lines),
            None => site.open.push(said(&format!("deny {word}"))),
        }
    }
    // Its visitors are refused with the rest here, and the review says so.
    let lost = allowed
        .iter()
        .filter(|(_, bits, who)| who.is_none() && denied.iter().any(|(_, outer, _)| bits > outer));
    let lost = lost.map(|(word, _, _)| said(&format!("allow {word}")));
    site.rest.extend(lost.collect::<Vec<_>>());
}

/// A header OpenLiteSpeed adds, `Name: value` or as Apache writes it, as a line of an `.htaccess`.
fn litespeed_header(line: &str) -> Option<String> {
    let set = line.strip_prefix("Header ").map(str::trim_start);
    let set = set.map(|l| l.strip_prefix("always ").unwrap_or(l).trim_start());
    let (name, value) = match set.and_then(|l| l.strip_prefix("set ")) {
        Some(set) => set.trim().split_once(char::is_whitespace)?,
        None => line.split_once(':')?,
    };
    header_line(name.trim(), value.trim().trim_matches('"'))
}

/// Settings of OpenLiteSpeed that are read with others, that say how it works, or that ask for
/// nothing.
fn litespeed_quiet(d: &Directive) -> bool {
    let value = d.arg(0);
    match d.name.as_str() {
        "phpinioverride" => d.block().is_empty(),
        "adddefaultcharset" => value.eq_ignore_ascii_case("off"),
        "rewrite" => {
            let is = |name: &str| d.block().iter().find(|x| x.name == name);
            let off = is("enable").is_none_or(|x| x.arg(0) == "0");
            off || is("rules").is_none_or(|x| x.arg(0).trim().is_empty())
        }
        // Its cache; the other modules act on what a visitor asks or gets.
        "module" => value.contains("cache"),
        name => [
            "accesscontrol",
            "accesslog",
            "adminemails",
            "allow",
            "allowbrowse",
            "allowsymbollink",
            "authname",
            "cgidgid",
            "cgroups",
            "chrootmode",
            "chrootpath",
            "configfile",
            "deny",
            "enablebr",
            "enablecontextac",
            "enableexpires",
            "enablegzip",
            "enableipgeo",
            "enablescript",
            "errorlog",
            "expires",
            "expiresbytype",
            "expiresdefault",
            "extraheaders",
            "followsymbollink",
            "gid",
            "group",
            "handler",
            "listeners",
            "location",
            "maxkeepalivereq",
            "note",
            "realm",
            "restrained",
            "scripthandler",
            "setuidmode",
            "smartkeepalive",
            "type",
            "uid",
            "user",
            "vhname",
            "vhroot",
        ]
        .contains(&name),
    }
}

/// A setting of OpenLiteSpeed as one line, for the review.
fn litespeed_shown(d: &Directive) -> String {
    let mut line = d.shown();
    let within = d.block().iter().map(Directive::shown);
    let within: Vec<String> = within.collect();
    if !within.is_empty() {
        line.push_str(&format!(" {{ {} }}", within.join("; ")));
    }
    clip(line.trim(), 160)
}

/// The rewrite rules of a `vhost.conf`, without the block CyberPanel puts there itself.
fn litespeed_rules(site: &mut Site, rules: &str, name: &str) {
    let mut own = false;
    let mut kept = String::new();
    for line in rules.lines() {
        match line.trim() {
            l if l.starts_with("# BEGIN CyberPanel") => own = true,
            l if l.starts_with("# END CyberPanel") => own = false,
            l if !own => {
                kept.push_str(l);
                kept.push('\n');
            }
            _ => {}
        }
    }
    let nothing = Source {
        include: &|_| None,
        own: &|_| false,
    };
    let own = [name.to_owned(), format!("www.{name}")];
    let mut found = Site {
        names: [site.names.as_slice(), &own].concat(),
        ..Site::default()
    };
    apache_lines(
        &mut found,
        &apache(&kept, &nothing),
        &nothing,
        Reads::LiteSpeed,
    );
    site.force_https |= found.force_https;
    site.push_rules(found.rewrites());
    site.rest.extend(found.rest);
    site.proxies.extend(found.proxies);
}

/// What [`nginx_sites`] and [`apache_site`] pass over without a word, as every panel writes it
/// for each site. Where an administrator added the directives by hand, each of them is meant and
/// the review names it.
pub(super) fn passed_over(all: &[Directive]) -> Vec<String> {
    let mut out = Vec::new();
    for d in all {
        let silent = match d.name.as_str() {
            "add_header" => {
                d.arg(1).contains('$') || d.arg(0).eq_ignore_ascii_case("cache-control")
            }
            "addhandler" | "sethandler" => true,
            "options" => d.args.iter().any(|o| {
                let on = o.trim_start_matches('+').to_ascii_lowercase();
                matches!(
                    on.as_str(),
                    "includes" | "includesnoexec" | "execcgi" | "multiviews"
                )
            }),
            // These are read.
            "proxy_pass" | "fastcgi_param" | "internal" | "satisfy" | "listen" => false,
            name if name.starts_with("auth") => false,
            name => quiet(name) || apache_quiet(name),
        };
        if silent {
            out.push(d.shown());
        }
        out.extend(passed_over(d.block()));
    }
    out
}

/// The most directives the configuration of a whole server may hold with its included files.
const SERVER_DIRECTIVES: usize = 500_000;

/// The directives of everything one web server runs with, which is many times what one site's
/// configuration holds. None when even this is not all of it.
pub(super) fn whole(text: &str, source: &Source<'_>, apache: bool) -> Option<Vec<Directive>> {
    let mut left = SERVER_DIRECTIVES;
    let read = if apache { apache_at } else { nginx_at };
    let all = read(text, source, 0, &mut left);
    (left > 0).then_some(all)
}

/// What the settings of a whole server say of each of its sites.
#[derive(Default)]
pub(super) struct Above<'a> {
    /// The sections of Apache outside its `VirtualHost` ones.
    sections: Vec<&'a Directive>,
    /// Who may come in and the character set, by nginx's `http` block.
    access: Vec<&'a Directive>,
    /// The character set of every site of Apache: the stock file of Enterprise Linux names one.
    charset: Option<&'a Directive>,
}

/// Lines of Apache that say who may come in.
fn of_access(name: &str) -> bool {
    name.starts_with("require") || matches!(name, "allow" | "deny" | "order" | "satisfy")
}

/// The path of a section of Apache's as an expression, one of its own for `Match` and `~`.
fn section_pattern(d: &Directive) -> String {
    let path = d.args.last().map_or("", String::as_str);
    if d.name.ends_with("match") || d.arg(0) == "~" {
        return path.to_owned();
    }
    let path = regex::escape(path.trim_end_matches('/'));
    let path = path.replace("\\*", "[^/]*").replace("\\?", "[^/]");
    format!("^{path}(?:/|$)")
}

/// The folder every path of an expression lies in, as far as it is written out.
fn written_out(pattern: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = pattern.strip_prefix('^')?.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.extend(chars.next()),
            '(' | '[' | '.' | '*' | '+' | '?' | '$' | '|' | '{' => break,
            c => out.push(c),
        }
    }
    Some(out)
}

/// Lines that stand outside every site and that [`Above`] gives to none, of which the review has to
/// say that they counted. Rewrite rules there count for no `VirtualHost`.
pub(super) fn loose(all: &[Directive]) -> Vec<String> {
    let mut out = Vec::new();
    for d in all {
        match d.name.as_str() {
            _ if d.name == "http" || transparent(d) => out.extend(loose(d.block())),
            "directory" | "directorymatch" | "location" | "locationmatch" | "files"
            | "filesmatch" | "virtualhost" | "server" | "listen" | "loadmodule" | "upstream"
            | "include" | "includeoptional" => {}
            name if Above::kind(name).is_some()
                || name == "adddefaultcharset"
                || name.starts_with("rewrite")
                || quiet(name)
                || apache_quiet(name) => {}
            _ => out.push(d.shown()),
        }
    }
    out
}

impl<'a> Above<'a> {
    /// Keeps the lines of a file that stand outside every site.
    pub(super) fn keep_all(&mut self, all: &'a [Directive]) {
        for d in all {
            self.keep(d);
            if d.name == "http" || transparent(d) {
                self.keep_all(d.block());
            }
        }
    }

    /// Keeps `d`, which stands outside every site, where it counts for them.
    pub(super) fn keep(&mut self, d: &'a Directive) {
        let says = |x: &Directive, words: &[&str]| {
            x.args.iter().any(|a| words.iter().any(|w| a.contains(w)))
        };
        // The pages of the server's own state, PHP's coloured sources and the page of a server
        // without a site, as every distribution sets them up.
        let own = [
            "server-status",
            "server-info",
            "ldap-status",
            "balancer-manager",
            "php-source",
            "noindex.html",
        ];
        match d.name.as_str() {
            "directory" | "directorymatch" | "location" | "locationmatch" | "files"
            | "filesmatch" => {
                if !d.block().iter().any(|x| says(x, &own)) {
                    self.sections.push(d);
                }
            }
            "http" => {
                let access = d.block().iter().filter(|x| Self::kind(&x.name).is_some());
                self.access.extend(access);
            }
            "adddefaultcharset" => self.charset = Some(d),
            _ => {}
        }
    }

    /// Lines a `server` block takes from the `http` block unless it has one of the same kind.
    fn kind(name: &str) -> Option<&str> {
        match name {
            "allow" | "deny" => Some("allow"),
            "auth_basic" | "auth_basic_user_file" | "satisfy" | "ssl_verify_client" | "charset" => {
                Some(name)
            }
            _ => None,
        }
    }

    /// The `VirtualHost` or the `server` block `host` with the lines above it that count for it.
    pub(super) fn with(&self, host: &Directive) -> Directive {
        let own = host.block();
        let mut inner: Vec<Directive> = if host.name == "virtualhost" {
            let charset = self.charset.into_iter().cloned();
            charset.chain(self.sections_of(own)).collect()
        } else {
            let said = |kind: Option<&str>| own.iter().any(|d| Self::kind(&d.name) == kind);
            let more = self.access.iter().filter(|d| !said(Self::kind(&d.name)));
            more.map(|d| (*d).clone()).collect()
        };
        inner.extend(own.iter().cloned());
        Directive {
            inner: Some(inner),
            ..host.clone()
        }
    }

    /// The sections for the folder of a site, for the folders it lies in and for what lies in it.
    /// Of those that say who may come into the folder the closest counts, and of two for one folder
    /// the one of the site.
    fn sections_of(&self, own: &[Directive]) -> Vec<Directive> {
        let Some(root) = root_of(own) else {
            return Vec::new();
        };
        let root = root.trim_end_matches('/');
        // What every distribution says of `/` holds for no site.
        let every = |pattern: &str| pattern == "^(?:/|$)";
        let covers = |d: &Directive| {
            let pattern = section_pattern(d);
            let found = |r: Regex| r.is_match(root) || r.is_match(&format!("{root}/"));
            d.name.starts_with("directory")
                && !every(&pattern)
                && Regex::new(&pattern).is_ok_and(found)
        };
        let depth = |d: &Directive| {
            d.args
                .last()
                .map_or(0, |p| p.trim_end_matches('/').matches('/').count())
        };
        let tells = |d: &Directive| d.block().iter().any(|x| of_access(&x.name));
        let asks = |d: &Directive| {
            let named = |x: &Directive| {
                x.name == "require" && matches!(x.arg(0), "valid-user" | "user" | "group")
            };
            d.block()
                .iter()
                .any(|x| named(x) || x.block().iter().any(named))
        };
        let mut over: Vec<&Directive> = self
            .sections
            .iter()
            .copied()
            .filter(|d| covers(d))
            .collect();
        over.sort_by_key(|d| depth(d));
        let of_site = own
            .iter()
            .filter(|d| covers(d) && tells(d))
            .max_by_key(|d| depth(d));
        let closest = over.iter().copied().rfind(|d| tells(d));
        let decides = closest.filter(|d| of_site.is_none_or(|own| depth(own) < depth(d)));
        let password = decides.or(of_site).is_some_and(asks);
        let mut out = Vec::new();
        let mut lines = Vec::new();
        for d in over {
            let at_root = d.name != "directory"
                || d.args
                    .last()
                    .is_some_and(|p| p.trim_end_matches('/') == root);
            // The rules of a folder above count from that folder.
            let (rules, others): (Vec<_>, Vec<_>) = d
                .block()
                .iter()
                // `Options` are a distribution's own there, with the list of files nobody gets here.
                .filter(|x| !of_access(&x.name) && x.name != "options")
                .filter(|x| password || !x.name.starts_with("auth"))
                .cloned()
                .partition(|x| !at_root && x.name.starts_with("rewrite"));
            lines.extend(others);
            if !rules.is_empty() {
                out.push(Directive {
                    inner: Some(rules),
                    ..d.clone()
                });
            }
        }
        let access = decides.into_iter().flat_map(Directive::block);
        lines.extend(access.filter(|x| of_access(&x.name)).cloned());
        if !lines.is_empty() {
            out.push(Directive {
                name: "directory".to_owned(),
                args: vec![root.to_owned()],
                inner: Some(lines),
            });
        }
        for d in self.sections.iter().filter(|d| !covers(d)) {
            if d.name.starts_with("directory") {
                let pattern = section_pattern(d);
                let folder = written_out(&pattern).unwrap_or_default();
                let apart = !folder.starts_with(&format!("{root}/")) && !root.starts_with(&folder);
                // Files and folders that begin with a dot are refused here already.
                let hidden = d.args.last().is_some_and(|p| p.contains("/\\."));
                if apart || hidden || every(&pattern) {
                    continue;
                }
            }
            let mut d = (*d).clone();
            // The same section of the site itself decides who may come in.
            let again = |x: &Directive| x.name == d.name && x.args == d.args && tells(x);
            if own.iter().any(again)
                && let Some(inner) = &mut d.inner
            {
                inner.retain(|x| !of_access(&x.name));
            }
            out.push(d);
        }
        out
    }
}

/// The site one `VirtualHost` of Apache or one `server` block of nginx makes.
pub(super) fn one_host(host: &Directive, source: &Source<'_>) -> Site {
    if host.name != "virtualhost" {
        return nginx_site(host.block(), source);
    }
    let mut site = Site {
        names: names_of(host.block()),
        secure: secure_host(host),
        ..Site::default()
    };
    apache_lines(&mut site, host.block(), source, Reads::Host);
    site
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: Source<'_> = Source {
        include: &|_| None,
        own: &|_| false,
    };

    fn nginx_one(text: &str) -> Site {
        let mut sites = nginx_sites(text, &PLAIN);
        assert_eq!(sites.len(), 1);
        sites.remove(0)
    }

    #[test]
    fn nginx_blocks_quotes_comments_and_variables_are_read_as_nginx_reads_them() {
        let text = "# a comment { ;\nserver{listen 80;server_name a.example \"b.example\";\n\
                    set $x \"a;b{c}\"; root /srv/a/${sub}/x; location ~ \"^/x{2}\\.php$\" { return 403; } }";
        let all = nginx(text, &PLAIN);
        assert_eq!(all.len(), 1);
        let server = all[0].block();
        assert_eq!(server[1].args, ["a.example", "b.example"]);
        assert_eq!(server[2].args, ["$x", "a;b{c}"]);
        assert_eq!(server[3].args, ["/srv/a/${sub}/x"]);
        assert_eq!(server[4].args, ["~", "^/x{2}\\.php$"]);
        // A file cut in the middle still gives what it holds.
        let cut = nginx_sites(
            "server { server_name a.example; location / { deny all;",
            &PLAIN,
        );
        assert_eq!(cut[0].names, ["a.example"]);
    }

    #[test]
    fn a_whole_site_and_a_folder_that_ask_for_a_password_are_found() {
        let site = nginx_one(
            "server { server_name a.example; root /srv/a; auth_basic \"Staff\"; auth_basic_user_file /etc/a.pass;
             location ~* ^/admin* { auth_basic \"Admins\"; auth_basic_user_file /etc/b.pass; }
             location ^~ /private/files/ { auth_basic On; auth_basic_user_file /etc/c.pass; }
             location ~ \\.(pdf|doc)$ { auth_basic Docs; auth_basic_user_file /etc/d.pass; }
             location /.well-known/ { auth_basic off; } }",
        );
        let found: Vec<(Option<&str>, &str, &str)> = site
            .guarded
            .iter()
            .map(|g| (g.path.as_deref(), g.title.as_str(), g.file.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                (Some("/"), "Staff", "/etc/a.pass"),
                (Some("/admin"), "Admins", "/etc/b.pass"),
                (Some("/private/files"), "On", "/etc/c.pass"),
                (None, "Docs", "/etc/d.pass"),
            ]
        );
        assert!(site.rest.is_empty(), "{:?}", site.rest);
    }

    #[test]
    fn a_folder_with_its_own_php_does_not_give_it_to_the_site() {
        let site = nginx_one(
            "server { server_name bob.example; root /srv/bob; \
             location ^~ /wiki { location ~ \\.php$ { include enable-php-74.conf; } } \
             include enable-php-82.conf; }",
        );
        assert_eq!(site.php.as_deref(), Some("8.2"));
        assert_eq!(site.rest, ["/wiki runs PHP 7.4"]);
        let site = nginx_one(
            "server { server_name bob.example; root /srv/bob; \
             location /app { fastcgi_pass unix:/run/php/php8.3-fpm.sock; } }",
        );
        assert_eq!(site.php.as_deref(), Some("8.3"));
    }

    #[test]
    fn the_front_script_and_the_rewrites_of_nginx_become_rules_of_an_htaccess() {
        let site = nginx_one(
            "server { server_name a.example; root /srv/a/public; index index.php index.html;
             if ($server_port !~ 443){ rewrite ^(/.*)$ https://$host$1 permanent; }
             location / { try_files $uri $uri/ /index.php?$args; }
             location = /old { return 301 https://b.example$request_uri; }
             rewrite ^/news(.*) https://b.example/archive/$1 permanent;
             location /shop { if (!-e $request_filename) { rewrite ^/shop/(.*)$ /shop/index.php?s=$1 last; } }
             include enable-php-74.conf; }",
        );
        assert!(site.force_https);
        assert_eq!(site.php.as_deref(), Some("7.4"));
        assert_eq!(
            site.rewrites(),
            [
                "RewriteCond %{REQUEST_URI} ^/news(.*)",
                "RewriteRule ^ https://b.example/archive/%1 [R=301,L]",
                "RewriteCond %{REQUEST_URI} ^/old$",
                "RewriteRule ^ https://b.example%{REQUEST_URI} [R=301,L]",
                "RewriteCond %{REQUEST_URI} ^/shop",
                FIRST_PASS,
                "RewriteCond %{REQUEST_FILENAME} !-f",
                "RewriteCond %{REQUEST_FILENAME} !-d",
                "RewriteCond %{REQUEST_URI} ^/shop/(.*)$",
                "RewriteRule ^ /shop/index.php?s=%1 [L,QSA]",
                "RewriteCond %{REQUEST_FILENAME} !-f",
                "RewriteCond %{REQUEST_FILENAME} !-d",
                "RewriteRule ^ /index.php [END]",
            ]
        );
        assert!(site.rest.is_empty(), "{:?}", site.rest);
        // The usual index names need no line of their own.
        assert!(
            !site
                .htaccess()
                .iter()
                .any(|l| l.starts_with("DirectoryIndex"))
        );
    }

    #[test]
    fn an_exact_path_is_asked_before_an_expression_that_matches_it() {
        let site = nginx_one(
            "server { server_name a.example; root /srv/a/public;
             location / { try_files $uri /index.php?$query_string; }
             location = /index.php { fastcgi_pass unix:/run/php/php8.3-fpm.sock; }
             location = /health { return 204; }
             location ~ \\.php$ { return 404; }
             location ~ (?<!x)\\.phtml$ { return 404; } }",
        );
        assert_eq!(
            site.rewrites(),
            [
                "RewriteCond %{REQUEST_URI} \\.php$",
                "RewriteCond %{REQUEST_URI} !^/index\\.php$",
                "RewriteRule ^ - [R=404,L]",
                "RewriteCond %{REQUEST_URI} (?<!x)\\.phtml$",
                "RewriteCond %{REQUEST_URI} !^/index\\.php$",
                "RewriteCond %{REQUEST_URI} !^/health$",
                "RewriteRule ^ - [R=404,L]",
                "RewriteCond %{REQUEST_FILENAME} !-f",
                "RewriteCond %{REQUEST_FILENAME} !-d",
                "RewriteRule ^ /index.php [END]",
            ]
        );
        // PHP gets a visitor's sign-in, as it did from nginx, and no notice says so.
        assert!(site.htaccess().contains(&PASSES_SIGN_IN.to_owned()));
        assert_eq!(told_lines(&[PASSES_SIGN_IN.to_owned()]).count(), 0);
    }

    #[test]
    fn a_path_closed_to_all_but_some_addresses_stays_closed() {
        let site = nginx_one(
            "server { server_name a.example; root /srv/a; deny 203.0.113.9;
             location ^~ /internal/ { allow 192.0.2.0/24; allow 198.51.100.0/22; deny all; }
             location ~* /(?:uploads|files)/.*.php$ { deny all; return 404; }
             location ~ /\\.(?!well-known\\/) { deny all; return 404; } }",
        );
        assert_eq!(
            site.rewrites(),
            [
                // The folder with lines of its own does not take those of the site.
                "RewriteCond %{REQUEST_URI} !^/internal/",
                "RewriteCond %{REMOTE_ADDR} ^203\\.0\\.113\\.9$",
                "RewriteRule ^ - [F]",
                "RewriteCond %{REQUEST_URI} /(?:uploads|files)/.*.php$ [NC]",
                "RewriteRule ^ - [F]",
                "RewriteCond %{REQUEST_URI} /(?:uploads|files)/.*.php$ [NC]",
                "RewriteRule ^ - [R=404,L]",
                "RewriteCond %{REQUEST_URI} ^/internal/",
                "RewriteCond %{REMOTE_ADDR} !^192\\.0\\.2\\.",
                "RewriteRule ^ - [F]",
            ]
        );
        // The network no expression can say is refused with the rest, and named.
        assert_eq!(site.rest, ["location ^~ /internal/: allow 198.51.100.0/22"]);
    }

    #[test]
    fn what_no_htaccess_can_do_is_named() {
        let own = |d: &Directive| d.arg(0).starts_with("http://192.0.2.7:8080");
        let source = Source {
            include: &|p| (p == "/etc/extra.conf").then(|| vec!["limit_rate 512k;".to_owned()]),
            own: &own,
        };
        let sites = nginx_sites(
            "http { server { server_name a.example; root /srv/a; include /etc/extra.conf; include /etc/gone.conf;
             location / { proxy_pass http://192.0.2.7:8080; add_header X-Cache $upstream_cache_status; }
             location /app { proxy_pass http://127.0.0.1:3000; proxy_set_header Host $host; }
             location /files/ { alias /srv/shared/; }
             add_header X-Trial \"limits\"; error_page 404 /404.html; error_page 497 https://$host$request_uri;
             location ~ .*\\.(jpg|png)$ { expires 30d; valid_referers none a.example; if ($invalid_referer){ return 404; } } } }",
            &source,
        );
        assert_eq!(
            sites[0].rest,
            [
                "limit_rate 512k",
                "include /etc/gone.conf",
                "location /files/: alias /srv/shared/",
                "location ~ .*\\.(jpg|png)$: if ($invalid_referer) { return 404 }",
            ]
        );
        let handed = &sites[0].proxies[0];
        assert_eq!((handed.path.as_str(), handed.to.as_str()), ("/app", "3000"));
        assert_eq!(
            sites[0].lines,
            [
                "Header always set X-Trial \"limits\"",
                "ErrorDocument 404 /404.html"
            ]
        );
    }

    #[test]
    fn a_virtual_host_gives_its_folder_its_password_and_its_own_lines() {
        let source = Source {
            include: &|_| None,
            own: &|d| d.name == "alias" && d.arg(0) == "/vstats/",
        };
        let sites = apache_sites(
            "<VirtualHost 192.0.2.7:8080>\n ServerName a.example\n ServerAlias www.a.example b.example\n\
             DocumentRoot \"/home/u/web/a.example/public_html/public\"\n Alias /vstats/ /home/u/stats/\n\
             <Directory /home/u/web/a.example/public_html/public/staff>\n AuthType Basic\n AuthName \"Staff only\"\n\
             AuthUserFile /home/u/staff.pass\n Require valid-user\n </Directory>\n\
             <FilesMatch \\.php$>\n SetHandler \"proxy:unix:/run/php/php8.1-fpm-a.sock|fcgi://localhost\"\n </FilesMatch>\n\
             php_admin_value open_basedir /home/u\n php_admin_value memory_limit 512M\n php_admin_value disable_functions mail\n\
             ProxyPass /app http://127.0.0.1:3000/\n Header set X-One \"two words\"\n\
             RewriteEngine On\n RewriteCond %{HTTPS} off\n RewriteRule ^(.*)$ https://%{HTTP_HOST}%{REQUEST_URI} [R=301,L]\n\
             RewriteRule ^/go/(.*)$ /target/$1 [L]\n</VirtualHost>\n",
            &source,
        );
        let site = &sites[0];
        assert_eq!(site.names, ["a.example", "www.a.example", "b.example"]);
        assert_eq!(
            site.root.as_deref(),
            Some("/home/u/web/a.example/public_html/public")
        );
        assert_eq!(site.php.as_deref(), Some("8.1"));
        assert_eq!(site.guarded[0].path.as_deref(), Some("/staff"));
        assert_eq!(site.guarded[0].title, "Staff only");
        assert!(site.force_https);
        assert_eq!(
            site.rewrites(),
            [FIRST_PASS, "RewriteRule ^/?go/(.*)$ /target/$1 [L]"]
        );
        assert_eq!(site.rest, ["proxypass /app http://127.0.0.1:3000/"]);
        assert_eq!(
            site.htaccess(),
            [
                "<IfModule mod_rewrite.c>",
                "RewriteEngine On",
                FIRST_PASS,
                "RewriteRule ^/?go/(.*)$ /target/$1 [L]",
                "</IfModule>",
                "<IfModule mod_headers.c>",
                "Header set X-One \"two words\"",
                "</IfModule>",
                "php_value memory_limit \"512M\"",
            ],
            "what no .user.ini holds is no line of the file"
        );
        assert!(
            site.php_values
                .contains(&("disable_functions".to_owned(), "mail".to_owned()))
        );
    }

    #[test]
    fn a_program_of_the_server_is_told_from_an_address_elsewhere_and_from_a_changed_path() {
        let to = |site: &Site| -> Vec<String> {
            let all = site.proxies.iter();
            all.map(|p| format!("{} {} {}", p.path, p.to, p.files_first))
                .collect()
        };
        let nginx = |lines: &str| {
            to(&nginx_one(&format!(
                "server {{ server_name a.example; root /srv/a; {lines} }}"
            )))
        };
        assert_eq!(
            nginx("location / { proxy_pass http://127.0.0.1:3000; }"),
            ["/ 3000 false"]
        );
        assert_eq!(
            nginx("location / { proxy_pass http://unix:/run/a.sock:/; }"),
            ["/ /run/a.sock false"]
        );
        // Another place sends files itself, or the program is asked only where no file answers.
        let files =
            "location /static/ { expires 30d; } location / { proxy_pass http://localhost:3000/; }";
        assert_eq!(nginx(files), ["/ 3000 true"]);
        let first = "location / { try_files $uri @app; } location @app { proxy_pass http://127.0.0.1:3000; }";
        assert_eq!(nginx(first), ["/ 3000 true"]);
        for other in [
            "location / { proxy_pass http://192.0.2.7:3000; }",
            "location / { proxy_pass https://127.0.0.1:3000; }",
            "location /api/ { proxy_pass http://127.0.0.1:3000/; }",
            "location ~ ^/x { proxy_pass http://127.0.0.1:3000; }",
        ] {
            assert!(nginx(other).is_empty(), "{other}");
        }
        let apache = |lines: &str| {
            to(&apache_one(&format!(
                "<VirtualHost *:80>\nServerName a.example\nDocumentRoot /srv/a\n{lines}\n</VirtualHost>"
            )))
        };
        for (lines, one) in [
            ("ProxyPass / http://127.0.0.1:3000/", "/ 3000 false"),
            (
                "<Location /api>\nProxyPass http://127.0.0.1:3000/api\n</Location>",
                "/api 3000 false",
            ),
            (
                "RewriteEngine On\nRewriteCond %{REQUEST_FILENAME} !-f\nRewriteRule ^/?(.*)$ http://127.0.0.1:3000/$1 [P,L]",
                "/ 3000 true",
            ),
        ] {
            assert_eq!(apache(lines), [one], "{lines}");
        }
        let hosts = "RewriteEngine On\nRewriteCond %{HTTP_HOST} ^b\\.example$\nRewriteRule ^(.*)$ http://127.0.0.1:3000/$1 [P,L]";
        assert!(apache(hosts).is_empty());
        let litespeed = litespeed_site(
            "docRoot $VH_ROOT/public_html\nextprocessor node {\n type proxy\n address http://127.0.0.1:3000\n}\n\
             context / {\n type proxy\n handler node\n}\n",
            "/home/a.example",
            "a.example",
        );
        assert_eq!(to(&litespeed), ["/ 3000 false"]);
        assert!(litespeed.rest.is_empty(), "{:?}", litespeed.rest);
    }

    #[test]
    fn a_litespeed_site_gives_its_folder_its_php_and_its_rules() {
        let site = litespeed_site(
            "docRoot                   $VH_ROOT/public_html/web\nvhDomain                  $VH_NAME\n\
             index  {\n  useServer               0\n  indexFiles              home.html, index.php\n}\n\
             extprocessor cyber1 {\n  type                    lsapi\n  path                    /usr/local/lsws/lsphp83/bin/lsphp\n}\n\
             extprocessor node {\n  type                    proxy\n  address                 127.0.0.1:3000\n}\n\
             phpIniOverride  {\nphp_admin_value open_basedir \"/tmp:$VH_ROOT\"\nphp_value memory_limit \"300M\"\n}\n\
             rewrite  {\n  enable                  1\n  rules                   <<<END_rules\n# BEGIN CyberPanel sensitive-file denials\n\
             RewriteRule (^|/)\\.env - [F,L]\n# END CyberPanel sensitive-file denials\nRewriteRule ^/go$ /there [R=302,L]\n  END_rules\n}\n\
             realm Staff {\n  userDB  {\n    location              /usr/local/lsws/conf/vhosts/x/htpasswd\n  }\n}\n\
             context /team/ {\n  location                $DOC_ROOT/team\n  realm                   Staff\n  authName                Team\n}\n\
             context /.well-known/acme-challenge {\n  location                /usr/local/lsws/Example\n  rewrite  {\n     enable                  0\n  }\n}\n\
             vhssl  {\n  keyFile                 /etc/own/a.key\n  certFile                /etc/own/a.pem\n}\n",
            "/home/a.example",
            "a.example",
        );
        assert_eq!(
            site.root.as_deref(),
            Some("/home/a.example/public_html/web")
        );
        assert_eq!(site.names, ["a.example"]);
        assert_eq!(site.php.as_deref(), Some("8.3"));
        assert_eq!(site.cert.as_deref(), Some("/etc/own/a.pem"));
        assert_eq!(site.rewrites(), ["RewriteRule ^/?go$ /there [R=302,L]"]);
        assert_eq!(site.rest, ["extprocessor node: proxy 127.0.0.1:3000"]);
        assert_eq!(site.guarded[0].path.as_deref(), Some("/team/"));
        assert_eq!(
            site.guarded[0].file,
            "/usr/local/lsws/conf/vhosts/x/htpasswd"
        );
        let lines = site.htaccess();
        assert!(lines.contains(&"DirectoryIndex home.html index.php".to_owned()));
        assert!(lines.contains(&"php_value memory_limit \"300M\"".to_owned()));
    }

    #[test]
    fn a_litespeed_site_refuses_whom_its_access_lists_refuse_and_keeps_its_headers() {
        let site = |text: &str| litespeed_site(text, "/home/a.example", "a.example");
        let refuse = "RewriteRule ^ - [F]";
        let open = site(
            "accessControl {\n  allow *\n}\ncontext /x/ {\n  accessControl {\n    allow 192.0.2.7\n  }\n  phpIniOverride {\n\n  }\n}\n",
        );
        assert!(open.rewrites().is_empty() && open.rest.is_empty() && open.open.is_empty());
        let some = site(
            "accessControl {\n  allow *\n  deny 203.0.113.7\n}\n\
             context /admin/ {\n  accessControl {\n    allow 198.51.100.7T, 192.0.2.*\n    deny ALL, 192.0.2.9\n  }\n}\n",
        );
        let admin = "RewriteCond %{REQUEST_URI} ^/admin/";
        assert_eq!(
            some.rewrites(),
            [
                "RewriteCond %{REMOTE_ADDR} ^203\\.0\\.113\\.7$",
                refuse,
                admin,
                "RewriteCond %{REMOTE_ADDR} !^198\\.51\\.100\\.7$",
                "RewriteCond %{REMOTE_ADDR} !^192\\.0\\.2\\.",
                refuse,
                admin,
                "RewriteCond %{REMOTE_ADDR} ^192\\.0\\.2\\.9$",
                refuse,
            ]
        );
        assert!(some.rest.is_empty() && some.open.is_empty());
        // A network no rule can name: refused with the rest, or let in, and named either way.
        let odd = site("accessControl {\n  allow 192.0.2.0/27\n  deny ALL, 198.51.100.0/27\n}\n");
        assert_eq!(odd.rewrites(), [refuse]);
        assert_eq!(odd.rest, ["accessControl allow 192.0.2.0/27"]);
        assert_eq!(odd.open, ["accessControl deny 198.51.100.0/27"]);

        let site = site(
            "context / {\n  extraHeaders <<<END\nX-Shop: lab one\nHeader set X-Two \"two\"\nHeader unset X-Old\n  END\n}\n\
             context /in/ {\n  extraHeaders X-In: 1\n}\n",
        );
        assert_eq!(
            site.lines,
            [
                "Header always set X-Shop \"lab one\"",
                "Header always set X-Two \"two\""
            ]
        );
        assert_eq!(
            site.rest,
            [
                "context /: extraHeaders Header unset X-Old",
                "context /in/: extraHeaders X-In: 1"
            ]
        );
    }

    fn apache_one(text: &str) -> Site {
        let mut sites = apache_sites(text, &PLAIN);
        let mut all = Site::default();
        for s in sites.drain(..) {
            all.add(s);
        }
        all
    }

    fn nginx_all(text: &str) -> Site {
        let mut all = Site::default();
        for s in nginx_sites(text, &PLAIN) {
            all.add(s);
        }
        all
    }

    #[test]
    fn a_line_without_its_words_and_blocks_without_end_are_read_without_harm() {
        let site = apache_one(
            "<VirtualHost *:80>\nServerName a.example\nphp_value\nphp_value x\nRewriteRule\nRewriteRule ^a$\n\
             RewriteCond\nRedirect\nRedirectMatch 301\nErrorDocument\nHeader\nSetEnv\nRequire\nDeny\n<Files>\n</Files>\n\
             <Directory>\n</Directory>\n<IfModule>\n</IfModule>\n</VirtualHost>",
        );
        assert!(site.rest.contains(&"rewriterule ^a$".to_owned()));
        assert!(site.rewrites().is_empty());
        nginx_one(
            "server { listen; server_name; return; rewrite; rewrite a; error_page; add_header; deny; \
             location { deny all; } location ~ { } if { return 1; } try_files; fastcgi_param; }",
        );
        litespeed_site(
            "context {\nallowBrowse 0\n}\nerrorpage\nrewrite {\nrules\n}\n",
            "/h",
            "a.example",
        );
        // Deeper than a stack could follow.
        let many = 50_000;
        nginx_sites(
            &format!("server {{ {}", "location /a { ".repeat(many)),
            &PLAIN,
        );
        apache_sites(&"<IfModule x>\n".repeat(many), &PLAIN);
        litespeed(&"a {\n".repeat(many));
    }

    #[test]
    fn a_folder_apache_closes_stays_closed() {
        let host = |inner: &str| {
            apache_one(&format!(
                "<VirtualHost *:80>\nServerName a.example\nDocumentRoot /srv/a\n{inner}\n</VirtualHost>"
            ))
        };
        let refused = [
            "RewriteCond %{REQUEST_URI} ^/x(/|$)".to_owned(),
            "RewriteRule ^ - [F]".to_owned(),
        ];
        for inner in [
            "Require all denied",
            "<RequireAll>\nRequire all denied\n</RequireAll>",
            "Order allow,deny\nDeny from all",
            "Order deny,allow\nDeny from all",
            "<IfModule mod_authz_core.c>\nRequire all denied\n</IfModule>\n<IfModule !mod_authz_core.c>\nDeny from all\n</IfModule>",
        ] {
            let site = host(&format!("<Directory /srv/a/x>\n{inner}\n</Directory>"));
            assert_eq!(site.rewrites(), refused, "{inner}");
            assert!(site.rest.is_empty(), "{inner}: {:?}", site.rest);
        }
        let open = host(
            "<Directory /srv/a/x>\nOrder allow,deny\nAllow from all\nRequire all granted\n</Directory>",
        );
        assert!(open.rewrites().is_empty() && open.rest.is_empty());
        let some = host(
            "<Location /x>\nOrder deny,allow\nDeny from all\nAllow from 192.0.2.7 example.org\n</Location>\n\
             <Directory /srv/a/y>\nRequire ip 198.51.100.0/24\n</Directory>\n\
             <LocationMatch \"^/z\">\nRequire all denied\n</LocationMatch>",
        );
        assert_eq!(
            some.rewrites(),
            [
                "RewriteCond %{REQUEST_URI} ^/x(/|$)",
                "RewriteRule ^ - [F]",
                "RewriteCond %{REQUEST_URI} ^/y(/|$)",
                "RewriteCond %{REMOTE_ADDR} !^198\\.51\\.100\\.",
                "RewriteRule ^ - [F]",
                "RewriteCond %{REQUEST_URI} ^/z",
                "RewriteRule ^ - [F]",
            ]
        );
        assert_eq!(some.rest, ["location /x: allow from 192.0.2.7 example.org"]);
        // A folder above the site, which the site's own section opens again.
        let above = host(
            "<Directory />\nRequire all denied\n</Directory>\n<Directory /srv/a>\nRequire all granted\n</Directory>",
        );
        assert!(above.rewrites().is_empty() && above.rest.is_empty());
        // The password is asked of everyone here, so an address that came without it is told.
        let either = host(
            "<Directory /srv/a/x>\nAuthType Basic\nAuthUserFile /etc/p\nRequire valid-user\nOrder deny,allow\n\
             Deny from all\nAllow from 192.0.2.7\nSatisfy any\n</Directory>",
        );
        assert!(either.rewrites().is_empty());
        assert_eq!(either.guarded.len(), 1);
        assert_eq!(either.rest, ["directory /srv/a/x: allow from 192.0.2.7"]);
    }

    #[test]
    fn only_files_that_start_with_a_dot_are_refused_here_already() {
        for hidden in [
            "/\\.",
            "/\\.ht",
            "^\\.ht",
            "/\\.(?!well-known\\/|file)",
            "^/(\\.user.ini|\\.htaccess|\\.git|LICENSE|README.md)",
            "/\\.(git|env)",
        ] {
            assert!(dot_files(hidden), "{hidden}");
        }
        for open in [
            "\\.(sql|bak)$",
            "config\\.php",
            "^/(\\.git|private)",
            "^/(\\.git)|/private",
            "^/a\\.b",
        ] {
            assert!(!dot_files(open), "{open}");
        }
        let site = apache_one(
            "<VirtualHost *:80>\nServerName a.example\n<Files .env>\nRequire all denied\n</Files>\n\
             <FilesMatch \"\\.(sql|bak)$\">\nRequire all denied\n</FilesMatch>\n\
             <Files ~ \"^a b\">\nOrder allow,deny\nDeny from all\n</Files>\n\
             <Files c.txt>\nRequire ip 192.0.2.7\n</Files>\n</VirtualHost>",
        );
        assert_eq!(
            site.lines,
            [
                "<FilesMatch \"\\.(sql|bak)$\">\nRequire all denied\n</FilesMatch>",
                "<FilesMatch \"^a b\">\nRequire all denied\n</FilesMatch>",
            ]
        );
        assert_eq!(site.rest, ["files c.txt"]);
    }

    #[test]
    fn a_place_nginx_keeps_for_itself_and_a_choice_of_two_locks_are_not_opened() {
        let site = nginx_one(
            "server { server_name a.example; root /srv/a; location /files/ { internal; }
             location /staff/ { satisfy any; allow 192.0.2.7; deny all; auth_basic S; auth_basic_user_file /etc/p; } }",
        );
        assert_eq!(
            site.rewrites(),
            [
                "RewriteCond %{REQUEST_URI} ^/files/",
                "RewriteCond %{ENV:REDIRECT_STATUS} ^$",
                "RewriteRule ^ - [R=404,L]",
            ]
        );
        assert_eq!(site.guarded[0].path.as_deref(), Some("/staff"));
        assert_eq!(site.rest, ["location /staff/: allow 192.0.2.7"]);
    }

    #[test]
    fn the_whole_site_closed_but_for_one_path_leaves_that_path_open() {
        let site = nginx_one(
            "server { server_name a.example; root /srv/a; location / { deny all; }
             location /api/ { try_files $uri /api/index.php; } location ~ \\.png$ { expires 1d; }
             location ^~ /wiki { location ~ \\.php$ { deny all; } } }",
        );
        assert_eq!(
            site.rewrites(),
            [
                "RewriteCond %{REQUEST_URI} ^/wiki",
                "RewriteCond %{REQUEST_URI} \\.php$",
                "RewriteRule ^ - [F]",
                "RewriteCond %{REQUEST_URI} ^/api/",
                "RewriteCond %{REQUEST_FILENAME} !-f",
                "RewriteCond %{REQUEST_FILENAME} !-d",
                "RewriteRule ^ /api/index.php [END]",
                "RewriteCond %{REQUEST_URI} !^/api/",
                "RewriteCond %{REQUEST_URI} !\\.png$",
                "RewriteCond %{REQUEST_URI} !^/wiki",
                "RewriteRule ^ - [F]",
            ]
        );
    }

    #[test]
    fn a_redirect_to_the_sites_own_address_never_sends_a_visitor_in_a_circle() {
        let main = "server { listen 443 ssl; server_name a.example www.a.example; root /srv/a; }";
        for plain in [
            "return 301 https://$host$request_uri;",
            "return 301 https://a.example$request_uri;",
            "location / { return 301 https://a.example$request_uri; }",
            "rewrite ^/(.*)$ https://a.example/$1 permanent;",
            "rewrite ^ https://$server_name$request_uri? permanent;",
            "if ($host = www.a.example) { return 301 https://$host$request_uri; } \
             if ($host = a.example) { return 301 https://$host$request_uri; } return 404;",
        ] {
            let site = nginx_all(&format!(
                "server {{ listen 80; server_name a.example www.a.example; {plain} }} {main}"
            ));
            assert!(site.force_https, "{plain}");
            let rules = site.rewrites();
            assert!(
                rules.iter().all(|l| !l.contains("https://")),
                "{plain}: {rules:?}"
            );
            // What only plain HTTP answered is not answered over HTTPS.
            assert!(
                rules.is_empty() || rules[0] == PLAIN_HTTP,
                "{plain}: {rules:?}"
            );
        }
        // One name of the site leads to the other, under both schemes.
        let site = nginx_all(&format!(
            "server {{ listen 80; listen 443 ssl; server_name www.a.example; return 301 https://a.example$request_uri; }} \
             {}",
            main.replace(" www.a.example", "")
        ));
        assert!(!site.force_https);
        assert_eq!(
            site.rewrites(),
            [
                "RewriteCond %{HTTP_HOST} ^(?:www\\.a\\.example)$ [NC]",
                "RewriteRule ^ https://a.example%{REQUEST_URI} [R=301,L]",
            ]
        );
        let site = nginx_one(
            "server { listen 443 ssl; listen 80; server_name a.example www.a.example; \
             if ($host != a.example) { return 301 $scheme://a.example$request_uri; } \
             location /admin { if ($scheme = http) { return 301 https://$host$request_uri; } } \
             location /loop { return 302 $scheme://$host$request_uri; } }",
        );
        assert!(!site.force_https);
        assert_eq!(
            site.rewrites(),
            [
                "RewriteCond %{HTTP_HOST} !^a\\.example$",
                "RewriteRule ^ %{REQUEST_SCHEME}://a.example%{REQUEST_URI} [R=301,L]",
                "RewriteCond %{REQUEST_URI} ^/admin",
                "RewriteCond %{HTTPS} !on",
                "RewriteRule ^ https://%{HTTP_HOST}%{REQUEST_URI} [R=301,L]",
            ]
        );
        assert_eq!(
            site.rest,
            ["location /loop: return 302 $scheme://$host$request_uri"]
        );
    }

    #[test]
    fn the_redirects_of_apache_never_send_a_visitor_in_a_circle() {
        let main = "<VirtualHost *:443>\nServerName a.example\nServerAlias www.a.example\nSSLEngine on\n</VirtualHost>\n";
        for plain in [
            "Redirect permanent / https://a.example/",
            "Redirect / https://a.example",
            "RedirectMatch 301 ^/(.*)$ https://a.example/$1",
            "RedirectMatch ^(.*)$ https://www.a.example$1",
            "RewriteRule ^(.*)$ https://%{SERVER_NAME}$1 [R=301,L]",
            "RewriteRule ^/(?!.well-known)(.*)$ https://%{HTTP_HOST}/$1 [R]",
            "RewriteCond %{SERVER_NAME} =www.a.example [OR]\nRewriteCond %{SERVER_NAME} =a.example\n\
             RewriteRule ^ https://%{SERVER_NAME}%{REQUEST_URI} [END,NE,R=permanent]",
            "RewriteCond %{HTTPS} off\nRewriteRule ^ https://a.example%{REQUEST_URI} [R,L]",
        ] {
            let site = apache_one(&format!(
                "<VirtualHost *:80>\nServerName a.example\nServerAlias www.a.example\n{plain}\n</VirtualHost>\n{main}"
            ));
            assert!(site.force_https, "{plain}");
            assert!(site.rewrites().is_empty(), "{plain}: {:?}", site.rewrites());
            assert!(site.lines.is_empty(), "{plain}: {:?}", site.lines);
            assert!(site.rest.is_empty(), "{plain}: {:?}", site.rest);
        }
        let site = apache_one(
            "<VirtualHost *:80 *:443>\nServerName a.example\nServerAlias www.a.example\n\
             RewriteCond %{HTTP_HOST} ^www\\. [NC]\nRewriteRule ^(.*)$ https://a.example/$1 [R=301,L]\n\
             Redirect /old https://b.example/new\nRedirect /shop https://a.example/shop\n</VirtualHost>",
        );
        assert!(!site.force_https);
        assert_eq!(site.lines, ["Redirect /old https://b.example/new"]);
        assert_eq!(site.rest, ["redirect /shop https://a.example/shop"]);
        assert_eq!(
            site.rewrites(),
            [
                FIRST_PASS,
                "RewriteCond %{HTTP_HOST} ^www\\. [NC]",
                "RewriteRule ^(.*)$ https://a.example/$1 [R=301,L]",
            ]
        );
        let away = apache_one(&format!(
            "<VirtualHost *:80>\nServerName old.example\nRedirect 301 / https://a.example/\n</VirtualHost>\n{main}"
        ));
        assert_eq!(
            away.rewrites(),
            [
                "RewriteCond %{HTTP_HOST} ^(?:old\\.example)$ [NC]",
                PLAIN_HTTP,
                "RewriteRule ^/?(.*)$ https://a.example/$1 [R=301,L]",
            ]
        );
    }

    #[test]
    fn the_rules_two_blocks_share_count_for_the_visitors_of_both() {
        let rule = "location /old { return 410; }";
        let site = nginx_all(&format!(
            "server {{ listen 80; server_name a.example; {rule} }} server {{ listen 443 ssl; server_name a.example; {rule} }}"
        ));
        assert_eq!(
            site.rewrites(),
            ["RewriteCond %{REQUEST_URI} ^/old", "RewriteRule ^ - [G]"]
        );
    }

    #[test]
    fn lines_that_count_only_sometimes_are_told_and_not_made_to_count_always() {
        let site = apache_one(
            "<VirtualHost *:80>\nServerName a.example\nDocumentRoot /srv/a\n\
             <If \"%{HTTP_HOST} == 'x'\">\nHeader set X-One 1\n</If>\n<IfDefine TRIAL>\nphp_value memory_limit 1G\n</IfDefine>\n\
             <IfModule !mod_x.c>\nRedirect /a /b\n</IfModule>\n<IfVersion < 2.4>\nOrder allow,deny\n</IfVersion>\n\
             <Limit GET POST>\nOrder allow,deny\nAllow from all\n</Limit>\n<LimitExcept GET POST>\nRequire all denied\n</LimitExcept>\n\
             SetEnv APP_ENV production\nSetEnv KEY \"a\\b\"\nSetEnvIf Request_URI \"^/api\" api=1\nOptions -Indexes +FollowSymLinks\n\
             PassengerAppRoot /srv/app\n</VirtualHost>",
        );
        assert_eq!(
            site.rest,
            [
                "if %{HTTP_HOST} == 'x': header set X-One 1",
                "ifdefine TRIAL: php_value memory_limit 1G",
                "ifmodule !mod_x.c: redirect /a /b",
                "limitexcept GET POST: require all denied",
                "setenv KEY",
            ]
        );
        assert_eq!(site.passenger[0].settings["approot"], "/srv/app");
        assert_eq!(site.passenger[0].variables["APP_ENV"], "production");
        assert_eq!(
            site.lines,
            [
                "SetEnv APP_ENV \"production\"",
                "SetEnvIf Request_URI ^/api api=1"
            ]
        );
        // Where the lines are only told, the value of a variable is not.
        assert!(!site.named("a.example")[0].1.snippet.contains("production"));
    }

    #[test]
    fn a_variable_a_header_and_an_error_page_of_nginx_arrive_or_are_told() {
        let site = nginx_one(
            "server { server_name a.example; add_header Access-Control-Allow-Origin $http_origin;
             error_page 495 /tls.html; error_page 404 /404.html; add_header X-Two \"a\nb\";
             location ~ \\.php$ { fastcgi_param SCRIPT_FILENAME $x; fastcgi_param APP_ENV production; fastcgi_param KEY $secret; } }",
        );
        assert_eq!(
            site.lines,
            [
                "ErrorDocument 404 /404.html",
                "SetEnv APP_ENV \"production\""
            ]
        );
        assert_eq!(
            site.rest,
            [
                "add_header Access-Control-Allow-Origin $http_origin",
                "error_page 495 /tls.html",
                "add_header X-Two a\nb",
                "location ~ \\.php$: fastcgi_param KEY",
            ]
        );
    }

    #[test]
    fn a_header_of_some_kinds_of_file_arrives_and_one_of_a_folder_is_told() {
        let site = nginx_one(
            "server { server_name a.example;
             location ~* ^.+\\.(css|woff2)$ { add_header Access-Control-Allow-Origin \"*\"; }
             location ~ \\.(svg)$ { add_header X-One 1; }
             location ~* ^/files/.+\\.(css)$ { add_header X-Two 2; } }",
        );
        let of = |ends: &str, header: &str| {
            format!(
                "<FilesMatch \"\\.({ends})$\">\n<IfModule mod_headers.c>\nHeader always set {header}\n</IfModule>\n</FilesMatch>"
            )
        };
        assert_eq!(
            site.lines,
            [
                of("?i:css|woff2", "Access-Control-Allow-Origin \"*\""),
                of("svg", "X-One \"1\"")
            ]
        );
        assert_eq!(
            site.rest,
            ["location ~* ^/files/.+\\.(css)$: add_header X-Two 2"]
        );
    }

    #[test]
    fn a_context_litespeed_closes_or_serves_from_elsewhere_is_not_lost() {
        let site = litespeed_site(
            "docRoot $VH_ROOT/public_html\ncontext /private/ {\n  allowBrowse 0\n}\n\
             context exp:^/x/(a|b) {\n  allowBrowse 0\n}\ncontext /shared/ {\n  location /srv/shared/\n  allowBrowse 1\n}\n\
             rewrite {\n  enable 1\n  rules <<<END\nRewriteCond %{HTTPS} !=on\nRewriteRule ^/?(.*)$ https://a.example/$1 [R,L]\nEND\n}\n",
            "/home/a.example",
            "a.example",
        );
        assert!(site.force_https);
        assert_eq!(
            site.rewrites(),
            [
                "RewriteCond %{REQUEST_URI} ^/private/",
                "RewriteRule ^ - [F]",
                "RewriteCond %{REQUEST_URI} ^/x/(a|b)",
                "RewriteRule ^ - [F]",
            ]
        );
        assert_eq!(site.rest, ["context /shared/: location /srv/shared/"]);
    }

    #[test]
    fn a_section_that_hands_files_to_php_is_no_rule_and_one_for_another_program_is_named() {
        let section = |handler: &str| {
            format!(
                "<VirtualHost *:80>\nServerName a.example\n<FilesMatch \"\\.(php|inc)$\">\n\
                 <If \"-f %{{REQUEST_FILENAME}}\">\n{handler}\n</If>\n</FilesMatch>\n</VirtualHost>"
            )
        };
        let fpm = "AddHandler \"proxy:unix:/run/a.sock|fcgi://localhost\" .php";
        assert!(apache_one(&section(fpm)).rest.is_empty());
        assert_eq!(apache_one(&section("SetHandler cgi-script")).rest.len(), 1);
    }

    #[test]
    fn a_directive_added_by_hand_is_named_where_a_panels_own_is_passed_over() {
        let nginx = nginx(
            "proxy_read_timeout 300;\nadd_header Cache-Control no-store;\nadd_header X-A 1;\n\
             location /app/ { proxy_pass http://127.0.0.1:3000; proxy_set_header X-Key secret; }",
            &PLAIN,
        );
        assert_eq!(
            passed_over(&nginx),
            [
                "proxy_read_timeout 300",
                "add_header Cache-Control no-store",
                "proxy_set_header X-Key"
            ]
        );
        let apache = apache(
            "SetEnv APP_KEY secret\nTimeout 600\nHeader set X-A 1\n\
             <Directory /srv/a>\nOptions +Includes\nAuthType Basic\n</Directory>\n",
            &PLAIN,
        );
        assert_eq!(passed_over(&apache), ["timeout 600", "options +Includes"]);
    }

    #[test]
    fn a_site_that_lets_in_some_visitors_by_a_rule_unknown_here_is_told_as_open() {
        let nginx = |line: &str| {
            nginx_one(&format!(
                "server {{ server_name a.example; root /srv/a; ssl_client_certificate /etc/ca.pem; {line} }}"
            ))
        };
        let apache = |line: &str| {
            apache_one(&format!(
                "<VirtualHost *:443>\nServerName a.example\nDocumentRoot /srv/a\n{line}\n</VirtualHost>"
            ))
        };
        for (site, said) in [
            (nginx("ssl_verify_client on;"), "ssl_verify_client on"),
            (
                nginx("location /api { ssl_verify_client on; }"),
                "location /api: ssl_verify_client on",
            ),
            (apache("SSLVerifyClient require"), "sslverifyclient require"),
            (
                apache("<Location /x>\nSSLRequire %{SSL_CLIENT_S_DN_O} eq \"A\"\n</Location>"),
                "location /x: sslrequire %{SSL_CLIENT_S_DN_O} eq A",
            ),
        ] {
            assert_eq!(site.open, [said]);
            let named = site.named("a.example");
            let (code, message) = named.iter().find(|(_, m)| m.text.contains(said)).unwrap();
            assert_eq!(*code, "protected-directory-open");
            assert!(
                message
                    .text
                    .starts_with("a.example let in only some visitors at the source")
            );
        }
        for site in [
            nginx("ssl_verify_client off;"),
            apache("SSLVerifyClient none"),
        ] {
            assert!(site.open.is_empty() && site.rest.is_empty());
        }
        // One that is only asked for keeps nobody out: it is named with the other lines.
        assert_eq!(
            nginx("ssl_verify_client optional;").rest,
            ["ssl_verify_client optional"]
        );
        assert_eq!(
            apache("SSLVerifyClient optional").rest,
            ["sslverifyclient optional"]
        );
    }

    #[test]
    fn an_order_that_ends_in_deny_lets_in_only_whom_an_allow_names() {
        let host = |inner: &str| {
            apache_one(&format!(
                "<VirtualHost *:80>\nServerName a.example\nDocumentRoot /srv/a\n\
                 <Directory /srv/a/x>\n{inner}\n</Directory>\n</VirtualHost>"
            ))
        };
        let some = host("Order allow,deny\nAllow from 192.0.2.7");
        assert_eq!(
            some.rewrites(),
            [
                "RewriteCond %{REQUEST_URI} ^/x(/|$)",
                "RewriteCond %{REMOTE_ADDR} !^192\\.0\\.2\\.7$",
                "RewriteRule ^ - [F]",
            ]
        );
        assert_eq!(host("Order allow,deny").rewrites().len(), 2);
        let open = host("Order deny,allow\nAllow from 192.0.2.7");
        assert!(open.rewrites().is_empty() && open.rest.is_empty());
    }

    #[test]
    fn a_rule_of_a_virtual_host_counts_once_and_reads_the_path_as_it_does_there() {
        let host = |rules: &str| {
            apache_one(&format!(
                "<VirtualHost *:80>\nServerName a.example\nDocumentRoot /srv/a\n{rules}\n</VirtualHost>"
            ))
            .rewrites()
        };
        let front = "RewriteCond %{DOCUMENT_ROOT}%{REQUEST_FILENAME} !-f\nRewriteCond %{REQUEST_FILENAME} !^/api\n\
                     RewriteRule ^ /index.php [L]";
        assert_eq!(
            host(&format!("RewriteEngine On\n{front}")),
            [
                FIRST_PASS,
                "RewriteCond %{REQUEST_FILENAME} !-f",
                "RewriteCond %{REQUEST_URI} !^/api",
                "RewriteRule ^ /index.php [L]",
            ]
        );
        // Rules that are switched off did nothing there.
        assert!(host(&format!("RewriteEngine On\n{front}\nRewriteEngine Off")).is_empty());
        // The path of a request starts with a slash there and without one here.
        for all in ["^(.*)", "^(.*)$", "(.+)", "^(/.*)$"] {
            assert_eq!(
                host(&format!(
                    "RewriteCond %{{HTTP_HOST}} ^old\\. [NC]\nRewriteCond $1 !^/keep\nRewriteRule {all} http://b.example$1 [L,R=301]"
                )),
                [
                    FIRST_PASS,
                    "RewriteCond %{HTTP_HOST} ^old\\. [NC]",
                    "RewriteCond /$1 !^/keep",
                    "RewriteRule ^(.*)$ http://b.example/$1 [L,R=301]",
                ],
                "{all}"
            );
        }
        // One slash is enough, and each condition stays before its rule.
        assert_eq!(
            host(
                "ServerAlias www.a.example\nRewriteCond %{HTTPS} off\nRewriteCond %{HTTP_HOST} ^www\\. [NC]\n\
                 RewriteRule ^(.*)$ http://a.example/$1 [L,R=301]\n\
                 RewriteCond %{HTTPS} off\nRewriteRule ^(.*)$ https://b.example$1 [L,R=301]"
            ),
            [
                FIRST_PASS,
                "RewriteCond %{HTTPS} off",
                "RewriteCond %{HTTP_HOST} ^www\\. [NC]",
                "RewriteRule ^(.*)$ http://a.example/$1 [L,R=301]",
                FIRST_PASS,
                "RewriteCond %{HTTPS} off",
                "RewriteRule ^(.*)$ https://b.example/$1 [L,R=301]",
            ]
        );
        // A part of the path, and a path inside the server, are left to the review.
        for left in ["(.*)\\.htm$ http://b.example$1 [R]", "^(.*)$ /srv/b$1 [L]"] {
            assert!(host(&format!("RewriteRule {left}")).is_empty(), "{left}");
        }
        // In a folder's section they were read as an `.htaccess` is.
        assert_eq!(
            host(
                "<Directory /srv/a>\nRewriteEngine On\nRewriteCond %{REQUEST_FILENAME} !-f\n\
                 RewriteRule ^ /index.php [L]\n</Directory>"
            ),
            [
                "RewriteCond %{REQUEST_FILENAME} !-f",
                "RewriteRule ^ /index.php [L]",
            ]
        );
    }

    #[test]
    fn a_question_about_the_query_reads_the_request_as_it_was_sent() {
        let rules = |inner: &str| {
            nginx_one(&format!(
                "server {{ server_name a.example; root /srv/a; {inner} }}"
            ))
        };
        let asked = rules("if ($request_uri ~* \"/page\\?id=3\") { return 410; }").rewrites();
        assert!(
            asked[0].starts_with("RewriteCond %{THE_REQUEST} "),
            "{asked:?}"
        );
        let cond = asked[0].rsplit_once(' ').unwrap().0;
        let cond = cond.strip_prefix("RewriteCond %{THE_REQUEST} ").unwrap();
        let pattern = Regex::new(&format!("(?i){}", cond.trim_matches('"'))).unwrap();
        assert!(pattern.is_match("GET /page?id=3 HTTP/1.1"));
        assert!(!pattern.is_match("GET /page HTTP/1.1"));
        // A choice that is bound to an end cannot be said of the whole line.
        let odd = rules("if ($request_uri ~ \"^/a\\?x|b$\") { return 410; }");
        assert!(odd.rewrites().is_empty());
        assert_eq!(odd.rest.len(), 1, "{:?}", odd.rest);
    }

    #[test]
    fn what_a_redirect_took_from_the_address_is_encoded_again() {
        let rule = |inner: &str| {
            let site = nginx_one(&format!(
                "server {{ server_name a.example; root /srv/a; {inner} }}"
            ));
            (site.rewrites(), site.rest)
        };
        // The path is decoded when a rule reads it, so its answer needs the escapes.
        let (rules, _) = rule("rewrite ^/news(.*) https://b.example/archive/$1 permanent;");
        assert_eq!(
            rules[1],
            "RewriteRule ^ https://b.example/archive/%1 [R=301,L]"
        );
        // A fixed address has its own.
        let (rules, _) = rule("location = /a { return 301 https://b.example/x%20y; }");
        assert_eq!(
            rules[1],
            r"RewriteRule ^ https://b.example/x\%20y [R=301,L,NE,QSD]"
        );
        // Both in one cannot be said.
        let (rules, rest) = rule("rewrite ^/news(.*) https://b.example/x%20y/$1 permanent;");
        assert!(rules.is_empty(), "{rules:?}");
        assert_eq!(rest.len(), 1);
    }

    #[test]
    fn a_value_that_can_be_a_secret_is_never_named() {
        for (line, shown) in [
            ("fastcgi_param APP_KEY word1;", "fastcgi_param APP_KEY"),
            (
                "proxy_set_header Authorization \"Basic word1\";",
                "proxy_set_header Authorization",
            ),
        ] {
            let all = nginx(line, &PLAIN);
            assert_eq!(all[0].shown(), shown);
            assert!(!masked(line).contains("word1"), "{}", masked(line));
        }
        for line in [
            "SetEnv APP_KEY word1",
            "SetEnvIf Host . APP_KEY=word1",
            "RequestHeader set Authorization \"Basic word1\"",
        ] {
            let all = apache(line, &PLAIN);
            assert!(!all[0].shown().contains("word1"), "{}", all[0].shown());
            assert!(!masked(line).contains("word1"), "{}", masked(line));
        }
    }

    #[test]
    fn a_folder_of_nginx_with_words_of_its_own_does_not_give_them_to_the_site() {
        let site = nginx_one(
            "server { server_name a.example; root /srv/a; index index.html index.php;
             fastcgi_param APP_ENV live;
             location /docs { index start.htm; fastcgi_param APP_ENV docs; } }",
        );
        assert_eq!(site.index, ["index.html", "index.php"]);
        assert_eq!(
            site.rest,
            [
                "location /docs: index start.htm",
                "location /docs: fastcgi_param APP_ENV"
            ]
        );
    }

    #[test]
    fn a_place_with_addresses_of_its_own_is_not_closed_by_those_of_the_site() {
        let site = nginx_one(
            "server { server_name a.example; root /srv/a; allow 192.0.2.7; deny all;
             location /open { allow all; } location /b { try_files $uri =404; } }",
        );
        assert_eq!(
            site.rewrites()[..3],
            [
                "RewriteCond %{REQUEST_URI} !^/open",
                "RewriteCond %{REMOTE_ADDR} !^192\\.0\\.2\\.7$",
                "RewriteRule ^ - [F]",
            ]
        );
    }

    #[test]
    fn what_a_whole_server_says_of_a_folder_counts_for_the_sites_in_it() {
        let site = |server: &str, own: &str| {
            let all = apache(server, &PLAIN);
            let mut above = Above::default();
            for d in &all {
                above.keep(d);
            }
            let host = apache(
                &format!(
                    "<VirtualHost *:80>\nServerName a.example\nDocumentRoot /srv/www/a\n{own}\n</VirtualHost>"
                ),
                &PLAIN,
            );
            one_host(&above.with(&host[0]), &PLAIN)
        };
        let refused = ["RewriteRule ^ - [F]"];
        let password = "AuthType Basic\nAuthName Staff\nAuthUserFile /etc/p\nRequire valid-user";
        // The closest section decides, and the one a distribution has for `/` does not count.
        let stock = "<Directory />\nRequire all denied\n</Directory>\n<Directory /srv/>\n\
                     Options Indexes FollowSymLinks\nAllowOverride None\nRequire all granted\n</Directory>\n\
                     <FilesMatch \"^\\.ht\">\nRequire all denied\n</FilesMatch>\n\
                     <Directory /usr/share>\nRequire all denied\n</Directory>\n\
                     <Location /server-status>\nSetHandler server-status\nRequire local\n</Location>\n";
        let plain = site(stock, "");
        assert!(plain.rewrites().is_empty() && plain.guarded.is_empty());
        assert!(plain.rest.is_empty(), "{:?}", plain.rest);
        let closed = "<Directory /srv/www>\nRequire all denied\n</Directory>";
        assert_eq!(site(&format!("{stock}{closed}"), "").rewrites(), refused);
        // The site's own section for its folder comes after the server's.
        let granted = "<Directory /srv/www/a>\nRequire all granted\n</Directory>";
        assert!(site(closed, granted).rewrites().is_empty());
        let deeper = "<Directory /srv/www/a>\nRequire all denied\n</Directory>";
        assert_eq!(
            site(
                deeper,
                "<Directory /srv/www>\nRequire all granted\n</Directory>"
            )
            .rewrites(),
            refused
        );
        // A password of a folder above, of a folder below and of a path of every site.
        let above = site(
            &format!("<Directory /srv/www>\n{password}\n</Directory>"),
            "",
        );
        assert_eq!(above.guarded.len(), 1);
        assert_eq!(above.guarded[0].path.as_deref(), Some("/"));
        let below = site(
            &format!("<Directory /srv/www/a/x>\n{password}\n</Directory>"),
            "",
        );
        assert_eq!(below.guarded[0].path.as_deref(), Some("/x"));
        let path = site(&format!("<Location /admin>\n{password}\n</Location>"), "");
        assert_eq!(path.guarded[0].path.as_deref(), Some("/admin"));
        // What only some paths of a pattern get is named, and another folder's is not.
        let some = site(
            "<DirectoryMatch \"^/srv/www/[^/]+/up\">\nRequire all denied\n</DirectoryMatch>\n\
             <DirectoryMatch \"^/opt/\">\nRequire all denied\n</DirectoryMatch>",
            "",
        );
        assert_eq!(
            some.rest,
            ["directorymatch ^/srv/www/[^/]+/up: require all denied"]
        );
    }

    #[test]
    fn who_may_come_in_at_all_of_nginx_counts_for_a_site_that_says_nothing_of_it() {
        let site = |own: &str| {
            let all = nginx(
                "http { allow 192.0.2.7; deny all; auth_basic Staff; auth_basic_user_file /etc/p; gzip on; }",
                &PLAIN,
            );
            let mut above = Above::default();
            above.keep(&all[0]);
            let host = nginx(
                &format!("server {{ server_name a.example; root /srv/a; {own} }}"),
                &PLAIN,
            );
            one_host(&above.with(&host[0]), &PLAIN)
        };
        let closed = [
            "RewriteCond %{REMOTE_ADDR} !^192\\.0\\.2\\.7$",
            "RewriteRule ^ - [F]",
        ];
        let plain = site("");
        assert_eq!(plain.rewrites(), closed);
        assert_eq!(plain.guarded[0].file, "/etc/p");
        let own = site("auth_basic off; allow all;");
        assert!(own.rewrites().is_empty() && own.guarded.is_empty());
    }

    #[test]
    fn try_files_keeps_status_guards_stops_missing_target_loops_and_deduplicates_merged_rules() {
        let front = "server {
            listen 80; listen 443 ssl;
            server_name app.example;
            root /srv/app/public;
            location ~* \\.(env|sql)$ { return 404; }
            location ~ /.well-known { auth_basic off; allow all; }
            location ~* ^.+\\.(css|js|png|ico|woff2)$ { expires max; }
            location / { proxy_pass http://127.0.0.1:8080; }
        }";
        let back = "server {
            listen 8080;
            server_name app.example;
            root /srv/app/public;
            location ~* \\.(env|sql)$ { return 404; }
            location ^~ /storage/ { try_files $uri =404; }
            location ^~ /build/assets/ { try_files $uri =404; }
            location /portal/ { try_files $uri $uri/ /portal/index.php?$query_string; }
            location ~ \\.php$ { try_files $uri =404; fastcgi_pass 127.0.0.1:9000; }
            location / { try_files $uri $uri/ /index.php?$args; }
        }";
        let site = nginx_all(&format!("{front}\n{back}"));
        let rules = site.rewrites();
        // Duplicated baseline rule from front + backend appears only once.
        let env_count = rules
            .iter()
            .filter(|l| l.as_str() == "RewriteCond %{REQUEST_URI} \\.(env|sql)$ [NC]")
            .count();
        assert_eq!(env_count, 1, "{rules:?}");
        // try_files $uri =404 omits !-d so a directory like /storage/ returns 404 rather than 403.
        assert!(
            rules.windows(3).any(|w| w
                == [
                    "RewriteCond %{REQUEST_URI} ^/storage/",
                    "RewriteCond %{REQUEST_FILENAME} !-f",
                    "RewriteRule ^ - [R=404,L]",
                ]),
            "{rules:?}"
        );
        // PHP missing-script guard runs before the root fallback.
        let php_pos = rules
            .windows(3)
            .position(|w| {
                w == [
                    "RewriteCond %{REQUEST_URI} \\.php$",
                    "RewriteCond %{REQUEST_FILENAME} !-f",
                    "RewriteRule ^ - [R=404,L]",
                ]
            })
            .expect("php =404 guard");
        // Static-asset and well-known locations from the front server block guard missing files before root fallback.
        let css_pos = rules
            .windows(4)
            .position(|w| {
                w == [
                    "RewriteCond %{REQUEST_URI} ^.+\\.(css|js|png|ico|woff2)$ [NC]",
                    "RewriteCond %{REQUEST_FILENAME} !-f",
                    "RewriteCond %{REQUEST_FILENAME} !-d",
                    "RewriteRule ^ - [R=404,L]",
                ]
            })
            .expect("static asset 404 guard");
        let wk_pos = rules
            .windows(4)
            .position(|w| {
                w == [
                    "RewriteCond %{REQUEST_URI} /.well-known",
                    "RewriteCond %{REQUEST_FILENAME} !-f",
                    "RewriteCond %{REQUEST_FILENAME} !-d",
                    "RewriteRule ^ - [R=404,L]",
                ]
            })
            .expect("well-known 404 guard");
        // Both sub-app and root try_files fallbacks use [END] so missing targets return 404 instead of looping 500.
        let portal_pos = rules
            .iter()
            .position(|l| l == "RewriteRule ^ /portal/index.php [END]")
            .expect("portal fallback with END");
        let root_pos = rules
            .iter()
            .position(|l| l == "RewriteRule ^ /index.php [END]")
            .expect("root fallback with END");
        // Regex static assets outrank plain prefix /portal/ in nginx, while plain prefix /.well-known runs before root fallback.
        assert!(
            css_pos < portal_pos && php_pos < root_pos && wk_pos < root_pos,
            "{rules:?}"
        );
    }

    #[test]
    fn root_try_files_404_is_silent_and_edge_cases_preserve_pool_and_named_fallbacks() {
        // Stock Debian/Ubuntu/CloudPanel `location / { try_files $uri $uri/ =404; }` must not emit
        // an unscoped root 404 blocker that would preempt an existing .htaccess or flagless rewrite.
        let stock = nginx_one(
            "server {
                server_name plain.example;
                root /srv/plain;
                location / { try_files $uri $uri/ =404; }
            }",
        );
        assert!(stock.rewrites().is_empty(), "{:?}", stock.rewrites());
        assert!(stock.rest.is_empty(), "{:?}", stock.rest);

        // File-only `location / { try_files $uri =404; }` and `=403` at root DO emit their rules.
        let file_only = nginx_one(
            "server {
                server_name files.example;
                root /srv/files;
                location / { try_files $uri =404; }
            }",
        );
        assert_eq!(
            file_only.rewrites(),
            vec![
                "RewriteCond %{REQUEST_FILENAME} !-f",
                "RewriteRule ^ - [R=404,L]",
            ]
        );
        let root_403 = nginx_one(
            "server {
                server_name closed.example;
                root /srv/closed;
                location / { try_files $uri $uri/ =403; }
            }",
        );
        assert_eq!(
            root_403.rewrites(),
            vec![
                "RewriteCond %{REQUEST_FILENAME} !-f",
                "RewriteCond %{REQUEST_FILENAME} !-d",
                "RewriteRule ^ - [F]",
            ]
        );

        // Untranslatable intermediate candidate in try_files must not emit a broken =404/=403 blocker.
        let cached = nginx_one(
            "server {
                server_name cache.example;
                root /srv/cache;
                location /blog/ { try_files /cache/$uri.html $uri =403; }
            }",
        );
        assert!(cached.rewrites().is_empty(), "{:?}", cached.rewrites());
        assert!(!cached.rest.is_empty());

        // Named @app root fallback and quoted target guard static locations, while unexpanded include / error_page are not treated as static-404.
        let named = nginx_one(
            "server {
                server_name named.example;
                root /srv/named;
                location ~* \\.(css|js)$ { expires max; }
                location /custom/ { include /etc/nginx/custom.conf; }
                location /thumbs/ { error_page 404 = /thumb.php; }
                location / { try_files $uri $uri/ @app; }
                location @app { rewrite ^ /index.php last; }
            }",
        );
        let named_rules = named.rewrites();
        assert!(
            named_rules
                .iter()
                .any(|l| l.contains("\\.(css|js)$") && l.contains("RewriteCond")),
            "{named_rules:?}"
        );
        assert!(
            !named_rules.iter().any(|l| l.contains("^/custom/")),
            "{named_rules:?}"
        );
        assert!(
            !named_rules.iter().any(|l| l.contains("^/thumbs/")),
            "{named_rules:?}"
        );

        // Site::add merges php_pool limits from backend block into front SSL block.
        let mut front = Site {
            names: vec!["shop.example".to_owned()],
            root: Some("/srv/shop".to_owned()),
            ..Site::default()
        };
        let mut back = Site {
            names: vec!["shop.example".to_owned()],
            php: Some("8.4".to_owned()),
            ..Site::default()
        };
        back.php_pool.workers = Some(50);
        back.php_pool.seconds = Some(300);
        front.add(back);
        assert_eq!(front.php_pool.workers, Some(50));
        assert_eq!(front.php_pool.seconds, Some(300));
    }

    #[test]
    fn a_whole_server_is_read_past_what_one_site_may_hold() {
        let source = Source {
            include: &|_| None,
            own: &|_| false,
        };
        let block = |n: usize| {
            format!(
                "server {{ server_name s{n}.example; root /srv/s{n}; {} }}\n",
                "etag on; ".repeat(100)
            )
        };
        let text: String = (0..300).map(block).collect();
        assert!(nginx_sites(&text, &source).len() < 300);
        let all = whole(&text, &source, false).unwrap();
        assert_eq!(all.len(), 300);
        let last = one_host(&all[299], &source);
        assert_eq!(last.names, ["s299.example"]);
        assert_eq!(last.root.as_deref(), Some("/srv/s299"));
    }
}
