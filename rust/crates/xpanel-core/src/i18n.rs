//! Bilingual (`en` / `ar`) i18n runtime, GNU gettext PO parser/validator,
//! and ICU MessageFormat parser & formatter with CLDR plural rules and ASCII-digit enforcement.

use crate::display::normalize_ascii_digits;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock, RwLock};

pub const CONTEXT_SEPARATOR: char = '\u{0004}';
pub const MAX_CATALOG_BYTES: usize = 4 * 1024 * 1024;
const REPORTED_PROBLEMS: usize = 20;

const EMBEDDED_BACKEND_AR_JSON: &str = include_str!("backend_ar.json");
/// Arabic for messages the server builds from values: each key is the English text with a
/// `{name}` where a value goes, as the code's `format!` writes it.
const EMBEDDED_BACKEND_AR_PATTERNS_JSON: &str = include_str!("backend_ar_patterns.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LocaleDirection {
    Ltr,
    Rtl,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Locale {
    #[default]
    En,
    Ar,
}

impl Locale {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Ar => "ar",
        }
    }

    pub const fn dir(self) -> LocaleDirection {
        match self {
            Self::En => LocaleDirection::Ltr,
            Self::Ar => LocaleDirection::Rtl,
        }
    }

    pub const fn info(self) -> &'static LocaleInfo {
        match self {
            Self::En => &LOCALES[0],
            Self::Ar => &LOCALES[1],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocaleInfo {
    pub tag: &'static str,
    pub name: &'static str,
    pub native_name: &'static str,
    pub dir: LocaleDirection,
    pub script: &'static str,
}

pub const LOCALES: [LocaleInfo; 2] = [
    LocaleInfo {
        tag: "en",
        name: "English",
        native_name: "English",
        dir: LocaleDirection::Ltr,
        script: "Latn",
    },
    LocaleInfo {
        tag: "ar",
        name: "Arabic",
        native_name: "العربية",
        dir: LocaleDirection::Rtl,
        script: "Arab",
    },
];

pub const SOURCE_LOCALE: Locale = Locale::En;

/// RFC 4647 section 3.4 lookup: longest supported prefix of a language range.
pub fn lookup_locale(range: &str) -> Option<Locale> {
    let mut candidate = range.trim().to_ascii_lowercase();
    while !candidate.is_empty() {
        match candidate.as_str() {
            "en" => return Some(Locale::En),
            "ar" => return Some(Locale::Ar),
            _ => {}
        }
        let cut = candidate.rfind('-')?;
        candidate.truncate(cut);
        // A trailing singleton (such as "x" or "u") never stands alone.
        let bytes = candidate.as_bytes();
        if bytes.len() >= 2
            && bytes[bytes.len() - 2] == b'-'
            && bytes[bytes.len() - 1].is_ascii_alphanumeric()
        {
            candidate.truncate(bytes.len() - 2);
        }
    }
    None
}

/// Parses an `Accept-Language` header into ranges ordered by descending quality (RFC 9110 §12.5.4).
pub fn parse_accept_language(header: Option<&str>) -> Vec<String> {
    let Some(raw) = header else {
        return Vec::new();
    };
    #[derive(Clone)]
    struct Item {
        range: String,
        quality: f64,
        index: usize,
    }
    let mut items: Vec<Item> = raw
        .split(',')
        .enumerate()
        .filter_map(|(index, part)| {
            let mut segments = part.trim().split(';');
            let range = segments.next().unwrap_or("").trim().to_string();
            if range.is_empty() || range == "*" {
                return None;
            }
            let mut quality = 1.0f64;
            for param in segments {
                let p = param.trim();
                if let Some(q) = p.strip_prefix("q=").or_else(|| p.strip_prefix("Q=")) {
                    quality = q.parse::<f64>().unwrap_or(0.0);
                    if !quality.is_finite() {
                        quality = 0.0;
                    }
                    break;
                }
            }
            if quality <= 0.0 {
                return None;
            }
            Some(Item {
                range,
                quality,
                index,
            })
        })
        .collect();

    items.sort_by(|a, b| {
        b.quality
            .partial_cmp(&a.quality)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.index.cmp(&b.index))
    });
    items.into_iter().map(|i| i.range).collect()
}

pub fn negotiate_locale(requested: Option<&str>, accept_language: Option<&str>) -> Locale {
    if let Some(req) = requested
        && let Some(matched) = lookup_locale(req)
    {
        return matched;
    }
    for range in parse_accept_language(accept_language) {
        if let Some(matched) = lookup_locale(&range) {
            return matched;
        }
    }
    SOURCE_LOCALE
}

pub fn catalog_key(id: &str, context: Option<&str>) -> String {
    match context {
        Some(ctx) if !ctx.is_empty() => format!("{ctx}{CONTEXT_SEPARATOR}{id}"),
        _ => id.to_string(),
    }
}

pub fn msgctxt(context: &str, message: &str) -> String {
    catalog_key(message, Some(context))
}

pub fn source_message(message: &str) -> &str {
    match message.find(CONTEXT_SEPARATOR) {
        Some(idx) => &message[idx + CONTEXT_SEPARATOR.len_utf8()..],
        None => message,
    }
}

/// Marks an English message that is stored or sent as data and translated where it is served.
/// Each marked message carries its Arabic in `backend_ar.json`; a test of each crate that marks
/// messages holds it to that.
pub const fn msgid(message: &'static str) -> &'static str {
    message
}

/// A message kept for a later reader: its English source (the msgid) and its values, rendered in
/// the reader's language when it is served.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredMessage {
    pub id: String,
    #[serde(default)]
    pub values: serde_json::Map<String, serde_json::Value>,
}

impl StoredMessage {
    /// `values` is a JSON object of strings and numbers.
    pub fn new(id: &'static str, values: serde_json::Value) -> Self {
        Self {
            id: id.to_owned(),
            values: match values {
                serde_json::Value::Object(map) => map,
                _ => serde_json::Map::new(),
            },
        }
    }

    pub fn render(&self, locale: Locale) -> String {
        let values = self
            .values
            .iter()
            .map(|(name, value)| {
                let value = match value {
                    serde_json::Value::Number(n) => n
                        .as_i64()
                        .map(MessageValue::Int)
                        .unwrap_or_else(|| MessageValue::Float(n.as_f64().unwrap_or(0.0))),
                    serde_json::Value::String(s) => MessageValue::Str(s.clone()),
                    other => MessageValue::Str(other.to_string()),
                };
                (name.clone(), value)
            })
            .collect();
        translator(locale).t_with(&self.id, &values)
    }

    /// The text values (names, versions, paths) a reader sees left to right in any language.
    pub fn technical_values(&self) -> Vec<String> {
        self.values
            .values()
            .filter_map(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    }
}

// ---- PO Catalog Parser & Formatter ----------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoEntry {
    pub context: Option<String>,
    pub id: String,
    pub translation: String,
    pub comments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoCatalog {
    pub header: BTreeMap<String, String>,
    pub entries: Vec<PoEntry>,
}

fn po_unescape(value: &str, line: usize) -> Result<String, String> {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let next = chars
            .next()
            .ok_or_else(|| format!("Trailing backslash in PO on line {line}"))?;
        match next {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            other => return Err(format!("Invalid PO escape \\{other} on line {line}")),
        }
    }
    Ok(out)
}

fn po_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

pub fn parse_po(text: &str) -> Result<PoCatalog, String> {
    #[derive(Clone, Copy)]
    enum Field {
        Context,
        Id,
        Translation,
    }

    let keyword_re = Regex::new(r#"^(msgctxt|msgid|msgstr|msgid_plural|msgstr\[\d+\])\s+"(.*)"$"#)
        .expect("valid po keyword regex");
    let cont_re = Regex::new(r#"^"(.*)"$"#).expect("valid po cont regex");

    let mut entries = Vec::new();
    let mut header = BTreeMap::new();
    let mut comments: Vec<String> = Vec::new();
    let mut context: Option<String> = None;
    let mut id: Option<String> = None;
    let mut translation: Option<String> = None;
    let mut field: Option<Field> = None;
    let mut keys = BTreeSet::new();

    let flush = |line: usize,
                 comments: &mut Vec<String>,
                 context: &mut Option<String>,
                 id: &mut Option<String>,
                 translation: &mut Option<String>,
                 field: &mut Option<Field>,
                 header: &mut BTreeMap<String, String>,
                 entries: &mut Vec<PoEntry>,
                 keys: &mut BTreeSet<String>|
     -> Result<(), String> {
        let Some(entry_id) = id.take() else {
            if context.is_some() {
                return Err(format!("PO msgctxt without msgid before line {line}"));
            }
            return Ok(());
        };
        let entry_translation = translation
            .take()
            .ok_or_else(|| format!("PO msgid without msgstr before line {line}"))?;
        let entry_context = context.take();
        let entry_comments = std::mem::take(comments);
        *field = None;

        if entry_id.is_empty() && entry_context.is_none() {
            header.clear();
            for row in entry_translation.split('\n').filter(|r| !r.is_empty()) {
                if let Some(colon) = row.find(':') {
                    header.insert(
                        row[..colon].trim().to_string(),
                        row[colon + 1..].trim().to_string(),
                    );
                }
            }
        } else {
            let key = catalog_key(&entry_id, entry_context.as_deref());
            if !keys.insert(key.clone()) {
                return Err(format!("Duplicate PO message before line {line}: {key}"));
            }
            entries.push(PoEntry {
                context: entry_context,
                id: entry_id,
                translation: entry_translation,
                comments: entry_comments,
            });
        }
        Ok(())
    };

    let lines: Vec<&str> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    for (idx, raw) in lines.iter().enumerate() {
        let number = idx + 1;
        let line = raw.trim();
        if line.is_empty() {
            flush(
                number,
                &mut comments,
                &mut context,
                &mut id,
                &mut translation,
                &mut field,
                &mut header,
                &mut entries,
                &mut keys,
            )?;
            continue;
        }
        if line.starts_with('#') {
            if id.is_some() {
                flush(
                    number,
                    &mut comments,
                    &mut context,
                    &mut id,
                    &mut translation,
                    &mut field,
                    &mut header,
                    &mut entries,
                    &mut keys,
                )?;
            }
            comments.push(line.to_string());
            continue;
        }
        if let Some(caps) = keyword_re.captures(line) {
            let name = &caps[1];
            let value = &caps[2];
            if name != "msgctxt" && name != "msgid" && name != "msgstr" {
                return Err(format!(
                    "PO {name} on line {number} is not supported; write plurals as ICU messages"
                ));
            }
            if name != "msgstr" && id.is_some() {
                flush(
                    number,
                    &mut comments,
                    &mut context,
                    &mut id,
                    &mut translation,
                    &mut field,
                    &mut header,
                    &mut entries,
                    &mut keys,
                )?;
            }
            let decoded = po_unescape(value, number)?;
            match name {
                "msgctxt" => {
                    field = Some(Field::Context);
                    context = Some(decoded);
                }
                "msgid" => {
                    field = Some(Field::Id);
                    id = Some(decoded);
                }
                "msgstr" => {
                    field = Some(Field::Translation);
                    translation = Some(decoded);
                }
                _ => {}
            }
            continue;
        }
        if let Some(caps) = cont_re.captures(line)
            && let Some(active_field) = field
        {
            let decoded = po_unescape(&caps[1], number)?;
            match active_field {
                Field::Context => {
                    let s = context.get_or_insert_with(String::new);
                    s.push_str(&decoded);
                }
                Field::Id => {
                    let s = id.get_or_insert_with(String::new);
                    s.push_str(&decoded);
                }
                Field::Translation => {
                    let s = translation.get_or_insert_with(String::new);
                    s.push_str(&decoded);
                }
            }
            continue;
        }
        return Err(format!("Invalid PO line {number}: {raw}"));
    }

    flush(
        lines.len() + 1,
        &mut comments,
        &mut context,
        &mut id,
        &mut translation,
        &mut field,
        &mut header,
        &mut entries,
        &mut keys,
    )?;

    Ok(PoCatalog { header, entries })
}

pub fn format_po(catalog: &PoCatalog) -> String {
    let mut blocks = Vec::with_capacity(catalog.entries.len() + 1);
    let mut head = vec!["msgid \"\"".to_string(), "msgstr \"\"".to_string()];
    for (name, value) in &catalog.header {
        head.push(format!("\"{}\"", po_escape(&format!("{name}: {value}\n"))));
    }
    blocks.push(head.join("\n"));

    for entry in &catalog.entries {
        let mut lines = Vec::new();
        for c in &entry.comments {
            lines.push(c.clone());
        }
        if let Some(ctx) = &entry.context {
            lines.push(format!("msgctxt \"{}\"", po_escape(ctx)));
        }
        lines.push(format!("msgid \"{}\"", po_escape(&entry.id)));
        lines.push(format!("msgstr \"{}\"", po_escape(&entry.translation)));
        blocks.push(lines.join("\n"));
    }

    let mut out = blocks.join("\n\n");
    out.push('\n');
    out
}

pub fn catalog_from_entries(entries: &[PoEntry]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for entry in entries {
        if !entry.translation.is_empty() {
            map.insert(
                catalog_key(&entry.id, entry.context.as_deref()),
                entry.translation.clone(),
            );
        }
    }
    map
}

// ---- ICU MessageFormat Subset ---------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum MessageNode {
    Text(String),
    Arg(String),
    Pound,
    Plural {
        name: String,
        offset: i64,
        options: BTreeMap<String, Vec<MessageNode>>,
    },
    Select {
        name: String,
        options: BTreeMap<String, Vec<MessageNode>>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum MessageValue {
    Str(String),
    Int(i64),
    Float(f64),
}

impl MessageValue {
    pub fn as_display_string(&self) -> String {
        match self {
            Self::Str(s) => s.clone(),
            Self::Int(n) => n.to_string(),
            Self::Float(f) => {
                if !f.is_finite() {
                    "0".to_string()
                } else if f.fract() == 0.0 && *f >= i64::MIN as f64 && *f <= i64::MAX as f64 {
                    format!("{}", *f as i64)
                } else {
                    format!("{f}")
                }
            }
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(n) => Some(*n as f64),
            Self::Float(f) => f.is_finite().then_some(*f),
            Self::Str(s) => s.trim().parse::<f64>().ok().filter(|v| v.is_finite()),
        }
    }
}

impl From<&str> for MessageValue {
    fn from(value: &str) -> Self {
        Self::Str(value.to_string())
    }
}

impl From<String> for MessageValue {
    fn from(value: String) -> Self {
        Self::Str(value)
    }
}

impl From<i64> for MessageValue {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<usize> for MessageValue {
    fn from(value: usize) -> Self {
        Self::Int(value as i64)
    }
}

impl From<u64> for MessageValue {
    fn from(value: u64) -> Self {
        Self::Int(value as i64)
    }
}

impl From<f64> for MessageValue {
    fn from(value: f64) -> Self {
        Self::Float(value)
    }
}

struct MessageParser<'a> {
    chars: Vec<char>,
    index: usize,
    source: &'a str,
}

impl<'a> MessageParser<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            chars: source.chars().collect(),
            index: 0,
            source,
        }
    }

    fn err(&self, reason: &str) -> String {
        format!(
            "Invalid message at {}: {reason} in \"{}\"",
            self.index, self.source
        )
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.index).copied()
    }

    fn skip_space(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_whitespace() {
                self.index += 1;
            } else {
                break;
            }
        }
    }

    fn expect(&mut self, ch: char) -> Result<(), String> {
        self.skip_space();
        if self.peek() != Some(ch) {
            return Err(self.err(&format!("expected {ch}")));
        }
        self.index += 1;
        Ok(())
    }

    fn word(&mut self) -> Result<String, String> {
        self.skip_space();
        let start = self.index;
        while let Some(c) = self.peek() {
            if c.is_whitespace() || c == ',' || c == '{' || c == '}' {
                break;
            }
            self.index += 1;
        }
        if self.index == start {
            return Err(self.err("expected a name"));
        }
        Ok(self.chars[start..self.index].iter().collect())
    }

    fn quoted(&mut self, in_plural: bool) -> String {
        let next = self.chars.get(self.index + 1).copied();
        if next == Some('\'') {
            self.index += 2;
            return "'".to_string();
        }
        if next != Some('{') && next != Some('}') && !(in_plural && next == Some('#')) {
            self.index += 1;
            return "'".to_string();
        }
        let mut value = String::new();
        self.index += 1;
        while self.index < self.chars.len() {
            let c = self.chars[self.index];
            if c == '\'' {
                if self.chars.get(self.index + 1).copied() == Some('\'') {
                    value.push('\'');
                    self.index += 2;
                    continue;
                }
                self.index += 1;
                return value;
            }
            value.push(c);
            self.index += 1;
        }
        value
    }

    fn nodes(&mut self, nested: bool, in_plural: bool) -> Result<Vec<MessageNode>, String> {
        let mut out = Vec::new();
        let mut text = String::new();
        while self.index < self.chars.len() {
            let c = self.chars[self.index];
            if c == '}' {
                if !nested {
                    return Err(self.err("unbalanced }"));
                }
                break;
            }
            if c == '{' {
                if !text.is_empty() {
                    out.push(MessageNode::Text(std::mem::take(&mut text)));
                }
                out.push(self.argument()?);
                continue;
            }
            if c == '#' && in_plural {
                if !text.is_empty() {
                    out.push(MessageNode::Text(std::mem::take(&mut text)));
                }
                out.push(MessageNode::Pound);
                self.index += 1;
                continue;
            }
            if c == '\'' {
                text.push_str(&self.quoted(in_plural));
                continue;
            }
            text.push(c);
            self.index += 1;
        }
        if !text.is_empty() {
            out.push(MessageNode::Text(text));
        }
        Ok(out)
    }

    fn argument(&mut self) -> Result<MessageNode, String> {
        self.expect('{')?;
        let name = self.word()?;
        self.skip_space();
        if self.peek() == Some('}') {
            self.index += 1;
            return Ok(MessageNode::Arg(name));
        }
        self.expect(',')?;
        let kind = self.word()?;
        if kind != "plural" && kind != "select" {
            return Err(self.err(&format!("unsupported type {kind}")));
        }
        self.expect(',')?;
        let mut offset = 0i64;
        let mut options = BTreeMap::new();
        loop {
            self.skip_space();
            let Some(c) = self.peek() else {
                return Err(self.err("unterminated argument"));
            };
            if c == '}' {
                self.index += 1;
                break;
            }
            let key = self.word()?;
            if kind == "plural"
                && let Some(raw_off) = key.strip_prefix("offset:")
            {
                offset = raw_off
                    .parse::<i64>()
                    .map_err(|_| self.err("invalid plural offset"))?;
                continue;
            }
            self.expect('{')?;
            let branch = self.nodes(true, kind == "plural")?;
            self.expect('}')?;
            options.insert(key, branch);
        }
        if !options.contains_key("other") {
            return Err(self.err(&format!("{kind} needs an other option")));
        }
        if kind == "plural" {
            Ok(MessageNode::Plural {
                name,
                offset,
                options,
            })
        } else {
            Ok(MessageNode::Select { name, options })
        }
    }
}

pub fn parse_message(source: &str) -> Result<Vec<MessageNode>, String> {
    let mut parser = MessageParser::new(source);
    let result = parser.nodes(false, false)?;
    if parser.index < parser.chars.len() {
        return Err(parser.err("unexpected }"));
    }
    Ok(result)
}

fn cldr_plural_category(locale: Locale, value: f64) -> &'static str {
    let abs = value.abs();
    if abs.fract() != 0.0 || !abs.is_finite() {
        return "other";
    }
    let n = abs as u64;
    match locale {
        Locale::En => {
            if n == 1 && value >= 0.0 {
                "one"
            } else {
                "other"
            }
        }
        Locale::Ar => {
            if value < 0.0 {
                return "other";
            }
            match n {
                0 => "zero",
                1 => "one",
                2 => "two",
                _ => {
                    let mod100 = n % 100;
                    if (3..=10).contains(&mod100) {
                        "few"
                    } else if (11..=99).contains(&mod100) {
                        "many"
                    } else {
                        "other"
                    }
                }
            }
        }
    }
}

fn format_count(count: f64) -> String {
    if !count.is_finite() {
        return "0".to_string();
    }
    let normalized = if count == 0.0 { 0.0 } else { count };
    if normalized.fract() == 0.0 && normalized >= i64::MIN as f64 && normalized <= i64::MAX as f64 {
        format!("{}", normalized as i64)
    } else {
        format!("{normalized}")
    }
}

fn render_nodes(
    nodes: &[MessageNode],
    locale: Locale,
    values: &BTreeMap<String, MessageValue>,
    count: Option<f64>,
) -> String {
    let mut out = String::new();
    for node in nodes {
        match node {
            MessageNode::Text(t) => out.push_str(t),
            MessageNode::Pound => match count {
                Some(c) => out.push_str(&format_count(c)),
                None => out.push('#'),
            },
            MessageNode::Arg(name) => match values.get(name) {
                Some(v) => out.push_str(&v.as_display_string()),
                None => {
                    out.push('{');
                    out.push_str(name);
                    out.push('}');
                }
            },
            MessageNode::Select { name, options } => {
                let key = values
                    .get(name)
                    .map(MessageValue::as_display_string)
                    .unwrap_or_else(|| "other".to_string());
                let branch = options
                    .get(&key)
                    .or_else(|| options.get("other"))
                    .expect("other branch guaranteed");
                out.push_str(&render_nodes(branch, locale, values, count));
            }
            MessageNode::Plural {
                name,
                offset,
                options,
            } => {
                let Some(raw) = values.get(name).and_then(MessageValue::as_f64) else {
                    let branch = options.get("other").expect("other branch guaranteed");
                    out.push_str(&render_nodes(branch, locale, values, count));
                    continue;
                };
                let exact_key =
                    if raw.fract() == 0.0 && raw >= i64::MIN as f64 && raw <= i64::MAX as f64 {
                        format!("={}", raw as i64)
                    } else {
                        format!("={raw}")
                    };
                let adjusted = raw - (*offset as f64);
                let cat = cldr_plural_category(locale, adjusted);
                let branch = options
                    .get(&exact_key)
                    .or_else(|| options.get(cat))
                    .or_else(|| options.get("other"))
                    .expect("other branch guaranteed");
                out.push_str(&render_nodes(branch, locale, values, Some(adjusted)));
            }
        }
    }
    out
}

pub fn format_message(
    source: &str,
    locale: Locale,
    values: &BTreeMap<String, MessageValue>,
) -> Result<String, String> {
    if !source.contains('{') && !source.contains('}') && !source.contains('\'') {
        return Ok(source.to_string());
    }
    let tree = parse_message(source)?;
    Ok(render_nodes(&tree, locale, values, None))
}

pub fn message_arguments(source: &str) -> Result<BTreeSet<String>, String> {
    fn walk(nodes: &[MessageNode], names: &mut BTreeSet<String>) {
        for node in nodes {
            match node {
                MessageNode::Arg(name) => {
                    names.insert(name.clone());
                }
                MessageNode::Plural { name, options, .. }
                | MessageNode::Select { name, options } => {
                    names.insert(name.clone());
                    for branch in options.values() {
                        walk(branch, names);
                    }
                }
                MessageNode::Text(_) | MessageNode::Pound => {}
            }
        }
    }
    let tree = parse_message(source)?;
    let mut names = BTreeSet::new();
    walk(&tree, &mut names);
    Ok(names)
}

// ---- Embedded Backend Catalog & Translator --------------------------------------------------

fn embedded_ar_catalog() -> &'static BTreeMap<String, String> {
    static CATALOG: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(EMBEDDED_BACKEND_AR_JSON)
            .expect("embedded backend_ar.json must be valid JSON")
    })
}

/// A path, an address or a schedule as an Arabic sentence can hold it. One that begins with a letter
/// and ends with a letter or a digit keeps its order there; of any other the sentence would move the
/// ends, such as the first `/` of a path, so it is isolated.
fn left_to_right(value: &str) -> String {
    let ordered = value.starts_with(char::is_alphabetic) && value.ends_with(char::is_alphanumeric);
    let arabic = |c: char| c.is_alphabetic() && !c.is_ascii();
    if ordered
        || value.chars().all(char::is_alphanumeric)
        || value
            .chars()
            .find(|c| c.is_alphabetic())
            .is_some_and(arabic)
    {
        return value.to_owned();
    }
    format!("\u{2066}{value}\u{2069}")
}

/// A message the server builds from values, as a pattern to match an English text against.
struct MessagePattern {
    english: String,
    /// The pattern's own words: before its first value, between two values, and after the last one.
    words: Vec<String>,
    names: Vec<String>,
    arabic: String,
    /// The pattern's own words; the longest wins when several match, after those whose first value
    /// is a name and not the start of another sentence.
    literal_len: usize,
}

impl MessagePattern {
    /// The values `text` was built with, each as short as the words around it allow. Plain search:
    /// a regex for each shipped pattern made the first Arabic reader wait for all of them.
    fn values<'t>(&self, text: &'t str) -> Option<Vec<&'t str>> {
        let (first, rest) = self.words.split_first()?;
        let (last, between) = rest.split_last()?;
        let mut left = text.strip_prefix(first.as_str())?;
        let mut values = Vec::with_capacity(self.names.len());
        for words in between {
            let one = left.chars().next()?.len_utf8();
            let end = one + left[one..].find(words.as_str())?;
            values.push(&left[..end]);
            left = &left[end + words.len()..];
        }
        values.push(left.strip_suffix(last.as_str()).filter(|v| !v.is_empty())?);
        Some(values)
    }
}

static PLACEHOLDER: OnceLock<Regex> = OnceLock::new();

fn placeholder_re() -> &'static Regex {
    PLACEHOLDER.get_or_init(|| {
        Regex::new(r"\{([A-Za-z_][A-Za-z0-9_]*)\}").expect("valid placeholder regex")
    })
}

fn embedded_ar_patterns() -> &'static [MessagePattern] {
    static PATTERNS: OnceLock<Vec<MessagePattern>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        let shipped: BTreeMap<String, String> =
            serde_json::from_str(EMBEDDED_BACKEND_AR_PATTERNS_JSON)
                .expect("embedded backend_ar_patterns.json must be valid JSON");
        shipped
            .into_iter()
            .map(|(english, arabic)| {
                let words: Vec<String> = placeholder_re()
                    .split(&english)
                    .map(str::to_owned)
                    .collect();
                MessagePattern {
                    names: placeholder_re()
                        .captures_iter(&english)
                        .map(|c| c[1].to_owned())
                        .collect(),
                    literal_len: words.iter().map(|w| w.chars().count()).sum(),
                    words,
                    english,
                    arabic,
                }
            })
            .collect()
    })
}

/// The messages `source` marks with `msgid("…")` or `StoredMessage::new("…"` that have no shipped
/// Arabic translation.
pub fn untranslated_marked_messages(source: &str) -> Vec<String> {
    static MARKED: OnceLock<Regex> = OnceLock::new();
    let re = MARKED.get_or_init(|| {
        Regex::new(r#"(?:\bmsgid|StoredMessage::new)\(\s*"((?:[^"\\]|\\.)*)""#)
            .expect("valid marked message regex")
    });
    re.captures_iter(source)
        .map(|c| c[1].to_owned())
        .filter(|id| !embedded_ar_catalog().contains_key(id))
        .collect()
}

/// The error constructors whose English message reaches a reader. The API puts that message in the
/// reader's language where it answers, so each one carries its Arabic in `backend_ar.json`.
const ERROR_CONSTRUCTORS: &str = "xpanel_err|xpanel_err_detail|unchanged|unavailable|invalid|\
    validation|validation_err|refused|refuse|fail|fail_validation|fail_precondition|fail_conflict|\
    precondition|precondition_failed|not_found|conflict|bad|err|host_gated|with_reason|field_error|\
    unverified|rejected|in_use|bootstrap_refused|with_detail|forbidden|already_exists";

/// The start of an import review warning up to its message: `.warn(code, `,
/// `.warn_once(key, code, ` or `.note(tag, code, `, the code a lowercase literal such as
/// `"grant-dropped"`; or the function that builds one, named `…_notice`.
const WARNING_CALL: &str = r#"(?:\.(?:warn|warn_once|note)\([^;]*?"[a-z][a-z0-9-]*"\s*,\s*|\bfn [a-z_]+_notice\([^{]*\{[^;]*?)"#;

/// A Rust string literal's text: its escapes resolved and its line continuations joined.
fn rust_literal_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('0') => out.push('\0'),
            Some('\n') => {
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
            }
            Some('u') => {
                let hex: String = chars.by_ref().skip(1).take_while(|c| *c != '}').collect();
                if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(ch);
                }
            }
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// The English error and review warning messages of `source` (outside its tests) that have no
/// shipped Arabic: the literal message of each error constructor or warning that reads as words,
/// not a code or a template.
pub fn untranslated_error_messages(source: &str) -> Vec<String> {
    static ERRORS: OnceLock<Regex> = OnceLock::new();
    static WARNINGS: OnceLock<Regex> = OnceLock::new();
    let re = ERRORS.get_or_init(|| {
        Regex::new(&format!(
            r#"(?s)(?:(?:\b(?:{})|XpanelError::new|ApiError::[a-z_]+)\(\s*(?:[A-Za-z_][A-Za-z0-9_:]*\s*,\s*)?|\b(?:e|err)\.message\s*=\s*|\bsummary:\s*)"((?:[^"\\]|\\.)*)""#,
            ERROR_CONSTRUCTORS
        ))
        .expect("valid error message regex")
    });
    // The message is the literal the path argument follows.
    let warnings = WARNINGS.get_or_init(|| {
        Regex::new(&format!(
            r#"(?s){WARNING_CALL}"((?:[^"\\]|\\.)*)"\s*,\s*(?:None|Some)\b"#
        ))
        .expect("valid warning message regex")
    });
    let code = source
        .find("#[cfg(test)]")
        .map_or(source, |at| &source[..at]);
    re.captures_iter(code)
        .chain(warnings.captures_iter(code))
        .map(|c| rust_literal_text(&c[1]))
        .filter(|m| {
            m.contains(' ')
                && m.chars().any(|c| c.is_ascii_lowercase())
                // A brace makes it an ICU message or text a catalog cannot hold.
                && !m.contains(['{', '}'])
                && m.chars().count() >= 6
        })
        .filter(|m| !embedded_ar_catalog().contains_key(m))
        .collect()
}

/// The patterns of the messages `source` builds with `format!` in an error constructor or a
/// review warning (outside its tests) that have no shipped Arabic, written as the pattern catalog
/// keys them: `{name}` for a named value, `{v1}`, `{v2}`… for positional ones.
pub fn untranslated_error_patterns(source: &str) -> Vec<String> {
    static FORMATS: OnceLock<Regex> = OnceLock::new();
    static WARNINGS: OnceLock<Regex> = OnceLock::new();
    let re = FORMATS.get_or_init(|| {
        Regex::new(&format!(
            r#"(?s)(?:(?:\b(?:{})|XpanelError::new|ApiError::[a-z_]+)\(\s*(?:[A-Za-z_][A-Za-z0-9_:]*\s*,\s*)?&?|\b(?:e|err)\.message\s*=\s*|\bsummary:\s*)format!\(\s*"((?:[^"\\]|\\.)*)""#,
            ERROR_CONSTRUCTORS
        ))
        .expect("valid format message regex")
    });
    let warnings = WARNINGS.get_or_init(|| {
        Regex::new(&format!(
            r#"(?s){WARNING_CALL}&?format!\(\s*"((?:[^"\\]|\\.)*)""#
        ))
        .expect("valid warning format regex")
    });
    // A constructor whose argument is an `if` or a `match` builds its message in each branch.
    static CONSTRUCTORS: OnceLock<Regex> = OnceLock::new();
    static BRANCH: OnceLock<Regex> = OnceLock::new();
    let constructors = CONSTRUCTORS.get_or_init(|| {
        Regex::new(&format!(
            r"\b(?:(?:{ERROR_CONSTRUCTORS})|XpanelError::new|ApiError::[a-z_]+)\("
        ))
        .expect("valid constructor regex")
    });
    let branch = BRANCH.get_or_init(|| {
        Regex::new(r#"(?s)(?:\{|=>)\s*format!\(\s*"((?:[^"\\]|\\.)*)""#)
            .expect("valid branch regex")
    });
    let code = source
        .find("#[cfg(test)]")
        .map_or(source, |at| &source[..at]);
    let chosen = constructors
        .find_iter(code)
        .flat_map(|call| branch.captures_iter(call_arguments(&code[call.end()..])));
    re.captures_iter(code)
        .chain(warnings.captures_iter(code))
        .chain(chosen)
        .map(|c| rust_literal_text(&c[1]))
        // Escaped braces are not read as patterns.
        .filter(|raw| !raw.contains("{{") && !raw.contains("}}"))
        .map(|raw| pattern_key(&raw))
        .filter(|key| lacks_arabic(key))
        .collect()
}

/// The arguments of a call: `code` after its opening parenthesis up to the closing one.
fn call_arguments(code: &str) -> &str {
    static TOKEN: OnceLock<Regex> = OnceLock::new();
    let token = TOKEN.get_or_init(|| {
        Regex::new(r#"(?s)"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)'|[()]"#).expect("valid token regex")
    });
    let mut open = 1;
    for found in token.find_iter(code) {
        match found.as_str() {
            "(" => open += 1,
            ")" => open -= 1,
            _ => {}
        }
        if open == 0 {
            return &code[..found.start()];
        }
    }
    code
}

/// The transfer report's notes in `source` (outside its tests) that have no shipped Arabic: the
/// text after the code of a `"code: text"` literal, and the reason of an `Err("…")` a note repeats.
pub fn untranslated_notes(source: &str) -> Vec<String> {
    static NOTES: OnceLock<Regex> = OnceLock::new();
    let re = NOTES.get_or_init(|| {
        Regex::new(
            r#"(?s)(?:"[a-z][a-z0-9]*(?:-[a-z0-9]+)+: |\bErr\(\s*(?:format!\(\s*)?"(?:[a-z][a-z0-9]*(?:-[a-z0-9]+)+: )?)((?:[^"\\]|\\.)*)""#,
        )
        .expect("valid note regex")
    });
    let code = source
        .find("#[cfg(test)]")
        .map_or(source, |at| &source[..at]);
    re.captures_iter(code)
        .map(|c| pattern_key(&rust_literal_text(&c[1])))
        .filter(|key| lacks_arabic(key))
        .collect()
}

/// A `format!` template as the pattern catalog keys it: `{name}` for a named value, `{v1}`,
/// `{v2}`… for positional ones.
fn pattern_key(raw: &str) -> String {
    static ARGUMENT: OnceLock<Regex> = OnceLock::new();
    let argument = ARGUMENT.get_or_init(|| {
        Regex::new(r"\{([A-Za-z_][A-Za-z0-9_]*|\d*)(?::[^}]*)?\}").expect("valid argument regex")
    });
    let mut positional = 0;
    argument
        .replace_all(raw, |c: &regex::Captures| {
            let name = &c[1];
            if name.is_empty() || name.chars().all(|ch| ch.is_ascii_digit()) {
                positional += 1;
                format!("{{v{positional}}}")
            } else {
                format!("{{{name}}}")
            }
        })
        .into_owned()
}

/// Whether a message or pattern reads as words and neither catalog has Arabic for it. The names of
/// a pattern's values are the code's own: a shipped pattern answers its words whatever they are.
fn lacks_arabic(key: &str) -> bool {
    static WORD: OnceLock<Regex> = OnceLock::new();
    let word = WORD.get_or_init(|| Regex::new(r"[a-z]{2,}").expect("valid word regex"));
    static SHAPES: OnceLock<BTreeSet<String>> = OnceLock::new();
    let shape = |text: &str| placeholder_re().replace_all(text, "{}").into_owned();
    let shapes = SHAPES.get_or_init(|| {
        embedded_ar_patterns()
            .iter()
            .map(|p| shape(&p.english))
            .collect()
    });
    key.contains(' ')
        && word.is_match(&placeholder_re().replace_all(key, ""))
        && !embedded_ar_catalog().contains_key(key)
        && !shapes.contains(&shape(key))
}

/// The shipped backend messages as a catalog of `locale`: Arabic carries its translations, the
/// source locale repeats each message.
pub fn shipped_catalog(locale: Locale) -> PoCatalog {
    let entries = embedded_ar_catalog()
        .iter()
        .map(|(key, ar)| {
            let (context, id) = match key.split_once(CONTEXT_SEPARATOR) {
                Some((ctx, id)) => (Some(ctx.to_owned()), id.to_owned()),
                None => (None, key.clone()),
            };
            let translation = match locale {
                Locale::Ar => ar.clone(),
                Locale::En => id.clone(),
            };
            PoEntry {
                context,
                id,
                translation,
                comments: Vec::new(),
            }
        })
        .collect();
    let header = BTreeMap::from([
        (
            "Content-Type".to_owned(),
            "text/plain; charset=UTF-8".to_owned(),
        ),
        ("Language".to_owned(), locale.as_str().to_owned()),
    ]);
    PoCatalog { header, entries }
}

pub struct Translator<'a> {
    locale: Locale,
    catalog: Option<&'a BTreeMap<String, String>>,
    owned_catalog: Option<BTreeMap<String, String>>,
    installed: Option<Arc<BTreeMap<String, String>>>,
}

/// Catalogs an administrator uploaded, installed by the process that serves them; `translator`
/// looks there before the shipped messages.
static INSTALLED: RwLock<BTreeMap<&'static str, Arc<BTreeMap<String, String>>>> =
    RwLock::new(BTreeMap::new());

/// Installs (or, with `None`, removes) the uploaded catalog of `locale` in this process.
pub fn install_catalog(locale: Locale, catalog: Option<BTreeMap<String, String>>) {
    let mut installed = INSTALLED.write().unwrap_or_else(|e| e.into_inner());
    match catalog {
        Some(c) => installed.insert(locale.as_str(), Arc::new(c)),
        None => installed.remove(locale.as_str()),
    };
}

impl<'a> Translator<'a> {
    pub fn embedded(locale: Locale) -> Self {
        match locale {
            Locale::En => Self {
                locale,
                catalog: None,
                owned_catalog: None,
                installed: None,
            },
            Locale::Ar => Self {
                locale,
                catalog: Some(embedded_ar_catalog()),
                owned_catalog: None,
                installed: None,
            },
        }
    }

    pub fn locale(&self) -> Locale {
        self.locale
    }

    fn lookup(&self, key: &str) -> Option<&str> {
        if let Some(found) = self.installed.as_ref().and_then(|c| c.get(key)) {
            return Some(found);
        }
        if let Some(cat) = self.catalog {
            return cat.get(key).map(String::as_str);
        }
        if let Some(cat) = &self.owned_catalog {
            return cat.get(key).map(String::as_str);
        }
        None
    }

    /// The message in this translator's language, or `None` when the catalog has no entry for it;
    /// text such as a user's own words then stays exactly as written.
    pub fn translation(&self, message: &str) -> Option<String> {
        if let Some(found) = self.lookup(message) {
            let empty = BTreeMap::new();
            return Some(normalize_ascii_digits(
                &format_message(found, self.locale, &empty).unwrap_or_else(|_| found.to_owned()),
            ));
        }
        (self.locale == Locale::Ar)
            .then(|| self.pattern_translation(message))
            .flatten()
    }

    /// A message built from values, in Arabic: the values matched in the English text are put
    /// into the Arabic one, each translated itself when it is a message of the catalog.
    fn pattern_translation(&self, message: &str) -> Option<String> {
        let (found, pattern) = embedded_ar_patterns()
            .iter()
            .filter_map(|p| Some((p.values(message)?, p)))
            .max_by_key(|(found, p)| {
                let swallows = p.english.starts_with('{')
                    && (found[0].contains(": ") || found[0].contains("; "));
                (!swallows, p.literal_len)
            })?;
        let mut values = BTreeMap::new();
        for (name, value) in pattern.names.iter().zip(found) {
            values
                .entry(name.as_str())
                .or_insert_with(|| self.value_translation(value));
        }
        let filled = placeholder_re().replace_all(&pattern.arabic, |c: &regex::Captures| {
            values
                .get(&c[1])
                .cloned()
                .unwrap_or_else(|| c[0].to_owned())
        });
        Some(normalize_ascii_digits(&filled))
    }

    /// A value inside a message: a reason of its own, or several joined with `; `.
    fn value_translation(&self, value: &str) -> String {
        value
            .contains("; ")
            .then(|| {
                let parts: Option<Vec<_>> =
                    value.split("; ").map(|v| self.translation(v)).collect();
                parts.map(|p| p.join("؛ "))
            })
            .flatten()
            .or_else(|| self.translation(value))
            .unwrap_or_else(|| left_to_right(value))
    }

    pub fn t(&self, message: &str) -> String {
        let empty = BTreeMap::new();
        self.t_with(message, &empty)
    }

    pub fn t_with(&self, message: &str, values: &BTreeMap<String, MessageValue>) -> String {
        let translation = self.lookup(message);
        let source = translation.unwrap_or_else(|| source_message(message));
        let rendered =
            format_message(source, self.locale, values).unwrap_or_else(|_| source.to_string());
        normalize_ascii_digits(&rendered)
    }
}

pub fn translator(locale: Locale) -> Translator<'static> {
    Translator {
        installed: INSTALLED
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(locale.as_str())
            .cloned(),
        ..Translator::embedded(locale)
    }
}

// ---- Catalog Upload Validation --------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogProblem {
    pub field: String,
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub msgid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub msgctxt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogValidation {
    pub entries: Vec<PoEntry>,
    pub problems: Vec<CatalogProblem>,
    pub problem_count: usize,
}

fn has_non_ascii_digits(s: &str) -> bool {
    s.chars().any(|ch| {
        let code = ch as u32;
        (0x0660..=0x0669).contains(&code)
            || (0x06f0..=0x06f9).contains(&code)
            || (!ch.is_ascii_digit()
                && ch.is_numeric()
                && ch.is_alphanumeric()
                && matches!(
                    code,
                    0x07c0..=0x07c9 | 0x0966..=0x096f | 0x09e6..=0x09ef | 0x0a66..=0x0a6f
                ))
    })
}

fn entry_lines(text: &str, expected_count: usize) -> Option<Vec<usize>> {
    let lines: Vec<&str> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let mut out = Vec::new();
    for (idx, raw) in lines.iter().enumerate() {
        let line = raw.trim();
        if !line.starts_with("msgid ") && !line.starts_with("msgid\t") {
            continue;
        }
        let previous = idx
            .checked_sub(1)
            .and_then(|i| lines.get(i))
            .map(|s| s.trim())
            .unwrap_or("");
        let next = lines.get(idx + 1).map(|s| s.trim()).unwrap_or("");
        if line == "msgid \"\""
            && (next.starts_with("msgstr ") || next.starts_with("msgstr\t"))
            && !previous.starts_with("msgctxt")
            && !previous.starts_with('"')
        {
            continue;
        }
        out.push(idx + 1);
    }
    if out.len() == expected_count {
        Some(out)
    } else {
        None
    }
}

/// Checks an uploaded PO catalog for the locale `tag` (a built-in locale or a saved copy) against
/// the shipped messages: every msgid must be known and keep its placeholders.
pub fn validate_locale_catalog(tag: &str, text: &str, shipped: &PoCatalog) -> CatalogValidation {
    let refuse = |field: &str, code: &str, line: Option<usize>| CatalogValidation {
        entries: Vec::new(),
        problems: vec![CatalogProblem {
            field: field.to_string(),
            code: code.to_string(),
            line,
            msgid: None,
            msgctxt: None,
        }],
        problem_count: 1,
    };

    if tag == SOURCE_LOCALE.as_str() {
        return refuse("catalog", "source_locale", None);
    }
    if text.len() > MAX_CATALOG_BYTES {
        return refuse("catalog", "too_large", None);
    }
    if text.contains('\u{FFFD}') {
        return refuse("catalog", "encoding", None);
    }
    let catalog = match parse_po(text) {
        Ok(c) => c,
        Err(msg) => {
            let line = msg
                .split("line ")
                .nth(1)
                .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
                .and_then(|n| n.parse::<usize>().ok());
            return refuse("catalog", "syntax", line);
        }
    };
    if let Some(content_type) = catalog.header.get("Content-Type")
        && let Some(pos) = content_type.to_ascii_lowercase().find("charset=")
    {
        let charset = content_type[pos + 8..]
            .split([';', ' ', '\t'])
            .next()
            .unwrap_or("");
        if !charset.eq_ignore_ascii_case("utf-8") {
            return refuse("catalog", "encoding", None);
        }
    }
    if catalog.header.get("Language").map(String::as_str) != Some(tag) {
        return refuse("Language", "language_mismatch", None);
    }
    if catalog.entries.is_empty() {
        return refuse("catalog", "empty", None);
    }

    let known: BTreeSet<String> = shipped
        .entries
        .iter()
        .map(|e| catalog_key(&e.id, e.context.as_deref()))
        .collect();
    let lines = entry_lines(text, catalog.entries.len());
    let mut problems = Vec::new();
    let mut problem_count = 0usize;

    for (idx, entry) in catalog.entries.iter().enumerate() {
        let mut push_problem = |code: &str| {
            let current = problem_count;
            problem_count += 1;
            if current < REPORTED_PROBLEMS {
                problems.push(CatalogProblem {
                    field: "msgstr".to_string(),
                    code: code.to_string(),
                    line: lines.as_ref().and_then(|ls| ls.get(idx).copied()),
                    msgid: Some(entry.id.chars().take(200).collect()),
                    msgctxt: entry
                        .context
                        .as_ref()
                        .map(|c| c.chars().take(200).collect()),
                });
            }
        };

        let key = catalog_key(&entry.id, entry.context.as_deref());
        if !known.contains(&key) {
            push_problem("unknown_message");
            continue;
        }
        if entry.translation.is_empty() {
            continue;
        }
        match (
            message_arguments(&entry.id),
            message_arguments(&entry.translation),
        ) {
            (Ok(src), Ok(dst)) => {
                if src != dst {
                    push_problem("placeholder_mismatch");
                    continue;
                }
            }
            _ => {
                push_problem("invalid_message");
                continue;
            }
        }
        if has_non_ascii_digits(&entry.translation) {
            push_problem("non_ascii_digits");
        }
    }

    CatalogValidation {
        entries: if problem_count == 0 {
            catalog.entries
        } else {
            Vec::new()
        },
        problems,
        problem_count,
    }
}

#[cfg(test)]
mod error_message_tests {
    use super::*;

    #[test]
    fn every_error_message_a_reader_can_see_has_arabic() {
        fn sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    sources(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        // Every crate behind the API; the command-line client prints its own usage text.
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut files = Vec::new();
        for entry in std::fs::read_dir(&crates).unwrap().flatten() {
            if entry.file_name() != "xpanel-cli" && entry.path().join("src").is_dir() {
                sources(&entry.path().join("src"), &mut files);
            }
        }
        let mut missing: Vec<String> = files
            .iter()
            .flat_map(|f| untranslated_error_messages(&std::fs::read_to_string(f).unwrap()))
            .collect();
        missing.sort();
        missing.dedup();
        assert!(
            missing.is_empty(),
            "{} error messages have no Arabic; add them to backend_ar.json: {:#?}",
            missing.len(),
            &missing[..missing.len().min(40)]
        );
    }

    #[test]
    fn an_error_message_is_read_from_its_literal() {
        let source = "fn f() -> Result<()> {\n    Err(xpanel_err(ErrorCode::Validation, \"a \\\"quoted\\\" name \\\n        is invalid\"))\n}\n#[cfg(test)]\nfn t() { xpanel_err(C, \"only in a test\"); }";
        assert_eq!(
            untranslated_error_messages(source),
            vec!["a \"quoted\" name is invalid".to_owned()]
        );
        assert!(untranslated_error_messages("unchanged(C, \"READ_ONLY\")").is_empty());
        assert!(untranslated_error_messages("unchanged(C, \"bad {name} given\")").is_empty());
    }

    #[test]
    fn a_built_message_is_read_with_its_quotes_and_one_word() {
        let source = "fn f() { already_exists(format!(\"the \\\"{}\\\" thing is taken\", x)); validation(format!(\"odd {what}\")); forbidden(format!(\"no entry for {who}\")); }";
        assert_eq!(
            untranslated_error_patterns(source),
            [
                "the \"{v1}\" thing is taken",
                "odd {what}",
                "no entry for {who}"
            ]
        );
        let arabic = translator(Locale::Ar).translation("invalid resources.diskMb");
        assert_eq!(arabic.as_deref(), Some("قيمة غير صالحة: مساحة القرص"));
    }

    #[test]
    fn a_message_built_in_a_branch_is_read_too() {
        let source = "fn f() { already_exists(if a(\")\") { format!(\"odd {name} is away\") } else { format!(\"odd {name} is here\") }); conflict(match k { K::A => format!(\"odd {} arm\", x), _ => other() }); } fn g() { let note = if b { format!(\"odd {name} aside\") } else { x }; }";
        assert_eq!(
            untranslated_error_patterns(source),
            ["odd {name} is away", "odd {name} is here", "odd {v1} arm"]
        );
    }

    #[test]
    fn a_review_warning_is_read_from_its_call() {
        let source = "fn f(s: &mut S) {\n    s.warn(\"grant-dropped\", \"a grant; not kept\", None);\n    s.warn_once(\"psql\", \"pg-unsupported\", \"no pg here\", Some(p));\n    s.warn_once(&format!(\"top:{}\", t), \"unsupported-item\", format!(\"{} has no shipped words yet\", t), None);\n    s.warn(code, message, None);\n}";
        assert_eq!(
            untranslated_error_messages(source),
            ["a grant; not kept", "no pg here"]
        );
        assert_eq!(
            untranslated_error_patterns(source),
            ["{v1} has no shipped words yet"]
        );
    }

    #[test]
    fn every_built_error_message_a_reader_can_see_has_arabic() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut missing = Vec::new();
        let mut dirs: Vec<std::path::PathBuf> = std::fs::read_dir(&crates)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name() != "xpanel-cli")
            .map(|e| e.path().join("src"))
            .filter(|p| p.is_dir())
            .collect();
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    missing.extend(untranslated_error_patterns(
                        &std::fs::read_to_string(&path).unwrap(),
                    ));
                }
            }
        }
        missing.sort();
        missing.dedup();
        assert!(
            missing.is_empty(),
            "{} built error messages have no Arabic; add them to backend_ar_patterns.json: {:#?}",
            missing.len(),
            &missing[..missing.len().min(40)]
        );
    }

    #[test]
    fn every_note_of_the_transfer_report_has_arabic() {
        let api = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../xpanel-api/src");
        let mut files = vec![api.join("cpanel_imports.rs")];
        files.extend(
            std::fs::read_dir(api.join("cpanel_imports"))
                .unwrap()
                .flatten()
                .map(|e| e.path()),
        );
        let missing: std::collections::BTreeSet<String> = files
            .iter()
            .flat_map(|f| untranslated_notes(&std::fs::read_to_string(f).unwrap()))
            .collect();
        assert!(missing.is_empty(), "notes without Arabic: {missing:#?}");
    }

    /// "{step} failed on the source: …": the step is a value of the pattern, so a missing one is
    /// no missing pattern.
    #[test]
    fn every_step_a_copy_can_fail_at_has_arabic() {
        let agent = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../xpanel-agent/src");
        let mut files = vec![agent.join("cpanel_fetch.rs")];
        files.extend(
            std::fs::read_dir(agent.join("cpanel_fetch"))
                .unwrap()
                .flatten()
                .map(|e| e.path()),
        );
        let step =
            Regex::new(r#"fetch_failed\(\s*"([^"]+)"|"([^"\\{}]* [^"\\{}]*)",?\s*\)\s*\.await"#)
                .unwrap();
        let mut steps = std::collections::BTreeSet::new();
        for file in files {
            let source = std::fs::read_to_string(file).unwrap();
            let code = source.split("#[cfg(test)]").next().unwrap();
            for c in step.captures_iter(code) {
                steps.insert(c.get(1).or(c.get(2)).unwrap().as_str().to_owned());
            }
        }
        assert!(steps.len() > 15, "{steps:?}");
        steps.retain(|s| !embedded_ar_catalog().contains_key(s));
        assert!(steps.is_empty(), "steps without Arabic: {steps:#?}");
    }

    #[test]
    fn a_note_is_read_from_its_literal() {
        let source = "fn f(r: &mut R) {\n    r.converted(\"a\", \"shell-kept: a note nobody \\\n        translated\");\n    r.not_carried(&format!(\"limit-lost: nobody translated {key}\"));\n    Err(format!(\"the test \\\"{m}\\\" nobody translated\"))\n}\n#[cfg(test)]\nfn t() { g(\"only-here: in a test\"); }";
        assert_eq!(
            untranslated_notes(source),
            [
                "a note nobody translated",
                "nobody translated {key}",
                "the test \"{m}\" nobody translated"
            ]
        );
    }

    #[test]
    fn a_pattern_finds_its_values_between_its_words() {
        let values = |english: &str, text: &'static str| {
            let words: Vec<_> = placeholder_re().split(english).map(str::to_owned).collect();
            let names = vec![String::new(); words.len() - 1];
            MessagePattern {
                english: english.to_owned(),
                words,
                names,
                arabic: String::new(),
                literal_len: 0,
            }
            .values(text)
        };
        assert_eq!(
            values("{a} is {b} now", "موقع is on\nand off now"),
            Some(vec!["موقع", "on\nand off"])
        );
        // The first value ends at the first place that lets the rest match.
        assert_eq!(
            values("move {a} to {b}", "move x to y to z"),
            Some(vec!["x", "y to z"])
        );
        assert_eq!(values("{a}{b}!", "يوم!"), Some(vec!["ي", "وم"]));
        for (english, text) in [
            ("move {a} to {b}", "move  to y"),
            ("move {a} to {b}", "move x to "),
            ("move {a} to {b}", "we move x to y"),
            ("{a} is on", "is on"),
            ("{a} is on", "x is on now"),
        ] {
            assert_eq!(values(english, text), None, "{english} / {text}");
        }
    }

    #[test]
    fn every_shipped_pattern_keeps_its_values() {
        for p in embedded_ar_patterns() {
            assert!(
                !p.names.is_empty(),
                "a text without a value belongs in backend_ar.json: {:?}",
                p.english
            );
            let mut english = p.names.clone();
            let mut arabic: Vec<String> = placeholder_re()
                .captures_iter(&p.arabic)
                .map(|c| c[1].to_owned())
                .collect();
            english.sort();
            arabic.sort();
            assert_eq!(english, arabic, "{:?} → {:?}", p.english, p.arabic);
            assert!(!has_non_ascii_digits(&p.arabic), "{:?}", p.arabic);
        }
    }

    #[test]
    fn a_built_message_is_answered_with_its_values() {
        let t = translator(Locale::Ar);
        let p = embedded_ar_patterns().first().expect("patterns ship");
        let english = placeholder_re().replace_all(&p.english, "value$1");
        let arabic = t
            .translation(&english)
            .expect("the built message has Arabic");
        assert_eq!(arabic, placeholder_re().replace_all(&p.arabic, "value$1"));
        assert_eq!(translator(Locale::En).translation(&english), None);
        // A value that is itself a message of the catalog is answered in Arabic too.
        let (key, ar) = embedded_ar_catalog().iter().next().unwrap();
        let name = &p.names[0];
        let with_message = placeholder_re().replace_all(&p.english, |c: &regex::Captures| {
            if &c[1] == name {
                key.clone()
            } else {
                format!("value{}", &c[1])
            }
        });
        assert!(t.translation(&with_message).unwrap().contains(ar.as_str()));
        // So is a value that is itself built from values.
        let filter =
            "the test \"matches\" has no counterpart here; the source is kept in the import";
        let shown = t.translation(filter).unwrap();
        assert!(
            shown.contains("matches") && !shown.contains("counterpart"),
            "{shown}"
        );
    }

    #[test]
    fn expired_certificate_notice_preserves_site_names_in_arabic() {
        let t = translator(Locale::Ar);
        let english = "The certificate for 123.example, shop.example has expired. AutoSSL will issue a new certificate.";
        let text = t.translation(english).expect("translated expiry warning");
        assert!(text.contains("انتهت صلاحية"));
        assert!(text.contains("\u{2066}123.example, shop.example\u{2069}"));
    }

    #[test]
    fn a_path_in_an_arabic_sentence_keeps_its_ends() {
        let t = translator(Locale::Ar);
        let said = |value: &str| {
            let left = "these files named the old home folder by its full path and name the new one here: ";
            t.translation(&format!("{left}{value}")).unwrap()
        };
        for value in [
            "/usr/bin/touch /home/shop/x",
            ".htaccess",
            "5 * * * * x",
            "a/",
        ] {
            assert!(said(value).ends_with(&format!("\u{2066}{value}\u{2069}")));
        }
        for value in [
            "shop.example, www.shop.example",
            "report",
            "17",
            "/صور",
            "مرحبا.",
        ] {
            assert!(said(value).ends_with(&format!(" {value}")), "{value}");
        }
    }

    #[test]
    fn a_built_message_is_read_as_its_pattern() {
        let source = "fn f() { Err(xpanel_err(C, format!(\"account {name} has {} sites\", n))) }\nfn g() { fail(C, format!(\"{e}\")) }\nfn h() { fail(C, format!(\"keep {{this}} out\")) }";
        assert_eq!(
            untranslated_error_patterns(source),
            vec!["account {name} has {v1} sites".to_owned()]
        );
    }

    #[test]
    fn a_message_without_a_translation_has_none() {
        let t = translator(Locale::Ar);
        assert_eq!(t.translation("a sentence nobody translated"), None);
        let (key, ar) = embedded_ar_catalog().iter().next().unwrap();
        assert_eq!(t.translation(key).as_deref(), Some(ar.as_str()));
    }
}

#[cfg(test)]
mod installed_catalog_tests {
    use super::*;

    #[test]
    fn an_installed_catalog_wins_over_the_shipped_messages_until_removed() {
        let shipped = embedded_ar_catalog()
            .iter()
            .next()
            .map(|(k, v)| (k.clone(), v.clone()));
        let (key, ar) = shipped.expect("the shipped catalog has messages");
        let msgid = "Only an installed catalog translates this test message";
        install_catalog(
            Locale::Ar,
            Some(BTreeMap::from([(msgid.to_owned(), "مثبت".to_owned())])),
        );
        assert_eq!(translator(Locale::Ar).t(msgid), "مثبت");
        // A message the upload does not carry keeps its shipped translation.
        assert_eq!(translator(Locale::Ar).lookup(&key), Some(ar.as_str()));
        install_catalog(Locale::Ar, None);
        assert_eq!(translator(Locale::Ar).t(msgid), msgid);
    }
}

#[cfg(test)]
mod stored_message_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_shipped_arabic_message_parses_with_the_arguments_of_its_source() {
        for (key, ar) in embedded_ar_catalog() {
            let source = message_arguments(source_message(key));
            let translation = message_arguments(ar);
            assert!(translation.is_ok(), "{ar:?} does not parse");
            if let Ok(names) = source {
                assert_eq!(translation.unwrap(), names, "{key:?}");
            }
            assert!(
                !ar.chars().any(|c| ('\u{0660}'..='\u{0669}').contains(&c)
                    || ('\u{06f0}'..='\u{06f9}').contains(&c)),
                "{ar:?} uses non-ASCII digits"
            );
        }
    }

    #[test]
    fn a_stored_message_renders_in_each_reader_language() {
        let upgrade = StoredMessage::new(
            "Upgrade MariaDB from {from} to {to}",
            json!({ "from": "10.11", "to": "11.4" }),
        );
        assert_eq!(
            upgrade.render(Locale::En),
            "Upgrade MariaDB from 10.11 to 11.4"
        );
        assert_eq!(
            upgrade.render(Locale::Ar),
            "ترقية MariaDB من 10.11 إلى 11.4"
        );
        assert_eq!(upgrade.technical_values(), ["10.11", "11.4"]);

        let updates = |n: usize| {
            StoredMessage::new(
                "{count, plural, one {Update # package} other {Update # packages}}",
                json!({ "count": n }),
            )
        };
        assert_eq!(updates(1).render(Locale::En), "Update 1 package");
        assert_eq!(updates(12).render(Locale::En), "Update 12 packages");
        assert_eq!(updates(2).render(Locale::Ar), "تحديث حزمتين");
        assert_eq!(updates(5).render(Locale::Ar), "تحديث 5 حزم");
        assert!(updates(12).technical_values().is_empty());

        // A stored message survives the job detail's JSON.
        let stored: StoredMessage = serde_json::from_value(json!(upgrade)).expect("round trip");
        assert_eq!(stored, upgrade);
    }

    #[test]
    fn marked_messages_without_arabic_are_reported() {
        let source = r#"let a = msgid("Diagnostic tools"); let b = StoredMessage::new(
            "No Arabic exists for this marked message", json!({}));"#;
        assert_eq!(
            untranslated_marked_messages(source),
            ["No Arabic exists for this marked message"]
        );
    }
}
