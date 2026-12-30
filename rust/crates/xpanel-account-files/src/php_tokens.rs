//! Splits a PHP file into tokens, as far as a scan needs them: where code starts and ends, and
//! which words, variables and strings it holds. It never fails: a file PHP would refuse gives the
//! tokens up to its end.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Text outside PHP that is not only blank.
    Html,
    Open,
    Close,
    Comment,
    Text,
    Word,
    Variable,
    Sign(u8),
}

#[derive(Debug, Clone, Copy)]
pub struct Token {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
}

fn find(source: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    let rest = source.get(from..)?;
    let at = rest.windows(needle.len()).position(|w| w == needle)?;
    Some(from + at)
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

fn word_end(source: &[u8], from: usize) -> usize {
    let word = source[from..].iter().take_while(|b| is_word(**b)).count();
    from + word
}

/// The next opening tag and its length; `<?xml` is a document, not a program.
fn next_open(source: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut at = from;
    while let Some(found) = find(source, at, b"<?") {
        let rest = &source[found + 2..];
        if rest.len() >= 3 && rest[..3].eq_ignore_ascii_case(b"php") {
            return Some((found, 5));
        }
        if rest.first() == Some(&b'=') {
            return Some((found, 3));
        }
        if rest.first().is_some_and(u8::is_ascii_whitespace) {
            return Some((found, 2));
        }
        at = found + 2;
    }
    None
}

fn quoted_end(source: &[u8], from: usize, quote: u8) -> usize {
    let mut at = from + 1;
    while at < source.len() {
        match source[at] {
            b'\\' => at += 2,
            b if b == quote => return at + 1,
            _ => at += 1,
        }
    }
    source.len()
}

/// The end of a `<<<` text: the line that starts with its label. `lines_end` is the end of the
/// last whole line of the file.
fn heredoc_end(source: &[u8], from: usize, lines_end: usize) -> Option<usize> {
    let mut at = from + 3;
    while matches!(source.get(at), Some(b' ' | b'\t' | b'\'' | b'"')) {
        at += 1;
    }
    let label = &source[at..word_end(source, at)];
    if label.is_empty() || at >= lines_end {
        return None;
    }
    let mut line = find(source, at, b"\n")? + 1;
    loop {
        let indent = source[line..]
            .iter()
            .take_while(|b| matches!(b, b' ' | b'\t'))
            .count();
        let start = line + indent;
        if source[start..].starts_with(label) && word_end(source, start) == start + label.len() {
            return Some(start + label.len());
        }
        match find(source, line, b"\n") {
            Some(next) => line = next + 1,
            None => return Some(source.len()),
        }
    }
}

/// As many tokens as are read of one file: the helper has 64 MB for everything.
const MOST: usize = 600_000;

pub fn tokens(source: &[u8]) -> Vec<Token> {
    let mut out = Vec::new();
    let mut at = 0;
    let lines_end = source
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(0, |n| n + 1);
    while at < source.len() && out.len() < MOST {
        let (open, length) = next_open(source, at).unwrap_or((source.len(), 0));
        if source[at..open].iter().any(|b| !b.is_ascii_whitespace()) {
            out.push(Token {
                kind: Kind::Html,
                start: at,
                end: open,
            });
        }
        if length == 0 {
            break;
        }
        out.push(Token {
            kind: Kind::Open,
            start: open,
            end: open + length,
        });
        at = code(source, open + length, lines_end, &mut out);
    }
    out
}

/// Reads code up to its closing tag, and returns where the text after it starts.
fn code(source: &[u8], mut at: usize, lines_end: usize, out: &mut Vec<Token>) -> usize {
    while at < source.len() && out.len() < MOST {
        let rest = &source[at..];
        let b = rest[0];
        if b.is_ascii_whitespace() {
            at += 1;
            continue;
        }
        if rest.starts_with(b"?>") {
            out.push(Token {
                kind: Kind::Close,
                start: at,
                end: at + 2,
            });
            return at + 2;
        }
        let attribute = rest.starts_with(b"#[");
        let (kind, end) = if rest.starts_with(b"/*") {
            let end = find(source, at + 2, b"*/").map_or(source.len(), |e| e + 2);
            (Kind::Comment, end)
        } else if rest.starts_with(b"//") || (b == b'#' && !attribute) {
            // A closing tag ends such a comment too.
            let line = find(source, at, b"\n").unwrap_or(source.len());
            let tag = find(&source[..line], at, b"?>").unwrap_or(line);
            (Kind::Comment, tag)
        } else if b == b'\'' || b == b'"' {
            (Kind::Text, quoted_end(source, at, b))
        } else if let Some(end) = rest
            .starts_with(b"<<<")
            .then(|| heredoc_end(source, at, lines_end))
            .flatten()
        {
            (Kind::Text, end)
        } else if b == b'$' && rest.get(1).is_some_and(|b| is_word(*b)) {
            (Kind::Variable, word_end(source, at + 1))
        } else if is_word(b) {
            (Kind::Word, word_end(source, at))
        } else {
            (Kind::Sign(b), at + 1)
        };
        out.push(Token {
            kind,
            start: at,
            end,
        });
        at = end;
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(source: &str) -> Vec<(Kind, &str)> {
        let tokens = tokens(source.as_bytes());
        let text = |t: &Token| (t.kind, &source[t.start..t.end]);
        tokens.iter().map(text).collect()
    }

    #[test]
    fn code_is_told_from_text_comments_and_strings() {
        let got = shown("<b>\n<?php // one ?>\n<?= $a /* b */ . 'it\\'s' ?>");
        assert_eq!(
            got,
            [
                (Kind::Html, "<b>\n"),
                (Kind::Open, "<?php"),
                (Kind::Comment, "// one "),
                (Kind::Close, "?>"),
                (Kind::Open, "<?="),
                (Kind::Variable, "$a"),
                (Kind::Comment, "/* b */"),
                (Kind::Sign(b'.'), "."),
                (Kind::Text, "'it\\'s'"),
                (Kind::Close, "?>"),
            ]
        );
        assert_eq!(shown("<?xml version='1.0'?>").len(), 1);
    }

    #[test]
    fn a_long_text_ends_at_its_own_label_and_a_broken_file_ends() {
        let got = shown("<?php $a = <<<'END'\n ENDING\n  END;\n#[Pure]\nf");
        assert_eq!(got[3], (Kind::Text, "<<<'END'\n ENDING\n  END"));
        assert_eq!(got[4].1, ";");
        assert_eq!(got.last(), Some(&(Kind::Word, "f")));
        for broken in ["<?php 'a", "<?php \"\\", "<?php /*", "<?php <<<A\nb", "<?"] {
            let _ = shown(broken);
        }
    }
}
