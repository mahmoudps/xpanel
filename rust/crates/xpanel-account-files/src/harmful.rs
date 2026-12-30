//! Tells which programs and settings of a website were most likely left by an intruder. Each
//! finding names a reason a person can check; nothing here changes a file.

use std::cell::Cell;
use std::ops::Range;

use crate::php_tokens::{Kind, Token, tokens};
use serde::Serialize;
use xpanel_core::protocol::without;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    /// A program in a folder that holds pictures and other uploads only.
    PictureProgram,
    /// A program with the name of a picture.
    DisguisedProgram,
    /// Code that hides what it runs, or runs what a visitor sends.
    HiddenCode,
    /// Settings that send the visitors of search engines to another website.
    VisitorRedirect,
    /// Settings that run a picture or a hidden file as a program.
    HiddenLoader,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Judgement {
    pub reason: Reason,
    /// Whether no honest website holds this; otherwise a person looks at it.
    pub certain: bool,
    /// The first line it is about.
    pub line: usize,
    /// The parts of the file to take out, as byte ranges in order.
    pub cuts: Vec<(usize, usize)>,
    /// Whether nothing worth keeping is left without them.
    pub whole: bool,
}

const RUNS: [&str; 3] = ["eval", "assert", "create_function"];
const COMMANDS: [&str; 6] = [
    "system",
    "exec",
    "shell_exec",
    "passthru",
    "popen",
    "proc_open",
];
const LOADS: [&str; 4] = ["include", "include_once", "require", "require_once"];
const DECODES: [&str; 8] = [
    "base64_decode",
    "gzinflate",
    "gzuncompress",
    "gzdecode",
    "str_rot13",
    "convert_uudecode",
    "hex2bin",
    "strrev",
];
const SENT: [&str; 4] = ["$_GET", "$_POST", "$_REQUEST", "$_COOKIE"];
const PICTURES: [&str; 8] = ["jpg", "jpeg", "png", "gif", "ico", "webp", "bmp", "svg"];
const PROGRAMS: [&str; 8] = [
    "php", "phtml", "phar", "php3", "php4", "php5", "php7", "phps",
];
const PICTURE_FOLDERS: [&str; 3] = ["uploads", "images", "img"];
const SEARCH_ENGINES: [&str; 5] = ["google", "bing", "yahoo", "yandex", "msn"];
/// A text this long inside a program is data somebody packed.
const PACKED: usize = 5000;
/// The steps one program may take to be read. An honest one takes a few million; one that is
/// built to hold the search up is for a person to look at.
const STEPS: usize = 50_000_000;
/// A file with more marked parts than this is taken out as a whole.
const CUTS: usize = 200;

fn extension(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let ending = name.rsplit_once('.').map_or("", |(_, e)| e);
    ending.to_ascii_lowercase()
}

pub fn is_program(path: &str) -> bool {
    PROGRAMS.contains(&extension(path).as_str())
}

pub fn is_picture(path: &str) -> bool {
    PICTURES.contains(&extension(path).as_str())
}

pub fn is_setting(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name == ".htaccess" || name == ".user.ini"
}

fn line_of(source: &[u8], at: usize) -> usize {
    source[..at].iter().filter(|b| **b == b'\n').count() + 1
}

/// One program read as its meaningful tokens.
struct Program<'a> {
    source: &'a [u8],
    tokens: Vec<Token>,
    steps: Cell<usize>,
}

impl<'a> Program<'a> {
    fn read(source: &'a [u8]) -> Self {
        let mut tokens = tokens(source);
        tokens.retain(|t| t.kind != Kind::Comment);
        Self {
            source,
            tokens,
            steps: Cell::new(0),
        }
    }

    fn spend(&self, steps: usize) {
        self.steps.set(self.steps.get().saturating_add(steps));
    }

    fn is_spent(&self) -> bool {
        self.steps.get() > STEPS
    }

    fn text(&self, at: usize) -> &'a [u8] {
        let t = &self.tokens[at];
        &self.source[t.start..t.end]
    }

    fn kind(&self, at: usize) -> Option<Kind> {
        self.tokens.get(at).map(|t| t.kind)
    }

    fn is(&self, at: usize, names: &[&str]) -> bool {
        let text = self.text(at);
        match self.tokens[at].kind {
            Kind::Word => names
                .iter()
                .any(|n| text.eq_ignore_ascii_case(n.as_bytes())),
            Kind::Variable => names.iter().any(|n| text == n.as_bytes()),
            _ => false,
        }
    }

    /// A function of PHP itself is called here, not a method or a function of that name.
    fn is_call(&self, at: usize) -> bool {
        let before = at.checked_sub(1);
        let own = before.is_some_and(|b| {
            let method = matches!(self.kind(b), Some(Kind::Sign(b'>' | b':')));
            method || self.is(b, &["function", "new"])
        });
        self.kind(at + 1) == Some(Kind::Sign(b'(')) && !own
    }

    /// The tokens between the bracket at `open` and the one that closes it.
    fn inside(&self, open: usize) -> Range<usize> {
        open + 1..self.argument_end(open + 1, false)
    }

    /// The end of the argument that starts at `from`; `one` stops at a comma too.
    fn argument_end(&self, from: usize, one: bool) -> usize {
        let mut depth = 0i32;
        for (at, token) in self.tokens.iter().enumerate().skip(from) {
            self.spend(1);
            match token.kind {
                _ if self.is_spent() => break,
                Kind::Sign(b'(' | b'[') => depth += 1,
                Kind::Sign(b')' | b']') if depth == 0 => return at,
                Kind::Sign(b')' | b']') => depth -= 1,
                Kind::Sign(b',' | b';') | Kind::Close if one && depth == 0 => return at,
                _ => {}
            }
        }
        self.tokens.len()
    }

    /// The tokens of the statement around `at`, with the `;` that ends it.
    fn statement(&self, at: usize) -> Range<usize> {
        let ends = |kind| {
            matches!(
                kind,
                Kind::Sign(b';' | b'{' | b'}') | Kind::Open | Kind::Close | Kind::Html
            )
        };
        let start = (0..at)
            .rev()
            .find(|i| ends(self.tokens[*i].kind))
            .map_or(0, |i| i + 1);
        self.spend(at - start);
        let mut depth = 0i32;
        for (end, token) in self.tokens.iter().enumerate().skip(at) {
            self.spend(1);
            match token.kind {
                _ if self.is_spent() => break,
                Kind::Sign(b'(' | b'[' | b'{') => depth += 1,
                Kind::Sign(b')' | b']' | b'}') => {
                    depth -= 1;
                    if depth < 0 {
                        return start..end;
                    }
                }
                Kind::Sign(b';') if depth == 0 => return start..end + 1,
                Kind::Close | Kind::Html => return start..end,
                _ => {}
            }
        }
        start..self.tokens.len()
    }

    /// The text of neighbouring strings joined by dots, with `\x41` and `\101` read, and the
    /// token after them, with how many there are.
    fn joined(&self, at: usize) -> (Vec<u8>, usize, usize) {
        let mut text = Vec::new();
        let (mut next, mut pieces) = (at, 0);
        while self.kind(next) == Some(Kind::Text) {
            let raw = self.text(next);
            self.spend(raw.len());
            if self.is_spent() {
                next += 1;
                break;
            }
            let inner = raw.get(1..raw.len().saturating_sub(1)).unwrap_or_default();
            text.extend(read_escapes(inner));
            next += 1;
            pieces += 1;
            if self.kind(next) == Some(Kind::Sign(b'.')) && self.kind(next + 1) == Some(Kind::Text)
            {
                next += 1;
            } else {
                break;
            }
        }
        (text, next, pieces)
    }

    /// The strings in a part of the program, neighbours joined, each with its tokens.
    fn texts(&self, range: Range<usize>) -> impl Iterator<Item = (String, Range<usize>)> {
        let mut at = range.start;
        std::iter::from_fn(move || {
            while at < range.end && self.kind(at) != Some(Kind::Text) {
                at += 1;
            }
            let from = (at < range.end).then_some(at)?;
            let (text, next, _) = self.joined(from);
            at = next;
            Some((String::from_utf8_lossy(&text).into_owned(), from..next))
        })
    }

    /// Whether a statement puts the name of a decoder together from pieces. Some honest plugins
    /// do; what they do with the name decides.
    fn names_a_decoder(&self, range: Range<usize>) -> bool {
        self.texts(range)
            .any(|(text, _)| DECODES.contains(&text.to_ascii_lowercase().as_str()))
    }

    /// The statements that hide what they run, and whether each is certain.
    fn hidden(&self) -> Vec<(usize, bool)> {
        let decodes =
            |range: Range<usize>| range.clone().any(|i| self.is(i, &DECODES)) && !range.is_empty();
        let sent = |range: Range<usize>| range.into_iter().any(|i| self.is(i, &SENT));
        let mut packed = false;
        let mut decoded: Vec<&[u8]> = Vec::new();
        let mut found = Vec::new();
        let mut at = 0;
        while at < self.tokens.len() && !self.is_spent() {
            match self.tokens[at].kind {
                Kind::Variable if self.kind(at + 1) == Some(Kind::Sign(b'=')) => {
                    let statement = self.statement(at);
                    let range = at..statement.end;
                    if decodes(range.clone()) || self.names_a_decoder(range) {
                        decoded.push(self.text(at));
                    }
                }
                // The name of the function comes from the visitor.
                Kind::Variable
                    if self.is(at, &SENT) && self.kind(at + 1) == Some(Kind::Sign(b'[')) =>
                {
                    let after = self.inside(at + 1).end + 1;
                    if self.kind(after) == Some(Kind::Sign(b'(')) {
                        found.push((at, true));
                    }
                }
                Kind::Word if self.is(at, &RUNS) && self.is_call(at) => {
                    let mut args = self.inside(at + 1);
                    // `assert` runs its argument only when that is a text; a comparison is not.
                    if self.is(at, &["assert"]) {
                        let alone = args.len() == 1;
                        let start = args.start;
                        let runs = |i| self.is(i, &DECODES) || self.is(i, &SENT) || alone;
                        args = if !args.is_empty() && runs(start) {
                            start..start + 1
                        } else {
                            start..start
                        };
                    }
                    self.spend(args.len().saturating_mul(1 + decoded.len()));
                    let from_decoded = args.clone().any(|i| {
                        self.tokens[i].kind == Kind::Variable && decoded.contains(&self.text(i))
                    });
                    if decodes(args.clone()) || sent(args) || from_decoded {
                        found.push((at, true));
                    } else if packed {
                        found.push((at, false));
                    }
                }
                Kind::Word if self.is(at, &COMMANDS) && self.is_call(at) => {
                    if sent(self.inside(at + 1)) {
                        found.push((at, false));
                    }
                }
                Kind::Word if self.is(at, &LOADS) => {
                    let first = at + 1 + usize::from(self.kind(at + 1) == Some(Kind::Sign(b'(')));
                    let mut texts = self.texts(first..self.argument_end(first, true));
                    let hidden = texts.any(|(path, pieces)| {
                        let coded = pieces.into_iter().any(|i| {
                            self.kind(i) == Some(Kind::Text)
                                && self.text(i).windows(2).any(|w| w == b"\\x")
                        });
                        // A drawing is text, and some pages put it in this way.
                        coded || (is_picture(&path) && extension(&path) != "svg")
                    });
                    if hidden {
                        found.push((at, true));
                    }
                }
                Kind::Text => {
                    let raw = self.text(at);
                    packed |= raw.len() > PACKED && !raw.contains(&b' ');
                    let (text, next, pieces) = self.joined(at);
                    let text = String::from_utf8_lossy(&text).to_ascii_lowercase();
                    let names = |list: &[&str]| list.contains(&text.as_str());
                    let plain = raw.eq_ignore_ascii_case(format!("'{text}'").as_bytes())
                        || raw.eq_ignore_ascii_case(format!("\"{text}\"").as_bytes());
                    let coded = raw.contains(&b'\\') || pieces > 2;
                    if !plain && coded && (names(&DECODES) || names(&RUNS) || names(&COMMANDS)) {
                        found.push((at, true));
                    }
                    at = next;
                    continue;
                }
                _ => {}
            }
            at += 1;
        }
        found
    }

    fn judge(&self) -> Option<Judgement> {
        let judged = self.judge_parts();
        if !self.is_spent() {
            return judged;
        }
        Some(Judgement {
            reason: Reason::HiddenCode,
            certain: false,
            line: 1,
            cuts: Vec::new(),
            whole: true,
        })
    }

    fn judge_parts(&self) -> Option<Judgement> {
        let found = self.hidden();
        let certain = found.iter().any(|(_, sure)| *sure);
        let wanted: Vec<usize> = found
            .iter()
            .filter(|(_, sure)| *sure || !certain)
            .map(|(at, _)| *at)
            .collect();
        let first = *wanted.first()?;
        let mut cuts: Vec<(usize, usize)> = Vec::new();
        for at in wanted {
            let range = self.statement(at);
            let bytes = (
                self.tokens[range.start].start,
                self.tokens[range.end - 1].end,
            );
            match cuts.last_mut() {
                Some(last) if bytes.0 < last.1 => last.1 = last.1.max(bytes.1),
                _ => cuts.push(bytes),
            }
        }
        let whole = cuts.len() > CUTS || self.nothing_left(&cuts);
        cuts.truncate(CUTS);
        Some(Judgement {
            reason: Reason::HiddenCode,
            certain,
            line: line_of(self.source, self.tokens[first].start),
            whole,
            cuts,
        })
    }

    /// Without `cuts` the program does nothing, or most of the file is gone, or what is left
    /// still runs what a visitor sends.
    fn nothing_left(&self, cuts: &[(usize, usize)]) -> bool {
        let cut: usize = cuts.iter().map(|(s, e)| e - s).sum();
        let left = without(self.source, cuts);
        let left = Program::read(&left);
        let empty = left
            .tokens
            .iter()
            .all(|t| matches!(t.kind, Kind::Open | Kind::Close | Kind::Sign(_)));
        empty || cut * 2 > self.source.len() || !left.hidden().is_empty()
    }

    /// Whether the program does anything: `<?php // Silence is golden.` does not.
    fn does_something(&self) -> bool {
        let first = self
            .tokens
            .iter()
            .position(|t| t.kind != Kind::Open && t.kind != Kind::Close);
        first.is_some_and(|at| {
            !(self.is(
                at,
                &["exit", "die", "return", "http_response_code", "header"],
            ))
        })
    }
}

fn read_escapes(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut at = 0;
    while at < text.len() {
        let digits = |skip: usize, most: usize, radix: u32| {
            let rest = text.get(at + skip..).unwrap_or_default();
            let count = rest
                .iter()
                .take(most)
                .take_while(|b| (**b as char).is_digit(radix))
                .count();
            let value = std::str::from_utf8(&rest[..count]).ok()?;
            Some((u32::from_str_radix(value, radix).ok()?, skip + count))
        };
        let read = match (text[at], text.get(at + 1)) {
            (b'\\', Some(b'x')) => digits(2, 2, 16),
            (b'\\', Some(b'0'..=b'7')) => digits(1, 3, 8),
            _ => None,
        };
        match read {
            Some((value, length)) => {
                out.push(value as u8);
                at += length;
            }
            None => {
                out.push(text[at]);
                at += 1;
            }
        }
    }
    out
}

/// `2026/12` directly under `uploads`: WordPress puts pictures there and nothing else.
fn in_monthly_uploads(folders: &[&str]) -> bool {
    let number = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    folders
        .windows(3)
        .any(|w| w[0] == "uploads" && number(w[1], 4) && number(w[2], 2))
}

pub fn judge_program(path: &str, source: &[u8]) -> Option<Judgement> {
    let program = Program::read(source);
    let judged = program.judge();
    if judged.as_ref().is_some_and(|j| j.certain) {
        return judged;
    }
    let mut folders: Vec<&str> = path.split('/').collect();
    folders.pop();
    let among_pictures = folders.iter().any(|f| {
        PICTURE_FOLDERS
            .iter()
            .any(|known| f.eq_ignore_ascii_case(known))
    });
    if among_pictures && program.does_something() {
        return Some(Judgement {
            reason: Reason::PictureProgram,
            certain: in_monthly_uploads(&folders),
            line: 1,
            cuts: Vec::new(),
            whole: true,
        });
    }
    judged
}

const PICTURE_STARTS: [&[u8]; 8] = [
    b"\xff\xd8\xff",
    b"\x89PNG",
    b"GIF8",
    b"RIFF",
    b"BM",
    b"\0\0\x01\0",
    b"\0\0\x02\0",
    b"<svg",
];

/// `head` is the start of a file with the name of a picture.
pub fn judge_picture(head: &[u8]) -> Option<Judgement> {
    let at = head
        .windows(5)
        .position(|w| w.eq_ignore_ascii_case(b"<?php"))?;
    let real = PICTURE_STARTS.iter().any(|start| head.starts_with(start));
    Some(Judgement {
        reason: Reason::DisguisedProgram,
        certain: !real,
        line: line_of(head, at),
        cuts: Vec::new(),
        whole: true,
    })
}

/// The lines of a settings file, each with its place in it, the line end included.
fn lines(source: &str) -> impl Iterator<Item = (Range<usize>, String)> {
    let mut start = 0;
    source.split_inclusive('\n').map(move |line| {
        let range = start..start + line.len();
        start = range.end;
        (range, line.trim().to_ascii_lowercase())
    })
}

/// What a settings file is judged by: the number of a line and the bytes it is about.
type Marked = (usize, Range<usize>);

pub fn judge_setting(source: &[u8]) -> Option<Judgement> {
    let text = String::from_utf8_lossy(source);
    // A file that is not text has other byte positions than its reading.
    let exact = matches!(text, std::borrow::Cow::Borrowed(_));
    let mut redirect: Option<Marked> = None;
    let mut loader: Option<Marked> = None;
    let mut conditions: Option<(usize, bool)> = None;
    for (number, (place, line)) in lines(&text).enumerate() {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.first().copied().unwrap_or_default() {
            "rewritecond" => {
                let who = line.contains("http_referer") || line.contains("http_user_agent");
                let engines = SEARCH_ENGINES.iter().any(|e| line.contains(e));
                let (start, seen) = conditions.unwrap_or((place.start, false));
                conditions = Some((start, seen || (who && engines)));
            }
            "rewriterule" => {
                let away = words
                    .get(2)
                    .is_some_and(|to| to.starts_with("http://") || to.starts_with("https://"));
                let same = line.contains("%{http_host}") || line.contains("%{server_name}");
                if let Some((start, true)) = conditions
                    && away
                    && !same
                {
                    redirect = redirect.or(Some((number, start..place.end)));
                }
                conditions = None;
            }
            "" => {}
            _ => {
                conditions = None;
                let prepends =
                    line.contains("auto_prepend_file") || line.contains("auto_append_file");
                let target = line.rsplit([' ', '=', '\t']).next().unwrap_or_default();
                let target = target.trim_matches(['"', '\'']);
                let hidden = target
                    .rsplit('/')
                    .next()
                    .is_some_and(|name| name.starts_with('.'));
                let as_program = (line.contains("x-httpd-php") || line.contains("php-script"))
                    && words
                        .iter()
                        .any(|w| is_picture(w) || PICTURES.contains(&w.trim_start_matches('.')));
                if (prepends && (is_picture(target) || hidden)) || as_program {
                    loader = loader.or(Some((number, place)));
                }
            }
        }
    }
    let (reason, (line, place)) = match (redirect, loader) {
        (Some(marked), _) => (Reason::VisitorRedirect, marked),
        (None, Some(marked)) => (Reason::HiddenLoader, marked),
        (None, None) => return None,
    };
    let cuts = vec![(place.start, place.end)];
    let empty = without(text.as_bytes(), &cuts)
        .iter()
        .all(u8::is_ascii_whitespace);
    Some(Judgement {
        reason,
        certain: true,
        line: line + 1,
        cuts: if exact { cuts } else { Vec::new() },
        whole: empty || !exact,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(source: &str) -> Option<Judgement> {
        judge_program("index.php", source.as_bytes())
    }

    fn cleaned(source: &str) -> String {
        let found = program(source).expect("found");
        assert!(found.certain && !found.whole, "{found:?}");
        String::from_utf8(without(source.as_bytes(), &found.cuts)).unwrap()
    }

    #[test]
    fn hidden_code_is_cut_out_and_the_rest_of_the_file_stays() {
        let own = "define( 'A', 'b' );\nrequire A . '/version.php';\nstart_the_website();\n";
        let marked = "eval( /* x */ base64_decode( 'bWFya2Vy' ) );";
        assert_eq!(
            cleaned(&format!("<?php\n{marked}\n{own}")),
            format!("<?php\n\n{own}")
        );
        // On the first line, with a program of its own around it.
        assert_eq!(
            cleaned(&format!("<?php @{marked} ?><?php\n{own}")),
            format!("<?php  ?><?php\n{own}")
        );
        // Inside a function, and decoded a step earlier.
        let steps = "<?php\nfunction a() { $x = gzinflate($y); if ($x) assert($x); return 1; }\n";
        let kept = cleaned(&format!("{steps}{own}"));
        assert!(kept.contains("return 1; }") && !kept.contains("assert"));
    }

    #[test]
    fn a_name_put_together_from_pieces_is_hidden_code() {
        assert!(program("<?php $f = 'base' . '64_dec' . 'ode'; echo 1;").is_some());
        assert!(program("<?php $f = \"\\x65\\x76\\x61\\x6c\"; echo 1;").is_some());
        assert!(program("<?php $f = 'base64_decode'; echo $f;").is_none());
        assert!(program("<?php $f = 'base64' . '_decode'; echo $f($a);").is_none());
        assert!(program("<?php $f = 'base64' . '_decode'; eval($f($a));").is_some());
        assert!(program("<?php @include \"\\x2ftmp/a\"; echo 1;").is_some());
        assert!(program("<?php include 'img/logo.ico';").is_some());
    }

    #[test]
    fn a_file_built_to_hold_the_search_up_is_given_up_and_shown_to_a_person() {
        let many = 200_000;
        for source in [
            format!("<?php {}", "eval(".repeat(many)),
            format!("<?php [{}];", "$a=1,".repeat(many)),
            format!(
                "<?php {}",
                "$a=base64_decode($a);eval($b);".repeat(many / 4)
            ),
        ] {
            let program = Program::read(source.as_bytes());
            // All the steps take a test build many seconds.
            program.spend(STEPS - 500_000);
            let found = program.judge().expect("found");
            assert!(!found.certain && found.whole, "{found:?}");
            assert!(program.steps.get() < STEPS + 10_000_000, "it goes on");
        }
        // Long and honest: a page kept in pieces, and texts that look like the start of one.
        let pieces = format!(
            "<?php $page = {}'';",
            "'<p>one line of it</p>' . ".repeat(many / 4)
        );
        assert_eq!(judge_program("a.php", pieces.as_bytes()), None);
        let starts = format!("<?php {}", "<<<a".repeat(many));
        assert_eq!(judge_program("a.php", starts.as_bytes()), None);
        assert_eq!(judge_setting("\n".repeat(many).as_bytes()), None);
        // More places than a person could look through: the file goes as a whole.
        let marked = "eval(base64_decode('bWFya2Vy')); own_program_of_the_website();\n";
        let found = program(&format!("<?php\n{}", marked.repeat(300))).unwrap();
        assert!(found.certain && found.whole && found.cuts.len() == CUTS);
    }

    #[test]
    fn a_program_that_runs_what_a_visitor_sends_goes_as_a_whole() {
        let found = program("<?php @eval($_POST['marker']);").unwrap();
        assert!(found.certain && found.whole);
        let found = program("<?php $_GET['a']($_GET['b']);").unwrap();
        assert!(found.certain && found.whole);
        // A command is a matter for a person: some tools of an operator do this.
        let found = program("<?php if ($ok) { exec($_POST['marker']); } other(); done();").unwrap();
        assert!(!found.certain);
    }

    #[test]
    fn honest_programs_are_left_alone() {
        for honest in [
            "<?php // eval(base64_decode($x));\necho 'eval(base64_decode(1))';",
            "<?php $a = base64_decode($_POST['a']); save($a);",
            "<?php $twig->eval(base64_decode($a)); function assert($_GET) {}",
            "<?php $this->exec($_POST['a']); Shell::system($_GET['a']);",
            "<?php include __DIR__ . '/header.php'; assert($a !== null);",
            "<?php $a = hex2bin($b); assert(is_string($a)); assert($a !== false);",
            "<?php return [require 'a.php', 'logo.png']; ?><?php include 'img/copy.svg' ?>",
            "<?php header('Content-Type: image/png'); readfile('logo.png');",
        ] {
            assert_eq!(program(honest), None, "{honest}");
        }
    }

    #[test]
    fn a_program_among_pictures_is_found_unless_it_does_nothing() {
        let at = |path: &str, source: &str| judge_program(path, source.as_bytes());
        let found = at("wp-content/uploads/2026/12/image.php", "<?php echo 1;").unwrap();
        assert_eq!(
            (found.reason, found.certain),
            (Reason::PictureProgram, true)
        );
        let found = at("images/thumb.php", "<?php resize();").unwrap();
        assert!(!found.certain);
        assert_eq!(
            at(
                "wp-content/uploads/index.php",
                "<?php\n// Silence is golden."
            ),
            None
        );
        assert_eq!(
            at("wp-content/uploads/a/log.php", "<?php exit(0); ?>\nlog"),
            None
        );
        assert_eq!(at("app/thumb.php", "<?php resize();"), None);
    }

    #[test]
    fn a_program_with_the_name_of_a_picture_is_found() {
        assert!(judge_picture(b"<?php echo 1;").unwrap().certain);
        assert!(!judge_picture(b"\x89PNG....<?php echo 1;").unwrap().certain);
        assert_eq!(judge_picture(b"\x89PNG......"), None);
        assert!(is_picture("a/b.ICO") && !is_picture("a/ico") && is_program("a.PhP5"));
    }

    #[test]
    fn settings_that_send_visitors_away_lose_those_lines_only() {
        let own = "RewriteCond %{HTTPS} off\nRewriteRule ^ https://%{HTTP_HOST}/ [R=301]\n";
        let away = "RewriteCond %{HTTP_REFERER} (google|bing) [NC]\nRewriteRule ^ http://other.example/ [R,L]\n";
        assert_eq!(judge_setting(own.as_bytes()), None);
        let text = format!("RewriteEngine On\n{away}{own}");
        let found = judge_setting(text.as_bytes()).unwrap();
        assert_eq!(
            (found.reason, found.line, found.whole),
            (Reason::VisitorRedirect, 3, false)
        );
        let kept = without(text.as_bytes(), &found.cuts);
        assert_eq!(
            String::from_utf8(kept).unwrap(),
            format!("RewriteEngine On\n{own}")
        );
        // A search engine that is refused, not sent away.
        let refuse = "RewriteCond %{HTTP_USER_AGENT} yandex\nRewriteRule ^ - [F]\n";
        assert_eq!(judge_setting(refuse.as_bytes()), None);
    }

    #[test]
    fn settings_that_run_a_picture_as_a_program_are_found() {
        for bad in [
            "auto_prepend_file = \"/home/a/www/img/logo.ico\"\n",
            "php_value auto_prepend_file .cache\n",
            "AddType application/x-httpd-php .php .jpg\n",
        ] {
            let found = judge_setting(bad.as_bytes()).unwrap();
            assert_eq!(
                (found.reason, found.whole),
                (Reason::HiddenLoader, true),
                "{bad}"
            );
        }
        for honest in [
            "auto_prepend_file = '/home/a/www/firewall-waf.php'\n",
            "AddType application/x-httpd-php .php .html\nAddType image/x-icon .ico\n",
        ] {
            assert_eq!(judge_setting(honest.as_bytes()), None, "{honest}");
        }
    }
}
