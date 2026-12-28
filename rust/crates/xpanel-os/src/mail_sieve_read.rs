//! Reads the Sieve script another panel kept for a mailbox into the rules Email Filters saves and
//! the mailbox's autoresponder. A rule with no exact counterpart here is returned with the reason;
//! nothing is approximated.

use serde_json::{Value, json};

/// Blocks and tests inside one another; a deeper script is refused.
const MAX_DEPTH: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vacation {
    pub subject: String,
    pub body: String,
    /// The body is HTML.
    pub html: bool,
    pub interval_hours: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    /// `name`, `enabled`, `matchAll`, `conditions` and `actions`, as a saved filter has them.
    Rule(Value),
    Vacation(Vacation),
    Refused {
        name: String,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Word(String),
    Tag(String),
    Text(String),
    Number(u64),
    Comment(String),
    Mark(char),
}

/// Roundcube keeps the tests of a rule that is off behind `if false #`; the reader names it so.
const OFF: &str = "rule_is_off";

type Read<T> = std::result::Result<T, String>;

fn tokens(script: &str) -> Read<Vec<Token>> {
    let unreadable = || "the script is not readable".to_owned();
    let mut out = Vec::new();
    let mut rest = script;
    while let Some(c) = rest.chars().next() {
        if c.is_whitespace() || c == '\u{feff}' {
            rest = &rest[c.len_utf8()..];
        } else if c == '#' {
            let end = rest.find('\n').unwrap_or(rest.len());
            out.push(Token::Comment(rest[1..end].trim().to_owned()));
            rest = &rest[end..];
        } else if let Some(inner) = rest.strip_prefix("/*") {
            rest = &inner[inner.find("*/").ok_or_else(unreadable)? + 2..];
        } else if c == '"' {
            let mut text = String::new();
            let mut chars = rest[1..].char_indices();
            let end = loop {
                match chars.next().ok_or_else(unreadable)? {
                    (at, '"') => break at,
                    (_, '\\') => text.push(chars.next().ok_or_else(unreadable)?.1),
                    (_, other) => text.push(other),
                }
            };
            out.push(Token::Text(text));
            rest = &rest[1 + end + 1..];
        } else if c.is_ascii_digit() {
            let end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            let number: u64 = rest[..end].parse().map_err(|_| unreadable())?;
            rest = &rest[end..];
            let unit = match rest.chars().next().map(|c| c.to_ascii_uppercase()) {
                Some('K') => 1 << 10,
                Some('M') => 1 << 20,
                Some('G') => 1 << 30,
                _ => 1,
            };
            if unit > 1 {
                rest = &rest[1..];
            }
            out.push(Token::Number(
                number.checked_mul(unit).ok_or_else(unreadable)?,
            ));
        } else if c.is_ascii_alphabetic() || matches!(c, '_' | ':') {
            let end = rest[1..]
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .map_or(rest.len(), |at| at + 1);
            let word = rest[..end].to_ascii_lowercase();
            rest = &rest[end..];
            if word == "text" && rest.starts_with(':') {
                let (_, lines) = rest.split_once('\n').ok_or_else(unreadable)?;
                let mut text = String::new();
                let mut left = lines;
                loop {
                    let (line, next) = left.split_once('\n').unwrap_or((left, ""));
                    let line = line.trim_end_matches('\r');
                    if line == "." {
                        rest = next;
                        break;
                    }
                    if next.is_empty() {
                        return Err(unreadable());
                    }
                    text.push_str(line.strip_prefix('.').unwrap_or(line));
                    text.push('\n');
                    left = next;
                }
                out.push(Token::Text(text));
            } else if let Some(tag) = word.strip_prefix(':') {
                out.push(Token::Tag(tag.to_owned()));
            } else {
                out.push(Token::Word(word));
            }
        } else if "[](){},;".contains(c) {
            out.push(Token::Mark(c));
            rest = &rest[1..];
        } else {
            return Err(unreadable());
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq)]
enum Arg {
    Tag(String),
    Number(u64),
    Texts(Vec<String>),
}

/// A command or a test: its word, its arguments, the tests it holds and its block.
#[derive(Debug, Clone, Default)]
struct Node {
    word: String,
    args: Vec<Arg>,
    tests: Vec<Node>,
    block: Vec<Node>,
    comment: Option<String>,
}

struct Parser {
    tokens: std::iter::Peekable<std::vec::IntoIter<Token>>,
}

impl Parser {
    fn next(&mut self) -> Option<Token> {
        loop {
            match self.tokens.next() {
                Some(Token::Comment(_)) => {}
                other => return other,
            }
        }
    }

    fn peek(&mut self) -> Option<&Token> {
        while matches!(self.tokens.peek(), Some(Token::Comment(_))) {
            self.tokens.next();
        }
        self.tokens.peek()
    }

    /// The commands up to the end of the script, or up to the `}` of the block they are in.
    fn commands(&mut self, depth: usize) -> Read<Vec<Node>> {
        let mut out = Vec::new();
        let mut comment = None;
        loop {
            match self.tokens.next() {
                Some(Token::Comment(text)) => comment = Some(text),
                Some(Token::Mark('}')) if depth > 0 => return Ok(out),
                Some(Token::Mark(';')) => {}
                Some(Token::Word(word)) => {
                    let mut node = self.node(word, depth)?;
                    match self.next() {
                        Some(Token::Mark(';')) => {}
                        Some(Token::Mark('{')) => node.block = self.commands(depth + 1)?,
                        _ => return Err("the script is not readable".to_owned()),
                    }
                    node.comment = comment.take();
                    out.push(node);
                }
                None if depth == 0 => return Ok(out),
                _ => return Err("the script is not readable".to_owned()),
            }
        }
    }

    fn node(&mut self, word: String, depth: usize) -> Read<Node> {
        if depth > MAX_DEPTH {
            return Err("the script is nested too deeply".to_owned());
        }
        let mut node = Node {
            word,
            ..Node::default()
        };
        loop {
            match self.peek() {
                Some(Token::Tag(_) | Token::Number(_) | Token::Text(_) | Token::Mark('[')) => {
                    let arg = match self.next() {
                        Some(Token::Tag(t)) => Arg::Tag(t),
                        Some(Token::Number(n)) => Arg::Number(n),
                        Some(Token::Text(t)) => Arg::Texts(vec![t]),
                        _ => Arg::Texts(self.texts()?),
                    };
                    node.args.push(arg);
                }
                Some(Token::Mark('(')) => {
                    self.next();
                    loop {
                        let Some(Token::Word(word)) = self.next() else {
                            return Err("the script is not readable".to_owned());
                        };
                        node.tests.push(self.node(word, depth + 1)?);
                        match self.next() {
                            Some(Token::Mark(',')) => {}
                            Some(Token::Mark(')')) => return Ok(node),
                            _ => return Err("the script is not readable".to_owned()),
                        }
                    }
                }
                Some(Token::Word(_)) => {
                    if let Some(Token::Word(word)) = self.next() {
                        node.tests.push(self.node(word, depth + 1)?);
                    }
                    return Ok(node);
                }
                _ => return Ok(node),
            }
        }
    }

    fn texts(&mut self) -> Read<Vec<String>> {
        let mut out = Vec::new();
        loop {
            match (self.next(), out.is_empty()) {
                (Some(Token::Text(t)), _) => out.push(t),
                (Some(Token::Mark(']')), true) => return Ok(out),
                _ => return Err("the script is not readable".to_owned()),
            }
            match self.next() {
                Some(Token::Mark(',')) => {}
                Some(Token::Mark(']')) => return Ok(out),
                _ => return Err("the script is not readable".to_owned()),
            }
        }
    }
}

type Arguments<'a> = (Vec<(&'a str, &'a Arg)>, Vec<&'a str>, Vec<&'a Arg>);

/// The value after each tag that takes one, the other tags, and the arguments without a tag.
fn arguments<'a>(node: &'a Node, valued: &[&str], plain: &[&str]) -> Read<Arguments<'a>> {
    let (mut values, mut tags, mut rest) = (Vec::new(), Vec::new(), Vec::new());
    let mut args = node.args.iter();
    while let Some(arg) = args.next() {
        match arg {
            Arg::Tag(t) if valued.contains(&t.as_str()) => {
                let value = args
                    .next()
                    .ok_or_else(|| "the script is not readable".to_owned())?;
                values.push((t.as_str(), value));
            }
            Arg::Tag(t) if plain.contains(&t.as_str()) => tags.push(t.as_str()),
            Arg::Tag(t) => {
                return Err(format!("\"{} :{t}\" has no counterpart here", node.word));
            }
            other => rest.push(other),
        }
    }
    Ok((values, tags, rest))
}

/// Conditions that all have to hold, or one of which is enough.
struct Conditions {
    all: bool,
    list: Vec<Value>,
}

fn conditions(test: &Node) -> Read<Conditions> {
    match test.word.as_str() {
        "true" => Ok(Conditions {
            all: true,
            list: Vec::new(),
        }),
        "allof" | "anyof" => {
            let all = test.word == "allof";
            if let [only] = test.tests.as_slice() {
                return conditions(only);
            }
            let mut list = Vec::new();
            for inner in &test.tests {
                let group = conditions(inner)?;
                if group.list.is_empty() || (group.list.len() > 1 && group.all != all) {
                    return Err("tests grouped inside one another have no counterpart here".into());
                }
                list.extend(group.list);
            }
            Ok(Conditions { all, list })
        }
        "header" | "body" => {
            let (values, tags, rest) = arguments(
                test,
                &["comparator"],
                match test.word.as_str() {
                    "body" => &["contains", "is", "matches", "text"],
                    _ => &["contains", "is", "matches"],
                },
            )?;
            let casemap = Arg::Texts(vec!["i;ascii-casemap".to_owned()]);
            if values.iter().any(|(_, v)| **v != casemap) {
                return Err(
                    "a test that tells capital from small letters has no counterpart here"
                        .to_owned(),
                );
            }
            let comparator = tags.into_iter().find(|t| *t != "text").unwrap_or("is");
            let body = [String::new()];
            let (headers, keys) = match rest.as_slice() {
                [Arg::Texts(h), Arg::Texts(k)] if test.word == "header" => (h.as_slice(), k),
                [Arg::Texts(k)] if test.word == "body" => (body.as_slice(), k),
                _ => return Err("the script is not readable".to_owned()),
            };
            let list = headers
                .iter()
                .flat_map(|h| keys.iter().map(move |k| (h.to_ascii_lowercase(), k)))
                .map(|(header, key)| match header.as_str() {
                    "" => json!({ "field": "body", "comparator": comparator, "value": key }),
                    "from" | "to" | "subject" => {
                        json!({ "field": header, "comparator": comparator, "value": key })
                    }
                    _ => json!({ "field": "header", "headerName": header,
                                 "comparator": comparator, "value": key }),
                })
                .collect();
            Ok(Conditions { all: false, list })
        }
        "size" => match test.args.as_slice() {
            [Arg::Tag(op), Arg::Number(n)] if op == "over" || op == "under" => Ok(Conditions {
                all: true,
                list: vec![json!({ "field": "size", "comparator": op, "value": n.to_string() })],
            }),
            _ => Err("the script is not readable".to_owned()),
        },
        other => Err(format!("the test \"{other}\" has no counterpart here")),
    }
}

/// A folder without the `INBOX` namespace and the `/` other panels' Dovecot may use.
fn folder(name: &str) -> String {
    let name = name.replace('/', ".");
    match name.get(..6) {
        Some(prefix) if prefix.eq_ignore_ascii_case("INBOX.") => name[6..].to_owned(),
        _ => name,
    }
}

/// The actions of a block. `last` says that no later command of the script can still act on the
/// message: only then is a copy the same as the delivery to the inbox added here.
fn actions(block: &[Node], last: bool) -> Read<Vec<Value>> {
    let mut out = Vec::new();
    let (mut copies, mut delivers, mut stops) = (false, false, false);
    for a in block {
        if stops {
            break;
        }
        let (_, tags, rest) = match a.word.as_str() {
            "fileinto" => arguments(a, &[], &["copy", "create"])?,
            "redirect" => arguments(a, &[], &["copy"])?,
            _ => arguments(a, &[], &[])?,
        };
        let text = || match rest.as_slice() {
            [Arg::Texts(t)] if t.len() == 1 => Ok(t[0].as_str()),
            _ => Err("the script is not readable".to_owned()),
        };
        let copy = tags.contains(&"copy");
        copies |= copy;
        delivers |= !copy && !matches!(a.word.as_str(), "addflag" | "setflag" | "stop");
        out.push(match a.word.as_str() {
            "fileinto" if text()?.eq_ignore_ascii_case("INBOX") => json!({ "type": "keep" }),
            "fileinto" => json!({ "type": "fileinto", "target": folder(text()?) }),
            "redirect" => json!({ "type": "redirect", "target": text()? }),
            "reject" | "ereject" => json!({ "type": "reject", "target": text()?.trim() }),
            "keep" => json!({ "type": "keep" }),
            "discard" => json!({ "type": "discard" }),
            "addflag" | "setflag" if text()?.eq_ignore_ascii_case("\\Seen") => {
                json!({ "type": "mark-read" })
            }
            "stop" => {
                stops = true;
                continue;
            }
            other => return Err(format!("the action \"{other}\" has no counterpart here")),
        });
    }
    if copies && !delivers {
        if !stops && !last {
            return Err("a copy that later filters act on has no counterpart here".to_owned());
        }
        out.push(json!({ "type": "keep" }));
    }
    if stops && !out.is_empty() {
        out.push(json!({ "type": "stop" }));
    }
    Ok(out)
}

fn vacation(node: &Node) -> Read<Vacation> {
    let (values, tags, rest) = arguments(
        node,
        &["days", "seconds", "subject", "from", "addresses", "handle"],
        &["mime"],
    )?;
    let [Arg::Texts(body)] = rest.as_slice() else {
        return Err("the script is not readable".to_owned());
    };
    let body = body.concat();
    let (body, html) = match tags.is_empty() {
        true => (body, false),
        false => one_text(&body)
            .ok_or_else(|| "\"vacation :mime\" has no counterpart here".to_owned())?,
    };
    let mut out = Vacation {
        subject: String::new(),
        body,
        html,
        // A script that names no interval answers each sender once in seven days.
        interval_hours: Some(7 * 24),
    };
    for (tag, value) in values {
        match (tag, value) {
            ("subject", Arg::Texts(t)) => out.subject = t.concat(),
            ("days", Arg::Number(n)) => {
                out.interval_hours = i64::try_from(n.saturating_mul(24)).ok();
            }
            ("seconds", Arg::Number(n)) => {
                out.interval_hours = i64::try_from(n.div_ceil(3600)).ok();
            }
            _ => {}
        }
    }
    Ok(out)
}

/// The text of a MIME message that is one readable text, and whether it is HTML.
fn one_text(message: &str) -> Option<(String, bool)> {
    let message = message.replace("\r\n", "\n");
    let (head, body) = message.split_once("\n\n")?;
    let mut html = false;
    for line in head.lines() {
        let (name, value) = line.split_once(':')?;
        let value = value.trim().to_ascii_lowercase();
        let value = value.split(';').next().unwrap_or_default().trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "content-type" => html = value == "text/html",
            "content-transfer-encoding" if !matches!(value, "7bit" | "8bit" | "binary") => {
                return None;
            }
            _ => continue,
        }
        if !matches!(
            value,
            "text/html" | "text/plain" | "7bit" | "8bit" | "binary"
        ) {
            return None;
        }
    }
    Some((body.to_owned(), html))
}

/// The rule's name in the comment before it, as webmail writes it (`rule:[Name]`).
fn name_of(node: &Node, number: usize) -> String {
    let text = node.comment.as_deref().unwrap_or_default().trim();
    let name = text
        .strip_prefix("rule:[")
        .map_or(text, |n| n.strip_suffix(']').unwrap_or(n));
    let name: String = name
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}'))
        .take(128)
        .collect();
    match name.trim() {
        "" => format!("Filter {number}"),
        name => name.to_owned(),
    }
}

/// A rule as Email Filters saves it; None for one that does nothing.
fn rule(name: &str, on: bool, tests: Conditions, actions: Vec<Value>) -> Option<Entry> {
    let idle = actions
        .iter()
        .all(|a| a["type"] == "keep" || a["type"] == "stop");
    if actions.is_empty() || (tests.list.is_empty() && idle) {
        return None;
    }
    Some(Entry::Rule(json!({
        "name": name, "enabled": on, "matchAll": tests.all || tests.list.len() == 1,
        "conditions": tests.list, "actions": actions,
    })))
}

/// What one command stands for: an autoresponder, an `if` with its `elsif` and `else`, or the
/// actions in a row that no test guards. `last` says that no command follows.
fn entries(group: &[Node], name: &str, active: bool, last: bool) -> Read<Vec<Entry>> {
    let always = || Conditions {
        all: true,
        list: Vec::new(),
    };
    let first = &group[0];
    if first.word == "vacation" {
        return Ok(vec![Entry::Vacation(vacation(first)?)]);
    }
    if first.word != "if" {
        return Ok(rule(name, active, always(), actions(group, last)?)
            .into_iter()
            .collect());
    }
    let mut out = Vec::new();
    for (i, branch) in group.iter().enumerate() {
        let (on, test) = match branch.tests.first() {
            Some(t) if t.word == OFF => (false, t.tests.first()),
            other => (true, other),
        };
        if let ([only], [reply]) = (group, branch.block.as_slice())
            && reply.word == "vacation"
            && on
            && only.tests.iter().all(|t| t.word == "true")
        {
            return Ok(vec![Entry::Vacation(vacation(reply)?)]);
        }
        let tests = match (branch.word.as_str(), test) {
            ("else", _) => always(),
            (_, Some(t)) => conditions(t)?,
            _ => return Err("the script is not readable".to_owned()),
        };
        let final_branch = i + 1 == group.len();
        // Without a stop, a later branch saved as a rule of its own could act as well.
        if !final_branch && !branch.block.iter().any(|a| a.word == "stop") {
            return Err("a filter with an \"else\" part has no counterpart here".to_owned());
        }
        let actions = actions(&branch.block, last && final_branch)?;
        out.extend(rule(name, on && active, tests, actions));
    }
    Ok(out)
}

/// The rules and the autoresponder of `script` in the order it runs them, or why it cannot be
/// read at all. `active` is false for a script the mailbox keeps and does not run.
pub fn read_sieve_script(script: &str, active: bool) -> Read<Vec<Entry>> {
    let script = script.replace("if false # ", &format!("if {OFF} "));
    let mut parser = Parser {
        tokens: tokens(&script)?.into_iter().peekable(),
    };
    let mut nodes = parser.commands(0)?;
    let computed = |a: &Arg| matches!(a, Arg::Texts(t) if t.iter().any(|t| t == "variables" || t == "encoded-character"));
    if nodes
        .iter()
        .any(|n| n.word == "require" && n.args.iter().any(computed))
    {
        return Err("a script that computes its values has no counterpart here".to_owned());
    }
    nodes.retain(|n| n.word != "require");
    let mut out = Vec::new();
    let mut rest = nodes.as_slice();
    while let Some(first) = rest.first() {
        let more = rest[1..]
            .iter()
            .take_while(|n| match first.word.as_str() {
                "if" => matches!(n.word.as_str(), "elsif" | "else"),
                "vacation" => false,
                _ => !matches!(n.word.as_str(), "if" | "vacation"),
            })
            .count();
        let (group, left) = rest.split_at(1 + more);
        rest = left;
        let name = name_of(first, out.len() + 1);
        match entries(group, &name, active, rest.is_empty()) {
            Ok(found) => out.extend(found),
            Err(reason) => out.push(Entry::Refused { name, reason }),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(script: &str) -> Vec<Entry> {
        read_sieve_script(script, true).unwrap()
    }

    fn rules(script: &str) -> Vec<Value> {
        read(script)
            .into_iter()
            .map(|e| match e {
                Entry::Rule(r) => r,
                other => panic!("{other:?}"),
            })
            .collect()
    }

    fn refusal(script: &str) -> String {
        match read(script).as_slice() {
            [Entry::Refused { reason, .. }] => reason.clone(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_webmail_script_becomes_the_rules_it_runs_in_its_order() {
        let got = rules(
            "require [\"fileinto\",\"copy\",\"imap4flags\"];\r\n\
             # rule:[Work]\r\n\
             if anyof (header :contains \"subject\" [\"[lab]\",\"inv\\\"oice\"], header :is \"X-Team\" \"a\")\r\n\
             {\r\n\taddflag \"\\\\Seen\";\r\n\tfileinto \"INBOX.Work/Old\";\r\n\tstop;\r\n}\r\n\
             # rule:[Off]\r\n\
             if false # allof (header :matches \"from\" \"*@b.test\")\r\n{\r\n\tdiscard;\r\n}\r\n\
             # rule:[Copy]\r\n\
             if size :over 2M { redirect :copy \"b@b.test\"; }",
        );
        assert_eq!(
            got,
            [
                json!({ "name": "Work", "enabled": true, "matchAll": false, "conditions": [
                    { "field": "subject", "comparator": "contains", "value": "[lab]" },
                    { "field": "subject", "comparator": "contains", "value": "inv\"oice" },
                    { "field": "header", "headerName": "x-team", "comparator": "is", "value": "a" },
                ], "actions": [
                    { "type": "mark-read" }, { "type": "fileinto", "target": "Work.Old" }, { "type": "stop" },
                ] }),
                json!({ "name": "Off", "enabled": false, "matchAll": true, "conditions": [
                    { "field": "from", "comparator": "matches", "value": "*@b.test" },
                ], "actions": [{ "type": "discard" }] }),
                json!({ "name": "Copy", "enabled": true, "matchAll": true, "conditions": [
                    { "field": "size", "comparator": "over", "value": "2097152" },
                ], "actions": [{ "type": "redirect", "target": "b@b.test" }, { "type": "keep" }] }),
            ]
        );
        // Every rule read is one the renderer here accepts.
        for rule in &got {
            let filter = crate::mail_sieve::mail_filter_of(rule).unwrap();
            crate::mail_sieve::render_sieve_script(&[filter], None, false).unwrap();
        }
    }

    #[test]
    fn a_vacation_is_the_autoresponder() {
        let expected = |hours, body: &str| {
            [Entry::Vacation(Vacation {
                subject: "Out".into(),
                body: body.into(),
                html: body.starts_with('<'),
                interval_hours: hours,
            })]
        };
        assert_eq!(
            read(
                "require [\"vacation\"];\nvacation :days 2 :subject \"Out\" :addresses [\"a@a.test\"] \"Away.\";"
            ),
            expected(Some(48), "Away.")
        );
        assert_eq!(
            read("if true { vacation :subject \"Out\" text:\nHi\n..dot\n.\n; }"),
            expected(Some(168), "Hi\n.dot\n")
        );
        let mime = |head: &str| {
            read(&format!(
                "vacation :days 1 :subject \"Out\" :mime text:\n{head}\n\n<p>Away</p>\n.\n;"
            ))
        };
        assert_eq!(
            mime("Content-Type: text/html; charset=utf-8"),
            expected(Some(24), "<p>Away</p>\n")
        );
        for other in [
            "Content-Type: multipart/alternative; boundary=\"b\"",
            "Content-Type: text/html\nContent-Transfer-Encoding: base64",
        ] {
            assert!(
                matches!(&mime(other)[0], Entry::Refused { reason, .. } if reason.contains(":mime"))
            );
        }
    }

    #[test]
    fn what_has_no_exact_counterpart_is_refused_with_the_reason() {
        for (script, reason) in [
            (
                "if not header :contains \"subject\" \"x\" { discard; }",
                "\"not\"",
            ),
            ("if header :regex \"subject\" \"x\" { discard; }", ":regex"),
            (
                "if header :comparator \"i;octet\" :is \"subject\" \"x\" { discard; }",
                "capital",
            ),
            (
                "if allof (header :is \"to\" [\"a\",\"b\"], size :over 1) { discard; }",
                "grouped",
            ),
            (
                "if header :is \"to\" \"a\" { fileinto \"A\"; } else { fileinto \"B\"; }",
                "\"else\"",
            ),
            (
                "if header :is \"to\" \"a\" { vacation \"x\"; }",
                "\"vacation\"",
            ),
            ("if size :over 1 { pipe \"/bin/x\"; }", "\"pipe\""),
        ] {
            assert!(refusal(script).contains(reason), "{script}");
        }
        // A copy that a later rule could still move is not the delivery an added keep makes.
        let two =
            read("if size :over 1 { redirect :copy \"b@b.test\"; } if size :over 9 { discard; }");
        assert!(matches!(&two[0], Entry::Refused { reason, .. } if reason.contains("copy")));
        assert!(matches!(&two[1], Entry::Rule(_)));
        let deep = "if not ".to_owned() + &"not ".repeat(5000) + "true { stop; }";
        for script in [
            "if size :over 1 {",
            "\"open",
            "require [\"variables\"];",
            &deep,
        ] {
            assert!(read_sieve_script(script, true).is_err(), "{script:.40}");
        }
    }

    #[test]
    fn a_chain_of_filters_that_stop_and_an_idle_script_keep_their_meaning() {
        let got =
            rules("if header :is \"to\" \"a\" { fileinto \"A\"; stop; } else { fileinto \"B\"; }");
        assert_eq!(got.len(), 2);
        assert_eq!(got[1]["conditions"], json!([]));
        assert!(read("keep;").is_empty());
        assert_eq!(rules("discard;")[0]["name"], "Filter 1");
        let kept = read_sieve_script("discard;", false).unwrap();
        assert!(matches!(&kept[0], Entry::Rule(r) if r["enabled"] == false));
    }
}
