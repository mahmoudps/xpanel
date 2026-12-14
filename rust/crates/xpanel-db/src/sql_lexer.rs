use crate::errors::fail_validation;
use regex::Regex;
use std::sync::LazyLock;
use xpanel_core::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentKind {
    Code,
    Comment,
    String,
    Ident,
    Dollar,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub kind: SegmentKind,
    pub text: String,
}

static DOLLAR_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\$([A-Za-z_][A-Za-z0-9_]*)?\$").unwrap());
static CREATE_TRIGGER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\s*CREATE\s+(?:TEMP(?:ORARY)?\s+)?TRIGGER\b").unwrap());
static TRIGGER_KEYWORD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(BEGIN|CASE|END)\b").unwrap());

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn block_comment_end(sql: &str, start: usize) -> Result<usize> {
    let bytes = sql.as_bytes();
    let mut depth = 1usize;
    let mut i = start + 2;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"/*") {
            depth += 1;
            i += 2;
        } else if bytes[i..].starts_with(b"*/") {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return Ok(i);
            }
        } else {
            i += 1;
        }
    }
    Err(fail_validation(format!(
        "unterminated block comment at offset {start}"
    )))
}

fn quoted_end(sql: &str, start: usize, quote: u8, backslash_escapes: bool) -> Result<usize> {
    let bytes = sql.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() {
        let c = bytes[i];
        if backslash_escapes && c == b'\\' {
            i += 2;
        } else if c == quote {
            if i + 1 < bytes.len() && bytes[i + 1] == quote {
                i += 2;
            } else {
                return Ok(i + 1);
            }
        } else {
            i += 1;
        }
    }
    let what = if quote == b'\'' {
        "string literal"
    } else {
        "quoted identifier"
    };
    Err(fail_validation(format!(
        "unterminated {what} at offset {start}"
    )))
}

fn is_escape_string(sql: &str, quote_at: usize) -> bool {
    if quote_at == 0 {
        return false;
    }
    let bytes = sql.as_bytes();
    let prev = bytes[quote_at - 1];
    if prev != b'e' && prev != b'E' {
        return false;
    }
    if quote_at < 2 {
        return true;
    }
    !is_ident_char(bytes[quote_at - 2])
}

/// Splits SQL text into segments; errors on unterminated quotes or comments.
pub fn lex_sql(sql: &str) -> Result<Vec<Segment>> {
    let bytes = sql.as_bytes();
    let mut out = Vec::new();
    let mut code_start: Option<usize> = None;

    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        if bytes[i..].starts_with(b"--") {
            if let Some(start) = code_start.take() {
                out.push(Segment {
                    kind: SegmentKind::Code,
                    text: sql[start..i].to_string(),
                });
            }
            let end = bytes[i..]
                .iter()
                .position(|&b| b == b'\n')
                .map(|p| i + p)
                .unwrap_or(bytes.len());
            out.push(Segment {
                kind: SegmentKind::Comment,
                text: sql[i..end].to_string(),
            });
            i = end;
        } else if bytes[i..].starts_with(b"/*") {
            if let Some(start) = code_start.take() {
                out.push(Segment {
                    kind: SegmentKind::Code,
                    text: sql[start..i].to_string(),
                });
            }
            let end = block_comment_end(sql, i)?;
            out.push(Segment {
                kind: SegmentKind::Comment,
                text: sql[i..end].to_string(),
            });
            i = end;
        } else if c == b'\'' {
            if let Some(start) = code_start.take() {
                out.push(Segment {
                    kind: SegmentKind::Code,
                    text: sql[start..i].to_string(),
                });
            }
            let end = quoted_end(sql, i, b'\'', is_escape_string(sql, i))?;
            out.push(Segment {
                kind: SegmentKind::String,
                text: sql[i..end].to_string(),
            });
            i = end;
        } else if c == b'"' {
            if let Some(start) = code_start.take() {
                out.push(Segment {
                    kind: SegmentKind::Code,
                    text: sql[start..i].to_string(),
                });
            }
            let end = quoted_end(sql, i, b'"', false)?;
            out.push(Segment {
                kind: SegmentKind::Ident,
                text: sql[i..end].to_string(),
            });
            i = end;
        } else if c == b'$' && (i == 0 || !is_ident_char(bytes[i - 1])) {
            let slice_end = (i + 66).min(bytes.len());
            // Find valid UTF-8 boundary if needed
            let mut end_idx = slice_end;
            while end_idx > i && !sql.is_char_boundary(end_idx) {
                end_idx -= 1;
            }
            if let Some(m) = DOLLAR_TAG_RE.find(&sql[i..end_idx]) {
                let tag = m.as_str();
                if let Some(rel_end) = sql[i + tag.len()..].find(tag) {
                    if let Some(start) = code_start.take() {
                        out.push(Segment {
                            kind: SegmentKind::Code,
                            text: sql[start..i].to_string(),
                        });
                    }
                    let end = i + tag.len() + rel_end + tag.len();
                    out.push(Segment {
                        kind: SegmentKind::Dollar,
                        text: sql[i..end].to_string(),
                    });
                    i = end;
                } else {
                    return Err(fail_validation(format!(
                        "unterminated dollar-quoted string at offset {i}"
                    )));
                }
            } else {
                if code_start.is_none() {
                    code_start = Some(i);
                }
                i += 1;
            }
        } else {
            if code_start.is_none() {
                code_start = Some(i);
            }
            // Advance by UTF-8 char length
            let ch_len = sql[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            i += ch_len;
        }
    }

    if let Some(start) = code_start {
        out.push(Segment {
            kind: SegmentKind::Code,
            text: sql[start..].to_string(),
        });
    }
    Ok(out)
}

/// SQL text with comments replaced by a space; literals and bodies are kept.
pub fn strip_comments(sql: &str) -> Result<String> {
    let segments = lex_sql(sql)?;
    let mut out = String::with_capacity(sql.len());
    for seg in segments {
        if seg.kind == SegmentKind::Comment {
            out.push(' ');
        } else {
            out.push_str(&seg.text);
        }
    }
    Ok(out)
}

fn trigger_block_depth(code_fragments: &[String]) -> usize {
    let joined = code_fragments.join(" ");
    let mut depth = 0usize;
    for m in TRIGGER_KEYWORD_RE.find_iter(&joined) {
        let word = m.as_str().to_ascii_uppercase();
        if word == "BEGIN" || word == "CASE" {
            depth += 1;
        } else if word == "END" && depth > 0 {
            depth -= 1;
        }
    }
    depth
}

/// Top-level statements (split on ';' outside literals and trigger bodies), comments removed, trimmed, non-empty.
pub fn split_statements(sql: &str) -> Result<Vec<String>> {
    let segments = lex_sql(sql)?;
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut code_parts: Vec<String> = Vec::new();

    for seg in segments {
        match seg.kind {
            SegmentKind::Comment => {
                current.push(' ');
            }
            SegmentKind::String | SegmentKind::Ident | SegmentKind::Dollar => {
                current.push_str(&seg.text);
            }
            SegmentKind::Code => {
                let mut parts = seg.text.split(';');
                if let Some(first) = parts.next() {
                    current.push_str(first);
                    code_parts.push(first.to_string());
                }
                for part in parts {
                    if CREATE_TRIGGER_RE.is_match(&current) && trigger_block_depth(&code_parts) > 0
                    {
                        current.push(';');
                        current.push_str(part);
                        code_parts.push(part.to_string());
                    } else {
                        statements.push(current);
                        current = part.to_string();
                        code_parts = vec![part.to_string()];
                    }
                }
            }
        }
    }
    statements.push(current);
    Ok(statements
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect())
}
