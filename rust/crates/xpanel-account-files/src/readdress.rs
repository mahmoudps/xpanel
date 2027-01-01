//! Gives a copied site its new address: in the values of a database dump while it streams, and in
//! the site's settings files. Only what contains the old address or folder is touched; everything
//! else passes byte for byte. One value is held in memory at a time, however large the dump is.
//!
//! PHP writes the length of a text before it (`s:19:"http://shop.example";`), and refuses the whole
//! value when it is wrong, so the text is changed first and its length written again, at any depth.

use std::io::{self, BufRead, Write};

use memchr::{memchr2, memmem};
use serde::{Deserialize, Serialize};

/// Text inside text inside text: deeper than any program writes, and an end for hostile data.
const MAX_DEPTH: usize = 32;

/// Where a site was and where its copy is.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Move {
    /// Every name the site answers on, such as `shop.example` and `www.shop.example`, each with
    /// the name of the copy that takes its place.
    pub hosts: Vec<Renamed>,
    /// Whether the copy is served over HTTPS.
    pub to_https: bool,
    /// The absolute document roots first, then folders of the site outside them.
    pub folders: Vec<Renamed>,
}

/// A name, a folder or a database, and what the copy has in its place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Renamed {
    pub from: String,
    pub to: String,
}

struct Rule {
    from: Vec<u8>,
    to: Vec<u8>,
    /// A folder counts only where a path starts, so that `/mnt/home/a` is not `/home/a`.
    starts_path: bool,
}

pub struct Readdress {
    rules: Vec<Rule>,
    hosts: Vec<Renamed>,
    /// A value without any of these has nothing to change. No escaping alters them.
    needles: Vec<memmem::Finder<'static>>,
    hex_needles: Vec<memmem::Finder<'static>>,
}

fn json_form(text: &str) -> String {
    text.replace('/', "\\/")
}

fn url_form(text: &str) -> String {
    text.replace(':', "%3A").replace('/', "%2F")
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')
}

/// Whether a name ends before `rest`: `shop.example` does not end inside `shop.example.org`,
/// `shop.examples` or `shop.example:8443`, which are other places.
fn ends(rest: &[u8]) -> bool {
    match rest {
        [] => true,
        [b'.', next, ..] => !next.is_ascii_alphanumeric(),
        [b':', next, ..] => !next.is_ascii_digit(),
        [b, ..] => !is_word(*b),
    }
}

impl Readdress {
    pub fn new(change: &Move) -> Self {
        let scheme = if change.to_https { "https" } else { "http" };
        let mut rules = Vec::new();
        let mut add = |from: &str, to: &str, starts_path: bool| {
            for form in [str::to_owned, json_form, url_form] {
                rules.push(Rule {
                    from: form(from).into_bytes(),
                    to: form(to).into_bytes(),
                    starts_path: starts_path && form(from) == from,
                });
            }
        };
        for host in &change.hosts {
            let to = format!("{scheme}://{}", host.to);
            add(&format!("https://{}", host.from), &to, false);
            add(&format!("http://{}", host.from), &to, false);
            add(
                &format!("//{}", host.from),
                &format!("//{}", host.to),
                false,
            );
        }
        let mut words: Vec<&str> = change.hosts.iter().map(|h| h.from.as_str()).collect();
        for folder in change.folders.iter().filter(|f| f.from != f.to) {
            add(&folder.from, &folder.to, true);
            words.extend(folder.from.rsplit('/').find(|part| !part.is_empty()));
        }
        let finder = |word: &[u8]| memmem::Finder::new(word).into_owned();
        Self {
            rules,
            hosts: change.hosts.clone(),
            needles: words.iter().map(|w| finder(w.as_bytes())).collect(),
            hex_needles: words
                .iter()
                .map(|w| finder(hex::encode_upper(w).as_bytes()))
                .collect(),
        }
    }

    fn touches(&self, value: &[u8]) -> bool {
        self.needles.iter().any(|n| n.find(value).is_some())
    }

    /// One value of a database.
    pub fn value(&self, value: &[u8]) -> Vec<u8> {
        self.host(value).unwrap_or_else(|| self.text(value, 0))
    }

    /// The new name when the whole text is one of the names.
    fn host(&self, text: &[u8]) -> Option<Vec<u8>> {
        let host = self.hosts.iter().find(|h| h.from.as_bytes() == text)?;
        Some(host.to.clone().into_bytes())
    }

    fn text(&self, v: &[u8], depth: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(v.len() + 64);
        let mut i = 0;
        while i < v.len() {
            if depth < MAX_DEPTH
                && let Some(counted) = counted(&v[i..])
            {
                let text =
                    (self.host(counted.text)).unwrap_or_else(|| self.text(counted.text, depth + 1));
                out.extend_from_slice(counted.head);
                out.extend_from_slice(text.len().to_string().as_bytes());
                out.extend_from_slice(counted.open);
                out.extend_from_slice(&text);
                out.extend_from_slice(counted.close);
                i += counted.taken;
                continue;
            }
            match self.rule_at(v, i) {
                Some(rule) => {
                    out.extend_from_slice(&rule.to);
                    i += rule.from.len();
                }
                None => {
                    out.push(v[i]);
                    i += 1;
                }
            }
        }
        out
    }

    fn rule_at(&self, v: &[u8], i: usize) -> Option<&Rule> {
        if !matches!(v[i], b'h' | b'/' | b'\\' | b'%') {
            return None;
        }
        self.rules.iter().find(|r| {
            v[i..].starts_with(&r.from)
                && ends(&v[i + r.from.len()..])
                && !(r.starts_path && i > 0 && (is_word(v[i - 1]) || v[i - 1] == b'.'))
        })
    }

    /// A settings file: also a host name that stands alone, as in a list of trusted domains or, with
    /// its dots escaped, in a rewrite rule. The name of a mail server is left as it is.
    pub fn settings(&self, text: &[u8]) -> Vec<u8> {
        let mut out = self.text(text, 0);
        for host in &self.hosts {
            for (from, to) in [
                (host.from.clone(), host.to.clone()),
                (host.from.replace('.', "\\."), host.to.replace('.', "\\.")),
            ] {
                out = replace_spans(&out, &from, &to, |text, at| {
                    let before = at.checked_sub(1).map(|p| text[p]);
                    let after = text.get(at + from.len()).copied();
                    let alone = if from.contains('\\') {
                        // After a dot it is the end of another name, such as `blog\.shop\.example`.
                        !before.is_some_and(|b| is_word(b) || b == b'.')
                            && ends(&text[at + from.len()..])
                    } else {
                        matches!(before, Some(b'\'' | b'"' | b'='))
                            && matches!(after, None | Some(b'\'' | b'"' | b'\n' | b'\r'))
                    };
                    let key = key_before(text, at);
                    alone && !["mail", "smtp", "imap"].iter().any(|k| key.contains(k))
                });
            }
        }
        out
    }

    /// Copies a dump from `reader` to `writer` with the values changed, and says how many were.
    pub fn sql(&self, mut reader: impl BufRead, mut writer: impl Write) -> io::Result<u64> {
        let mut scan = Scan {
            readdress: self,
            state: State::Code,
            before: [b'\n'; 2],
            held: Vec::new(),
            changed: 0,
        };
        loop {
            let chunk = match reader.fill_buf() {
                Ok([]) => break,
                Ok(chunk) => chunk,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            scan.feed(chunk, &mut writer)?;
            let taken = chunk.len();
            reader.consume(taken);
        }
        scan.end(&mut writer)?;
        writer.flush()?;
        Ok(scan.changed)
    }
}

/// A text with its length before it, at the start of a value.
struct Counted<'a> {
    /// All of it, in bytes.
    taken: usize,
    /// What stands before the length: `s:`, or `C:3:"Set":`.
    head: &'a [u8],
    /// What stands between the length and the text, and after the text.
    open: &'static [u8; 2],
    close: &'static [u8],
    text: &'a [u8],
}

/// `s:5:"hello";`, or `C:3:"Set":5:{hello}` of a class that writes itself. The number in
/// `O:3:"Set":5:{` counts properties, not bytes, so only a `C` is read this way.
fn counted(v: &[u8]) -> Option<Counted<'_>> {
    let number = |at: usize| {
        let digits = v.get(at..)?.iter().take(12);
        let end = at + digits.take_while(|b| b.is_ascii_digit()).count();
        let number: usize = std::str::from_utf8(&v[at..end]).ok()?.parse().ok()?;
        Some((number, end))
    };
    let (head, open, close): (usize, &'static [u8; 2], &'static [u8]) = match v {
        [b's', b':', ..] => (2, b":\"", b"\";"),
        [b'C', b':', ..] => {
            let (name, end) = number(2)?;
            let after = end.checked_add(name)?.checked_add(2)?;
            if v.get(end..end + 2)? != b":\"" || v.get(after..)?.get(..2)? != b"\":" {
                return None;
            }
            (after + 2, b":{", b"}")
        }
        _ => return None,
    };
    let (length, end) = number(head)?;
    let start = end + 2;
    if v.get(end..start)? != open {
        return None;
    }
    let after = start.checked_add(length)?;
    if !v.get(after..)?.starts_with(close) {
        return None;
    }
    Some(Counted {
        taken: after + close.len(),
        head: &v[..head],
        open,
        close,
        text: &v[start..after],
    })
}

enum State {
    Code,
    /// `--`, which starts a comment only before a blank.
    Dashes,
    /// `/*`, and `/*M`: code follows `/*!` and `/*M!`, anything else is a comment.
    Slash,
    SlashM,
    Line,
    Block,
    /// `"..."` or a name in backticks, and whether the last byte was a backslash.
    Name(u8, bool),
    /// `'...'`, and whether the last byte was a backslash.
    Value(bool),
    /// After a quote that ends the value, unless another one follows.
    ValueEnd,
    Hex,
}

struct Scan<'a> {
    readdress: &'a Readdress,
    state: State,
    /// The two bytes before this one, in code.
    before: [u8; 2],
    held: Vec<u8>,
    changed: u64,
}

impl Scan<'_> {
    fn feed(&mut self, chunk: &[u8], out: &mut impl Write) -> io::Result<()> {
        // What passes unchanged is written in one piece, from here.
        let mut from = 0;
        let mut i = 0;
        while i < chunk.len() {
            let b = chunk[i];
            match self.state {
                State::Code => {
                    let last = self.before[1];
                    let starts_hex = b == b'x' && last == b'0' && !is_word(self.before[0]);
                    self.before = [last, b];
                    match b {
                        b'\'' => {
                            out.write_all(&chunk[from..=i])?;
                            from = i + 1;
                            self.state = State::Value(false);
                        }
                        b'"' | b'`' => self.state = State::Name(b, false),
                        b'-' if last == b'-' => self.state = State::Dashes,
                        b'*' if last == b'/' => self.state = State::Slash,
                        b'#' => self.state = State::Line,
                        _ if starts_hex => {
                            out.write_all(&chunk[from..=i])?;
                            from = i + 1;
                            self.state = State::Hex;
                        }
                        _ => {}
                    }
                }
                State::Dashes if b.is_ascii_whitespace() => {
                    self.state = if b == b'\n' { State::Code } else { State::Line };
                }
                State::Dashes => {
                    self.state = State::Code;
                    continue;
                }
                State::Slash if b == b'M' => self.state = State::SlashM,
                State::Slash | State::SlashM => {
                    self.before = [b' '; 2];
                    self.state = if b == b'!' { State::Code } else { State::Block };
                    if b == b'*' {
                        self.before[1] = b;
                    }
                }
                State::Line => {
                    if b == b'\n' {
                        self.state = State::Code;
                    }
                }
                State::Block => {
                    if b == b'/' && self.before[1] == b'*' {
                        self.state = State::Code;
                    }
                    self.before = [b' ', if b == b'/' { b' ' } else { b }];
                }
                State::Name(quote, escaped) => {
                    self.state = if escaped {
                        State::Name(quote, false)
                    } else if b == quote {
                        State::Code
                    } else {
                        State::Name(quote, b == b'\\' && quote == b'"')
                    };
                }
                State::Value(true) => {
                    self.held.push(b);
                    from = i + 1;
                    self.state = State::Value(false);
                }
                State::Value(false) => {
                    let rest = &chunk[i..];
                    let plain = memchr2(b'\'', b'\\', rest).unwrap_or(rest.len());
                    self.held.extend_from_slice(&rest[..plain]);
                    i += plain;
                    if i < chunk.len() {
                        if chunk[i] == b'\\' {
                            self.held.push(b'\\');
                            self.state = State::Value(true);
                        } else {
                            self.state = State::ValueEnd;
                        }
                        i += 1;
                    }
                    from = i;
                    continue;
                }
                State::ValueEnd if b == b'\'' => {
                    self.held.extend_from_slice(b"''");
                    from = i + 1;
                    self.state = State::Value(false);
                }
                State::ValueEnd => {
                    self.end_value(out)?;
                    from = i;
                    continue;
                }
                State::Hex if b.is_ascii_hexdigit() => {
                    self.held.push(b);
                    from = i + 1;
                }
                State::Hex => {
                    self.end_hex(out)?;
                    from = i;
                    continue;
                }
            }
            i += 1;
        }
        out.write_all(&chunk[from.min(chunk.len())..])
    }

    fn end_value(&mut self, out: &mut impl Write) -> io::Result<()> {
        if self.readdress.touches(&self.held) {
            let old = unescape(&self.held);
            let new = self.readdress.value(&old);
            if new != old {
                self.changed += 1;
                self.held = escape(&new);
            }
        }
        out.write_all(&self.held)?;
        out.write_all(b"'")?;
        self.release();
        Ok(())
    }

    fn end_hex(&mut self, out: &mut impl Write) -> io::Result<()> {
        self.held.make_ascii_uppercase();
        if (self.readdress.hex_needles.iter()).any(|n| n.find(&self.held).is_some())
            && let Ok(old) = hex::decode(&self.held)
        {
            let new = self.readdress.value(&old);
            if new != old {
                self.changed += 1;
                self.held = hex::encode_upper(new).into_bytes();
            }
        }
        out.write_all(&self.held)?;
        self.release();
        Ok(())
    }

    /// Back to code, without keeping the room one large value took.
    fn release(&mut self) {
        self.held.clear();
        self.held.shrink_to(1 << 20);
        self.before = [b' '; 2];
        self.state = State::Code;
    }

    fn end(&mut self, out: &mut impl Write) -> io::Result<()> {
        match self.state {
            State::ValueEnd => self.end_value(out),
            State::Hex => self.end_hex(out),
            State::Value(_) => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the dump ends inside a value",
            )),
            _ => Ok(()),
        }
    }
}

fn unescape(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut bytes = raw.iter().copied().peekable();
    while let Some(b) = bytes.next() {
        match (b, bytes.peek().copied()) {
            (b'\'', Some(b'\'')) => {
                bytes.next();
                out.push(b'\'');
            }
            (b'\\', Some(next)) => {
                bytes.next();
                match next {
                    b'0' => out.push(0),
                    b'b' => out.push(8),
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'Z' => out.push(26),
                    b'%' | b'_' => out.extend([b'\\', next]),
                    _ => out.push(next),
                }
            }
            _ => out.push(b),
        }
    }
    out
}

fn escape(value: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(value.len() + value.len() / 8);
    for &b in value {
        match b {
            0 => out.extend(b"\\0"),
            b'\n' => out.extend(b"\\n"),
            b'\r' => out.extend(b"\\r"),
            26 => out.extend(b"\\Z"),
            b'\\' | b'\'' | b'"' => out.extend([b'\\', b]),
            _ => out.push(b),
        }
    }
    out
}

fn replace_spans(
    text: &[u8],
    from: &str,
    to: &str,
    wanted: impl Fn(&[u8], usize) -> bool,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut done = 0;
    for at in memmem::find_iter(text, from.as_bytes()) {
        if wanted(text, at) {
            out.extend_from_slice(&text[done..at]);
            out.extend_from_slice(to.as_bytes());
            done = at + from.len();
        }
    }
    out.extend_from_slice(&text[done..]);
    out
}

/// The word a setting is named by, in lower case: `db_name` before `'shop'` in
/// `define('DB_NAME', 'shop')`, `dbname` in `$CFG->dbname = 'shop'`.
fn key_before(text: &[u8], at: usize) -> String {
    let line = &text[at.saturating_sub(160)..at];
    let end = line
        .iter()
        .rposition(|b| is_word(*b))
        .map_or(0, |last| last + 1);
    let start = line[..end]
        .iter()
        .rposition(|b| !is_word(*b))
        .map_or(0, |gap| gap + 1);
    String::from_utf8_lossy(&line[start..end]).to_ascii_lowercase()
}

const DATA_KEYS: [&str; 5] = [
    "dataroot",
    "datadirectory",
    "file_private_path",
    "config_sync_directory",
    "dir_storage",
];

/// The absolute folders a settings file names as the place of the site's own data, outside its
/// document root: `$CFG->dataroot` of Moodle, `'datadirectory' =>` of Nextcloud, the private files
/// and the configuration of Drupal, `DIR_STORAGE` of OpenCart.
pub fn data_folders(text: &[u8]) -> Vec<String> {
    let mut found = Vec::new();
    for quote in *b"'\"" {
        for at in memmem::find_iter(text, &[quote, b'/']) {
            if DATA_KEYS.contains(&key_before(text, at).as_str())
                && let Some(end) = text[at + 1..].iter().position(|b| *b == quote)
                && let Ok(path) = std::str::from_utf8(&text[at + 1..at + 1 + end])
            {
                found.push(path.trim_end_matches('/').to_owned());
            }
        }
    }
    found
}

/// Whether `name` at `at` is the name of a database there, and not a user, a folder or another word
/// that is spelled the same: a user often has the name of its database.
fn names_database(text: &[u8], at: usize, name: &str) -> bool {
    let is_name = |b: u8| is_word(b) || b == b'$';
    let before = at.checked_sub(1).map(|p| text[p]);
    let after = text.get(at + name.len()).copied();
    if before.is_some_and(is_name)
        || after.is_some_and(|b| is_name(b) || matches!(b, b':' | b'@' | b'/'))
    {
        return false;
    }
    if before == Some(b'/') {
        // mysql://user:password@localhost/shop
        let start = text[..at]
            .iter()
            .rposition(|b| b.is_ascii_whitespace() || matches!(b, b'\'' | b'"' | b'='))
            .map_or(0, |p| p + 1);
        return memmem::find(&text[start..at], b"://").is_some_and(|p| p > 0);
    }
    let key = key_before(text, at);
    ["name", "database", "db"].iter().any(|k| key.contains(k))
        && !["user", "pass", "host", "prefix", "table"]
            .iter()
            .any(|k| key.contains(k))
}

/// Whether a settings file names the database.
pub fn uses_database(text: &[u8], name: &str) -> bool {
    memmem::find_iter(text, name.as_bytes()).any(|at| names_database(text, at, name))
}

/// The settings file with the database `from` named `to`.
pub fn rename_database(text: &[u8], from: &str, to: &str) -> Vec<u8> {
    replace_spans(text, from, to, |text, at| names_database(text, at, from))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to(host: &str, https: bool) -> Readdress {
        Readdress::new(&Move {
            hosts: ["", "www."]
                .map(|www| Renamed {
                    from: format!("{www}shop.example"),
                    to: format!("{www}{host}"),
                })
                .into(),
            to_https: https,
            folders: vec![Renamed {
                from: "/home/ann/public_html".into(),
                to: "/home/ann/staging".into(),
            }],
        })
    }

    fn value(text: &str) -> String {
        String::from_utf8(to("new.shop.example", true).value(text.as_bytes())).unwrap()
    }

    fn sql(text: &str) -> String {
        // Every way the stream may be cut into pieces gives the same answer.
        let all = [1, 2, 3, 7, 8192].map(|size| {
            let mut out = Vec::new();
            let reader = io::BufReader::with_capacity(size, text.as_bytes());
            to("new.shop.example", true).sql(reader, &mut out).unwrap();
            String::from_utf8(out).unwrap()
        });
        assert!(all.iter().all(|one| *one == all[0]), "{all:?}");
        all[0].clone()
    }

    #[test]
    fn an_address_changes_in_every_form_it_is_written_in() {
        for (old, new) in [
            (
                "http://shop.example/a?b=1",
                "https://new.shop.example/a?b=1",
            ),
            (
                "see https://www.shop.example.",
                "see https://www.new.shop.example.",
            ),
            (
                "src=\"//shop.example/x.png\"",
                "src=\"//new.shop.example/x.png\"",
            ),
            (
                r#"{"u":"http:\/\/shop.example\/a"}"#,
                r#"{"u":"https:\/\/new.shop.example\/a"}"#,
            ),
            (
                "link=http%3A%2F%2Fshop.example%2Fa",
                "link=https%3A%2F%2Fnew.shop.example%2Fa",
            ),
            (
                "/home/ann/public_html/wp-content",
                "/home/ann/staging/wp-content",
            ),
            ("shop.example", "new.shop.example"),
        ] {
            assert_eq!(value(old), new);
        }
    }

    #[test]
    fn another_place_with_a_like_name_stays() {
        for same in [
            "https://shop.example.org/",
            "https://shop.examples/",
            "https://my-shop.example/",
            "https://blog.shop.example/",
            "https://shop.example:8443/",
            "ann@shop.example",
            "/home/ann/public_html2/a",
            "/mnt/home/ann/public_html/a",
            "we sell at shop.example every day",
        ] {
            assert_eq!(value(same), same);
        }
    }

    #[test]
    fn php_lengths_are_counted_again_at_every_depth() {
        let inner = r#"a:1:{s:3:"url";s:19:"http://shop.example";}"#;
        let new_inner = r#"a:1:{s:3:"url";s:24:"https://new.shop.example";}"#;
        assert_eq!(value(inner), new_inner);
        let outer = format!("s:{}:\"{inner}\";", inner.len());
        assert_eq!(
            value(&outer),
            format!("s:{}:\"{new_inner}\";", new_inner.len())
        );
        // Bytes are counted, not letters.
        assert_eq!(
            value("s:24:\"متجر //shop.example/\";"),
            "s:28:\"متجر //new.shop.example/\";"
        );
        // A host that is a whole text, and the count of a class that writes itself.
        assert_eq!(
            value(r#"s:12:"shop.example";"#),
            r#"s:16:"new.shop.example";"#
        );
        let own = r#"x:i:0;s:14:"//shop.example";"#;
        let new_own = r#"x:i:0;s:18:"//new.shop.example";"#;
        assert_eq!(
            value(&format!("C:3:\"Set\":{}:{{{own}}}", own.len())),
            format!("C:3:\"Set\":{}:{{{new_own}}}", new_own.len())
        );
        // The number of an ordinary object counts its properties, whatever stands that far on.
        let object = r#"O:3:"Set":14://shop.example}"#;
        assert_eq!(value(object), r#"O:3:"Set":14://new.shop.example}"#);
        // A count that is wrong already is text like any other.
        assert_eq!(
            value("s:9:\"//shop.example\";"),
            "s:9:\"//new.shop.example\";"
        );
    }

    #[test]
    fn only_values_of_a_dump_change() {
        let dump = concat!(
            "-- Host: localhost  don't stop at https://shop.example\n",
            "/*!40101 SET NAMES utf8mb4 */;\n/* it's https://shop.example */\n",
            "CREATE TABLE `https://shop.example'` (`a` text COMMENT 'it''s');\n",
            r#"INSERT INTO `o` VALUES (1,'it\'s \"http://shop.example\"\n\\',NULL,5--3),(2,'a:1:{i:0;s:21:\"http://shop.example/a\";}','');"#,
            "\n# don't\nSET @x = \"it's\", @y = '//shop.example';\n",
        );
        let want = concat!(
            "-- Host: localhost  don't stop at https://shop.example\n",
            "/*!40101 SET NAMES utf8mb4 */;\n/* it's https://shop.example */\n",
            "CREATE TABLE `https://shop.example'` (`a` text COMMENT 'it''s');\n",
            r#"INSERT INTO `o` VALUES (1,'it\'s \"https://new.shop.example\"\n\\',NULL,5--3),(2,'a:1:{i:0;s:26:\"https://new.shop.example/a\";}','');"#,
            "\n# don't\nSET @x = \"it's\", @y = '//new.shop.example';\n",
        );
        assert_eq!(sql(dump), want);
    }

    #[test]
    fn binary_values_change_and_a_dump_that_was_cut_is_refused() {
        let hex = |text: &str| hex::encode_upper(text);
        let row = |text: &str| format!("INSERT INTO `c` VALUES (0x{},0x00FF);", hex(text));
        assert_eq!(
            sql(&row(r#"s:14:"//shop.example";"#)),
            row(r#"s:18:"//new.shop.example";"#)
        );
        let cut = to("new.shop.example", true).sql(&b"VALUES ('abc"[..], Vec::new());
        assert_eq!(cut.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn a_settings_file_gets_its_database_and_address_and_keeps_its_user() {
        let r = to("new.shop.example", false);
        let config = concat!(
            "define('DB_NAME', 'ann_shop');\ndefine('DB_USER', 'ann_shop');\n",
            "define('WP_HOME', 'https://shop.example');\n",
            "$conf = ['database' => 'ann_shop', 'username' => 'ann_shop', 'host' => 'localhost'];\n",
            "DATABASE_URL=mysql://ann_shop:pw@localhost/ann_shop?v=11\n",
            "'trusted' => ['shop.example'], 'smtp_host' => 'shop.example',\n",
            "RewriteCond %{HTTP_HOST} ^www\\.shop\\.example$\n",
            "RewriteCond %{HTTP_HOST} ^(www\\.)?shop\\.example$\n",
            "RewriteCond %{HTTP_HOST} ^blog\\.shop\\.example$\n",
            "$dir = '/home/ann/public_html/ann_shop/';\n",
        );
        assert!(uses_database(config.as_bytes(), "ann_shop"));
        assert!(!uses_database(
            b"define('DB_USER', 'ann_shop');",
            "ann_shop"
        ));
        let new = r.settings(&rename_database(config.as_bytes(), "ann_shop", "ann_copy"));
        assert_eq!(
            String::from_utf8(new).unwrap(),
            concat!(
                "define('DB_NAME', 'ann_copy');\ndefine('DB_USER', 'ann_shop');\n",
                "define('WP_HOME', 'http://new.shop.example');\n",
                "$conf = ['database' => 'ann_copy', 'username' => 'ann_shop', 'host' => 'localhost'];\n",
                "DATABASE_URL=mysql://ann_shop:pw@localhost/ann_copy?v=11\n",
                "'trusted' => ['new.shop.example'], 'smtp_host' => 'shop.example',\n",
                "RewriteCond %{HTTP_HOST} ^www\\.new\\.shop\\.example$\n",
                "RewriteCond %{HTTP_HOST} ^(www\\.)?new\\.shop\\.example$\n",
                "RewriteCond %{HTTP_HOST} ^blog\\.shop\\.example$\n",
                "$dir = '/home/ann/staging/ann_shop/';\n",
            )
        );
    }
}
