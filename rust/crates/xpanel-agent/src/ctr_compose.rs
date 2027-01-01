//! Container stacks: the compose subset an operator writes, compiled to one rootless unit per
//! service.
//!
//! Every compose key is honoured or refused by name, so nothing is silently dropped: privileged
//! mode, host networking, devices and capabilities have no accepted key, and a mount source is a
//! folder inside the stack folder or a volume the file declares, never a host path. All services
//! of a stack share the first service's network namespace, the way a pod does, which needs no
//! bridge network or DNS plugin. The YAML reader is a strict subset (block maps and lists, flow
//! lists and maps on one line, quoted and block scalars); anchors, aliases, tags and several
//! documents are refused.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::account_runtime::{container_image_host, container_unit, is_name};
use crate::error::xpanel_err_detail;

pub const MAX_STACKS: usize = 16;
pub const MAX_SERVICES: usize = 16;
pub const MAX_YAML: usize = 64 * 1024;
pub const MAX_EXPANDED_YAML: usize = 256 * 1024;
pub const MAX_ENV: usize = 16 * 1024;
pub const MAX_NOTES: usize = 512;
pub const MAX_NETWORKS: usize = 4;
const MAX_PORTS: usize = 16;
const MAX_MOUNTS: usize = 16;
const MAX_COMMAND: usize = 32;
const MAX_SERVICE_ENV: usize = 32;
const MAX_NODES: usize = 20_000;
const SERVICE_KEYS: [&str; 9] = [
    "image",
    "command",
    "environment",
    "ports",
    "volumes",
    "restart",
    "depends_on",
    "mem_limit",
    "cpus",
];

/// A service's restart policy, as systemd's `Restart=` reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Restart {
    No,
    OnFailure,
    Always,
}

impl Restart {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::No => "no",
            Self::OnFailure => "on-failure",
            Self::Always => "always",
        }
    }

    pub fn parse(v: &str) -> Option<Self> {
        match v {
            "no" => Some(Self::No),
            "on-failure" => Some(Self::OnFailure),
            "always" => Some(Self::Always),
            _ => None,
        }
    }
}

/// The operator's ceiling over every service of the stack.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StackLimits {
    pub memory_mb: Option<u64>,
    pub cpu_percent: Option<u64>,
}

/// One saved stack. The restart choices, networks and limits sit beside the file, so an edit of
/// the YAML keeps them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StackRecord {
    pub name: String,
    pub yaml: String,
    /// `NAME=value` lines; generated application secrets live here, so it is never returned.
    pub env: String,
    pub notes: String,
    pub app: Option<String>,
    pub enabled: bool,
    pub updated_at: String,
    pub restart: BTreeMap<String, Restart>,
    pub networks: Vec<String>,
    pub limits: StackLimits,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackPort {
    /// `127.0.0.1` or `0.0.0.0`.
    pub bind: String,
    pub host: u16,
    pub container: u16,
    /// `tcp` or `udp`.
    pub protocol: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackMount {
    /// A named volume of the account's store; otherwise a folder relative to the stack folder.
    pub volume: bool,
    pub source: String,
    pub target: String,
    pub read_only: bool,
    /// `:U`: the folder belongs to the user the image runs as.
    pub owned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackService {
    pub name: String,
    pub image: String,
    pub env: BTreeMap<String, String>,
    pub command: Vec<String>,
    pub ports: Vec<StackPort>,
    pub mounts: Vec<StackMount>,
    pub restart: Restart,
    pub depends_on: Vec<String>,
    pub memory_mb: Option<u64>,
    pub cpu_percent: Option<u64>,
}

fn refuse(message: impl Into<String>, field: &str) -> XpanelError {
    xpanel_err_detail(
        ErrorCode::Validation,
        message,
        &[
            ("stateChanged", json!(false)),
            ("reason", json!("invalid_compose")),
            ("field", json!(field)),
        ],
    )
}

fn has_control(s: &str) -> bool {
    s.chars()
        .any(|c| (c.is_control() && c != '\n' && c != '\r' && c != '\t') || c == '\u{7f}')
}

fn is_env_key(k: &str) -> bool {
    let b = k.as_bytes();
    (1..=64).contains(&b.len())
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

/// Whether a container's variable may stand in the environment its Podman runs in: not a name that
/// Podman, its helpers or their C library read.
pub(crate) fn is_container_env_key(k: &str) -> bool {
    const HOST: [&str; 25] = [
        "HOME",
        "USER",
        "LOGNAME",
        "SHELL",
        "PATH",
        "TMPDIR",
        "TZDIR",
        "GCONV_PATH",
        "GETCONF_DIR",
        "HOSTALIASES",
        "LOCALDOMAIN",
        "LOCPATH",
        "MALLOC_TRACE",
        "NIS_PATH",
        "NLSPATH",
        "RESOLV_HOST_CONF",
        "RES_OPTIONS",
        "NOTIFY_SOCKET",
        "LISTEN_PID",
        "LISTEN_FDS",
        "LISTEN_FDNAMES",
        "REGISTRY_AUTH_FILE",
        "DOCKER_HOST",
        "CONTAINER_HOST",
        "DBUS_SESSION_BUS_ADDRESS",
    ];
    // What the loader of any C library from 2.28 on reads; other names with `LD_` are settings of
    // programs such as linkding.
    const LOADER: [&str; 24] = [
        "ASSUME_KERNEL",
        "AUDIT",
        "BIND_NOT",
        "BIND_NOW",
        "DEBUG",
        "DEBUG_OUTPUT",
        "DYNAMIC_WEAK",
        "HWCAP_MASK",
        "LIBRARY_PATH",
        "LIBRARY_VERSION",
        "NOWARN",
        "ORIGIN_PATH",
        "POINTER_GUARD",
        "PREFER_MAP_32BIT_EXEC",
        "PRELOAD",
        "PROFILE",
        "PROFILE_OUTPUT",
        "RUN_PATH",
        "SHOW_AUXV",
        "TRACE_LOADED_OBJECTS",
        "TRACE_PRELINKING",
        "USE_LOAD_BIAS",
        "VERBOSE",
        "WARN",
    ];
    // Of `STORAGE_` Podman reads two names; others are settings of programs such as Zipkin.
    is_env_key(k)
        && !k
            .strip_prefix("LD_")
            .is_some_and(|name| LOADER.contains(&name))
        && !HOST.contains(&k)
        && !["STORAGE_DRIVER", "STORAGE_OPTS"].contains(&k)
        && !["CONTAINERS_", "PODMAN_", "XDG_", "GLIBC_"]
            .iter()
            .any(|prefix| k.starts_with(prefix))
}

/// A new or changed stack names no variable the host's programs read; a saved one keeps its own.
pub fn refuse_host_variables(services: &[StackService]) -> Result<()> {
    match services
        .iter()
        .flat_map(|s| s.env.keys())
        .find(|k| !is_container_env_key(k))
    {
        Some(k) => Err(refuse(
            format!("environment entry {k} is read by the server's own programs"),
            "environment",
        )),
        None => Ok(()),
    }
}

// ---------------------------------------------------------------- YAML subset

struct Line {
    indent: usize,
    text: String,
    /// 1-based line number in the source.
    no: usize,
}

/// The text before an unquoted ` #` comment.
fn strip_comment(raw: &str) -> &str {
    let (mut single, mut double, mut escaped) = (false, false, false);
    let mut prev_space = true;
    for (i, c) in raw.char_indices() {
        if double {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                double = false;
            }
        } else if single {
            if c == '\'' {
                single = false;
            }
        } else if c == '#' && prev_space {
            return &raw[..i];
        } else if c == '"' && prev_space_or_flow(raw, i) {
            double = true;
        } else if c == '\'' && prev_space_or_flow(raw, i) {
            single = true;
        }
        prev_space = c == ' ' || c == '\t';
    }
    raw
}

/// A quote opens a quoted scalar only where a scalar can start.
fn prev_space_or_flow(raw: &str, i: usize) -> bool {
    raw[..i]
        .chars()
        .rev()
        .find(|c| *c != ' ')
        .is_none_or(|c| matches!(c, ':' | '-' | '[' | '{' | ','))
}

struct Yaml<'a> {
    raw: Vec<&'a str>,
    lines: Vec<Line>,
    pos: usize,
    nodes: usize,
}

type YamlResult<T> = std::result::Result<T, String>;

fn is_seq_item(t: &str) -> bool {
    t == "-" || t.starts_with("- ")
}

/// Splits `key: value` (the key plain or quoted); `None` when the text is not a mapping entry.
fn split_key(t: &str) -> Option<(String, &str)> {
    let (key, rest) = if t.starts_with('"') || t.starts_with('\'') {
        let (k, used) = quoted(t).ok()?;
        (k, &t[used..])
    } else {
        let at = t
            .char_indices()
            .find(|&(i, c)| c == ':' && t[i + 1..].chars().next().is_none_or(|n| n == ' '))?
            .0;
        let k = t[..at].trim_end();
        if k.is_empty() || k.starts_with(['[', '{', '&', '*', '!', '|', '>', '%', '@', '`', '-']) {
            return None;
        }
        (k.to_owned(), &t[at..])
    };
    let value = rest.strip_prefix(':')?;
    if !(value.is_empty() || value.starts_with(' ')) {
        return None;
    }
    Some((key, value.trim()))
}

/// A quoted scalar at the start of `t`: its value and the bytes it used.
fn quoted(t: &str) -> YamlResult<(String, usize)> {
    let mut chars = t.char_indices();
    let (_, q) = chars.next().ok_or("empty scalar")?;
    let mut out = String::new();
    while let Some((i, c)) = chars.next() {
        if c == q {
            if q == '\'' && t[i + 1..].starts_with('\'') {
                chars.next();
                out.push('\'');
                continue;
            }
            return Ok((out, i + 1));
        }
        if q == '"' && c == '\\' {
            let (_, e) = chars.next().ok_or("unfinished escape")?;
            match e {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '0' => out.push('\0'),
                '"' | '\\' | '/' | ' ' => out.push(e),
                'u' => {
                    let hex: String = (0..4).filter_map(|_| chars.next().map(|x| x.1)).collect();
                    let ch = u32::from_str_radix(&hex, 16)
                        .ok()
                        .and_then(char::from_u32)
                        .ok_or("invalid \\u escape")?;
                    out.push(ch);
                }
                _ => return Err(format!("unsupported escape \\{e}")),
            }
            continue;
        }
        out.push(c);
    }
    Err("a quoted value is not closed on its line".to_owned())
}

fn plain(t: &str) -> YamlResult<Value> {
    if t.contains(": ") || t.ends_with(':') {
        return Err(format!("`{t}` reads as a nested mapping; quote the value"));
    }
    Ok(match t {
        "null" | "Null" | "NULL" | "~" => Value::Null,
        "true" | "True" | "TRUE" => Value::Bool(true),
        "false" | "False" | "FALSE" => Value::Bool(false),
        _ => {
            let digits = t.strip_prefix(['-', '+']).unwrap_or(t);
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                t.parse::<i64>()
                    .map(|n| Value::Number(n.into()))
                    .unwrap_or_else(|_| Value::String(t.to_owned()))
            } else if digits.split_once('.').is_some_and(|(a, b)| {
                !a.is_empty()
                    && !b.is_empty()
                    && a.bytes().all(|x| x.is_ascii_digit())
                    && b.bytes().all(|x| x.is_ascii_digit())
            }) {
                t.parse::<f64>()
                    .ok()
                    .and_then(Number::from_f64)
                    .map_or_else(|| Value::String(t.to_owned()), Value::Number)
            } else {
                Value::String(t.to_owned())
            }
        }
    })
}

/// Splits the inside of a one-line flow collection at its top-level commas.
fn flow_items(inner: &str) -> YamlResult<Vec<&str>> {
    let (mut depth, mut start, mut out) = (0i32, 0, Vec::new());
    let (mut single, mut double, mut escaped) = (false, false, false);
    for (i, c) in inner.char_indices() {
        if double {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                double = false;
            }
            continue;
        }
        if single {
            single = c != '\'';
            continue;
        }
        match c {
            '"' => double = true,
            '\'' => single = true,
            '[' | '{' => depth += 1,
            ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                out.push(inner[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    if single || double || depth != 0 {
        return Err("a flow collection must close on its own line".to_owned());
    }
    let last = inner[start..].trim();
    if !last.is_empty() {
        out.push(last);
    }
    if out.iter().any(|s| s.is_empty()) {
        return Err("a flow collection has an empty item".to_owned());
    }
    Ok(out)
}

/// How deep lists and maps may stand in one another; a real file has a few levels.
const MAX_DEPTH: usize = 32;

fn deeper(depth: usize) -> YamlResult<usize> {
    if depth >= MAX_DEPTH {
        return Err(format!("lists and maps are more than {MAX_DEPTH} deep"));
    }
    Ok(depth + 1)
}

fn scalar(t: &str, depth: usize) -> YamlResult<Value> {
    match t.as_bytes()[0] {
        b'[' => {
            let inner = t
                .strip_suffix(']')
                .ok_or("a flow list must close on its own line")?;
            let depth = deeper(depth)?;
            flow_items(&inner[1..])?
                .into_iter()
                .map(|item| scalar(item, depth))
                .collect::<YamlResult<Vec<_>>>()
                .map(Value::Array)
        }
        b'{' => {
            let inner = t
                .strip_suffix('}')
                .ok_or("a flow map must close on its own line")?;
            let depth = deeper(depth)?;
            let mut map = Map::new();
            for item in flow_items(&inner[1..])? {
                let (k, v) = split_key(item).ok_or("a flow map item must be key: value")?;
                let v = if v.is_empty() {
                    Value::Null
                } else {
                    scalar(v, depth)?
                };
                if map.insert(k.clone(), v).is_some() {
                    return Err(format!("key {k} is listed twice"));
                }
            }
            Ok(Value::Object(map))
        }
        b'&' | b'*' | b'!' => Err("anchors, aliases and tags are not supported".to_owned()),
        b'|' | b'>' => Err("a block scalar must follow a key".to_owned()),
        b'"' | b'\'' => {
            let (v, used) = quoted(t)?;
            if !t[used..].trim().is_empty() {
                return Err("text follows a quoted value".to_owned());
            }
            Ok(Value::String(v))
        }
        _ => plain(t),
    }
}

impl<'a> Yaml<'a> {
    fn new(text: &'a str) -> YamlResult<Self> {
        let raw: Vec<&str> = text
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .collect();
        let mut lines = Vec::new();
        for (i, r) in raw.iter().enumerate() {
            let body = strip_comment(r).trim_end();
            let t = body.trim_start_matches(' ');
            if t.is_empty() {
                continue;
            }
            if t.starts_with('\t') {
                return Err(format!("line {}: tabs cannot indent YAML", i + 1));
            }
            if t == "---" && lines.is_empty() && body.len() == 3 {
                continue;
            }
            if t == "---" || t == "..." || (t.starts_with('%') && body.len() == t.len()) {
                return Err(format!("line {}: one YAML document only", i + 1));
            }
            lines.push(Line {
                indent: body.len() - t.len(),
                text: t.to_owned(),
                no: i + 1,
            });
        }
        Ok(Self {
            raw,
            lines,
            pos: 0,
            nodes: 0,
        })
    }

    fn count(&mut self) -> YamlResult<()> {
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            return Err("the document has too many entries".to_owned());
        }
        Ok(())
    }

    fn document(&mut self) -> YamlResult<Value> {
        let Some(first) = self.lines.first() else {
            return Ok(Value::Null);
        };
        let v = self.block(first.indent)?;
        match self.lines.get(self.pos) {
            Some(l) => Err(format!("line {}: unexpected indentation", l.no)),
            None => Ok(v),
        }
    }

    fn block(&mut self, indent: usize) -> YamlResult<Value> {
        if is_seq_item(&self.lines[self.pos].text) {
            self.sequence(indent)
        } else {
            self.mapping(indent)
        }
    }

    /// The block under a key or a bare `-`: deeper lines, or null when there are none.
    fn nested(&mut self, parent: usize) -> YamlResult<Value> {
        match self.lines.get(self.pos) {
            Some(l) if l.indent > parent => {
                let i = l.indent;
                self.block(i)
            }
            _ => Ok(Value::Null),
        }
    }

    fn sequence(&mut self, indent: usize) -> YamlResult<Value> {
        let mut out = Vec::new();
        while let Some(l) = self.lines.get(self.pos) {
            if l.indent != indent || !is_seq_item(&l.text) {
                break;
            }
            let rest = l.text[1..].trim_start().to_owned();
            let column = indent + l.text.len() - rest.len();
            self.count()?;
            if rest.is_empty() {
                self.pos += 1;
                out.push(self.nested(indent)?);
            } else if !rest.starts_with(['[', '{']) && split_key(&rest).is_some() {
                // `- key: value` opens a mapping at the column of its key.
                self.lines[self.pos].indent = column;
                self.lines[self.pos].text = rest;
                out.push(self.mapping(column)?);
            } else {
                self.pos += 1;
                out.push(scalar(&rest, 0)?);
            }
        }
        if let Some(l) = self.lines.get(self.pos).filter(|l| l.indent > indent) {
            return Err(format!("line {}: unexpected indentation", l.no));
        }
        Ok(Value::Array(out))
    }

    fn mapping(&mut self, indent: usize) -> YamlResult<Value> {
        let mut map = Map::new();
        while let Some(l) = self.lines.get(self.pos) {
            if l.indent != indent || is_seq_item(&l.text) {
                break;
            }
            let no = l.no;
            let (key, value) = split_key(&l.text)
                .map(|(k, v)| (k, v.to_owned()))
                .ok_or_else(|| format!("line {no}: expected key: value"))?;
            self.count()?;
            self.pos += 1;
            let v = if value.is_empty() {
                match self.lines.get(self.pos) {
                    Some(n) if n.indent > indent => {
                        let i = n.indent;
                        self.block(i)?
                    }
                    Some(n) if n.indent == indent && is_seq_item(&n.text) => {
                        self.sequence(indent)?
                    }
                    _ => Value::Null,
                }
            } else if value.starts_with(['|', '>']) {
                self.block_scalar(no, indent, &value)?
            } else {
                scalar(&value, 0).map_err(|e| format!("line {no}: {e}"))?
            };
            if map.insert(key.clone(), v).is_some() {
                return Err(format!("line {no}: key {key} is listed twice"));
            }
        }
        if let Some(l) = self.lines.get(self.pos).filter(|l| l.indent > indent) {
            return Err(format!("line {}: unexpected indentation", l.no));
        }
        Ok(Value::Object(map))
    }

    /// `|`, `|-`, `|+`, `>`, `>-` or `>+` after the key on line `no`.
    fn block_scalar(&mut self, no: usize, parent: usize, header: &str) -> YamlResult<Value> {
        let folded = header.starts_with('>');
        let chomp = &header[1..];
        if !matches!(chomp, "" | "-" | "+") {
            return Err(format!(
                "line {no}: unsupported block scalar header {header}"
            ));
        }
        let mut body: Vec<String> = Vec::new();
        let mut block_indent = None;
        let mut last = no;
        for (k, r) in self.raw.iter().enumerate().skip(no) {
            if r.trim().is_empty() {
                body.push(String::new());
                continue;
            }
            let ind = r.len() - r.trim_start_matches(' ').len();
            if ind <= parent {
                break;
            }
            let bi = *block_indent.get_or_insert(ind);
            if ind < bi {
                return Err(format!("line {}: block text is less indented", k + 1));
            }
            body.push(r[bi..].to_owned());
            last = k + 1;
        }
        // Blank lines after the block belong to what follows.
        let content_lines = body.len() - body.iter().rev().take_while(|l| l.is_empty()).count();
        let trailing = body.len() - content_lines;
        body.truncate(content_lines);
        while self.lines.get(self.pos).is_some_and(|l| l.no <= last) {
            self.pos += 1;
        }
        let mut text = if folded {
            let mut out = String::new();
            for (i, l) in body.iter().enumerate() {
                if l.is_empty() {
                    out.push('\n');
                } else {
                    if i > 0 && !body[i - 1].is_empty() {
                        out.push(' ');
                    }
                    out.push_str(l);
                }
            }
            out
        } else {
            body.join("\n")
        };
        match chomp {
            "-" => {}
            "+" => text.push_str(&"\n".repeat(trailing + 1)),
            _ if !text.is_empty() => text.push('\n'),
            _ => {}
        }
        Ok(Value::String(text))
    }
}

/// Reads the YAML subset into JSON values.
pub fn parse_yaml(text: &str) -> YamlResult<Value> {
    Yaml::new(text)?.document()
}

// ---------------------------------------------------------------- env and interpolation

/// `NAME=value` lines; `#` comments and blank lines are skipped, one pair of quotes is removed.
pub fn parse_stack_env(text: &str) -> Result<BTreeMap<String, String>> {
    if text.len() > MAX_ENV || has_control(text) || text.contains('\t') {
        return Err(refuse(
            "env content is too large or holds control characters",
            "env",
        ));
    }
    let mut out = BTreeMap::new();
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw).trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=').filter(|(k, _)| is_env_key(k)) else {
            return Err(refuse("each env line must be NAME=value", "env"));
        };
        let unquoted = [('"', '"'), ('\'', '\'')]
            .iter()
            .find_map(|(a, b)| {
                value
                    .strip_prefix(*a)
                    .and_then(|v| v.strip_suffix(*b))
                    .filter(|_| value.len() >= 2)
            })
            .unwrap_or(value);
        out.insert(key.to_owned(), unquoted.to_owned());
    }
    Ok(out)
}

/// `$$`, `${NAME}`, `${NAME:-default}`, `${NAME-default}` and `$NAME`; an unset name without a
/// default is refused, so a stack never starts with a hole in its configuration.
fn interpolate(value: &str, vars: &BTreeMap<String, String>, budget: &mut usize) -> Result<String> {
    let mut out = String::with_capacity(value.len());
    let mut push_checked = |chunk: &str| -> Result<()> {
        if chunk.len() > *budget {
            return Err(refuse("the compose file is too large", "yaml"));
        }
        *budget -= chunk.len();
        out.push_str(chunk);
        Ok(())
    };
    let mut rest = value;
    while let Some(at) = rest.find('$') {
        push_checked(&rest[..at])?;
        let tail = &rest[at + 1..];
        let name_len = |s: &str| {
            let b = s.as_bytes();
            if b.first()
                .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
            {
                b.iter()
                    .take_while(|c| c.is_ascii_alphanumeric() || **c == b'_')
                    .count()
                    .min(64)
            } else {
                0
            }
        };
        let lookup = |name: &str, fallback: Option<&str>| -> Result<String> {
            match (vars.get(name).filter(|v| !v.is_empty()), fallback) {
                (Some(v), _) => Ok(v.clone()),
                (None, Some(f)) => Ok(f.to_owned()),
                (None, None) => Err(refuse(format!("variable {name} has no value"), "env")),
            }
        };
        if let Some(t) = tail.strip_prefix('$') {
            push_checked("$")?;
            rest = t;
        } else if let Some(inner) = tail.strip_prefix('{') {
            let n = name_len(inner);
            let after = &inner[n..];
            let close = after.find('}');
            match (n, close) {
                (1.., Some(c)) => {
                    let modifier = &after[..c];
                    let fallback = modifier
                        .strip_prefix(":-")
                        .or_else(|| modifier.strip_prefix('-'));
                    if !modifier.is_empty() && fallback.is_none() {
                        push_checked("$")?;
                        rest = tail;
                        continue;
                    }
                    let expanded = lookup(&inner[..n], fallback)?;
                    push_checked(&expanded)?;
                    rest = &after[c + 1..];
                }
                _ => {
                    push_checked("$")?;
                    rest = tail;
                }
            }
        } else {
            let n = name_len(tail);
            if n == 0 {
                push_checked("$")?;
                rest = tail;
            } else {
                let expanded = lookup(&tail[..n], None)?;
                push_checked(&expanded)?;
                rest = &tail[n..];
            }
        }
    }
    push_checked(rest)?;
    Ok(out)
}

fn resolve(v: &Value, vars: &BTreeMap<String, String>, budget: &mut usize) -> Result<Value> {
    Ok(match v {
        Value::String(s) => Value::String(interpolate(s, vars, budget)?),
        Value::Array(a) => Value::Array(
            a.iter()
                .map(|x| resolve(x, vars, budget))
                .collect::<Result<_>>()?,
        ),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| Ok((k.clone(), resolve(x, vars, budget)?)))
                .collect::<Result<_>>()?,
        ),
        other => other.clone(),
    })
}

// ---------------------------------------------------------------- services

/// `nginx:1` reads as `docker.io/library/nginx:1`, the way the engines read a short name.
fn qualify(image: &str) -> String {
    let first = image.split('/').next().unwrap_or("");
    if first.contains('.') {
        image.to_owned()
    } else if image.contains('/') {
        format!("docker.io/{image}")
    } else {
        format!("docker.io/library/{image}")
    }
}

fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Null => Some(String::new()),
        _ => None,
    }
}

fn port_number(v: &str, min: u16, what: &str) -> Result<u16> {
    v.parse::<u16>()
        .ok()
        .filter(|p| *p >= min && v.len() <= 5 && v.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| {
            refuse(
                format!("{what} {v} must be a number from {min} to 65535"),
                "ports",
            )
        })
}

/// `[address:]host:container[/tcp|udp]`; rootless Podman cannot bind a privileged port.
fn parse_port(raw: &Value) -> Result<StackPort> {
    let short = || {
        refuse(
            "ports must use the short form [address:]host:container[/protocol]",
            "ports",
        )
    };
    let text = match raw {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return Err(short()),
    };
    let (spec, protocol) = match text.split_once('/') {
        None => (text.as_str(), "tcp"),
        Some((s, "tcp")) => (s, "tcp"),
        Some((s, "udp")) => (s, "udp"),
        Some(_) => return Err(short()),
    };
    let parts: Vec<&str> = spec.split(':').collect();
    let (bind, host, container) = match parts.as_slice() {
        [h, c] => ("127.0.0.1", *h, *c),
        [b, h, c] => (*b, *h, *c),
        _ => return Err(short()),
    };
    if bind != "127.0.0.1" && bind != "0.0.0.0" {
        return Err(refuse("a port binds to 127.0.0.1 or 0.0.0.0", "ports"));
    }
    Ok(StackPort {
        bind: bind.to_owned(),
        host: port_number(host, 1024, "host port")?,
        container: port_number(container, 1, "container port")?,
        protocol,
    })
}

fn is_plain_segment(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=64).contains(&b.len())
        && (b[0].is_ascii_alphanumeric() || b[0] == b'_')
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

/// `./folder:target[:ro|rw|U]` inside the stack folder or `volume:target[:ro|rw|U]` for a declared
/// volume; a host path is refused.
fn parse_mount(raw: &Value, declared: &BTreeSet<String>, stack: &str) -> Result<StackMount> {
    let short = || {
        refuse(
            "volumes must use the short form source:target[:ro]",
            "volumes",
        )
    };
    let text = raw.as_str().ok_or_else(short)?;
    let parts: Vec<&str> = text.split(':').collect();
    let (source, target, mode) = match parts.as_slice() {
        [s, t] => (*s, *t, None),
        [s, t, m] => (*s, *t, Some(*m)),
        _ => return Err(short()),
    };
    let target_ok = target.len() >= 2
        && target.len() <= 241
        && target.starts_with('/')
        && target[1..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
        && !target.split('/').any(|s| s == "..");
    if !target_ok || mode.is_some_and(|m| !["ro", "rw", "U"].contains(&m)) {
        return Err(short());
    }
    let (read_only, owned) = (mode == Some("ro"), mode == Some("U"));
    if let Some(rel) = source.strip_prefix("./") {
        let rel = rel.trim_end_matches('/');
        if rel.is_empty() || !rel.split('/').all(is_plain_segment) || rel.split('/').count() > 8 {
            return Err(refuse(
                "a bind mount must stay inside the stack folder",
                "volumes",
            ));
        }
        return Ok(StackMount {
            volume: false,
            source: rel.to_owned(),
            target: target.to_owned(),
            read_only,
            owned,
        });
    }
    if !declared.contains(source) {
        return Err(refuse(
            "a mount source is ./folder or a volume declared at the top level; host paths are refused",
            "volumes",
        ));
    }
    Ok(StackMount {
        volume: true,
        source: format!("{stack}_{source}"),
        target: target.to_owned(),
        read_only,
        owned,
    })
}

fn memory_of(raw: Option<&Value>) -> Result<Option<u64>> {
    let Some(raw) = raw else { return Ok(None) };
    let bad = || refuse("mem_limit must look like 512m or 1g", "mem_limit");
    let t = text_of(raw).ok_or_else(bad)?.to_ascii_lowercase();
    let t = t.strip_suffix('b').unwrap_or(&t);
    let (digits, unit) = t.split_at(t.floor_char_boundary(t.len().saturating_sub(1)));
    let n: u64 = digits
        .trim_end()
        .parse()
        .ok()
        .filter(|_| (1..=7).contains(&digits.trim_end().len()))
        .ok_or_else(bad)?;
    let mb = match unit {
        "m" => n,
        "g" => n * 1024,
        _ => return Err(bad()),
    };
    if mb < 16 {
        return Err(bad());
    }
    Ok(Some(mb))
}

fn cpus_of(raw: Option<&Value>) -> Result<Option<u64>> {
    let Some(raw) = raw else { return Ok(None) };
    let v = match raw {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse::<f64>().ok(),
        _ => None,
    }
    .filter(|v| v.is_finite() && (0.01..=1024.0).contains(v))
    .ok_or_else(|| refuse("cpus must be a number such as 0.5", "cpus"))?;
    Ok(Some((v * 100.0).round() as u64))
}

fn command_of(raw: Option<&Value>) -> Result<Vec<String>> {
    let list: Vec<String> = match raw {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::String(s)) => s.split_whitespace().map(str::to_owned).collect(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| x.as_str().map(str::to_owned))
            .collect::<Option<_>>()
            .ok_or_else(|| refuse("command must be a string or a list of strings", "command"))?,
        Some(_) => {
            return Err(refuse(
                "command must be a string or a list of strings",
                "command",
            ));
        }
    };
    if list.len() > MAX_COMMAND || list.iter().any(|a| a.len() > 512 || has_control(a)) {
        return Err(refuse("command is too long", "command"));
    }
    Ok(list)
}

fn environment_of(raw: Option<&Value>) -> Result<BTreeMap<String, String>> {
    let bad = |k: &str| refuse(format!("environment entry {k} is invalid"), "environment");
    let pairs: Vec<(String, String)> = match raw {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| {
                let t = text_of(x).unwrap_or_default();
                t.split_once('=')
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                    .ok_or_else(|| refuse("environment entries must be NAME=value", "environment"))
            })
            .collect::<Result<_>>()?,
        Some(Value::Object(o)) => o
            .iter()
            .map(|(k, v)| text_of(v).map(|t| (k.clone(), t)).ok_or_else(|| bad(k)))
            .collect::<Result<_>>()?,
        Some(_) => return Err(refuse("environment must be a map or a list", "environment")),
    };
    if pairs.len() > MAX_SERVICE_ENV {
        return Err(refuse(
            "a service has at most 32 environment entries",
            "environment",
        ));
    }
    let mut out = BTreeMap::new();
    for (k, v) in pairs {
        if !is_env_key(&k) || v.len() > 1024 || has_control(&v) || v.contains('\n') {
            return Err(bad(&k));
        }
        out.insert(k, v);
    }
    Ok(out)
}

fn restart_of(raw: Option<&Value>) -> Result<Restart> {
    match raw {
        None => Ok(Restart::OnFailure),
        Some(Value::String(s)) if s == "on-failure" => Ok(Restart::OnFailure),
        Some(Value::String(s)) if s == "always" || s == "unless-stopped" => Ok(Restart::Always),
        Some(Value::String(s)) if s == "no" => Ok(Restart::No),
        Some(Value::Bool(false)) => Ok(Restart::No),
        _ => Err(refuse(
            "restart must be no, on-failure, always or unless-stopped",
            "restart",
        )),
    }
}

/// Checks only that a template parses: its values are filled when it is deployed.
pub fn check_compose_syntax(yaml: &str) -> Result<()> {
    let doc = (yaml.len() <= MAX_YAML)
        .then(|| parse_yaml(yaml).ok())
        .flatten();
    if !doc.is_some_and(|d| d.get("services").is_some_and(Value::is_object)) {
        return Err(refuse("the compose file is not valid YAML", "yaml"));
    }
    Ok(())
}

/// Parses and validates one stack; the services come back with their dependencies first.
pub fn parse_compose_services(stack: &str, yaml: &str, env: &str) -> Result<Vec<StackService>> {
    if !is_name(stack) {
        return Err(refuse(
            "stack name must be 1-32 chars of a-z, 0-9 and inner dashes",
            "name",
        ));
    }
    if yaml.len() > MAX_YAML {
        return Err(refuse("the compose file is too large", "yaml"));
    }
    let vars = parse_stack_env(env)?;
    let doc = parse_yaml(yaml)
        .map_err(|e| refuse(format!("the compose file is not valid YAML: {e}"), "yaml"))?;
    let Some(top) = doc
        .as_object()
        .filter(|o| o.get("services").is_some_and(Value::is_object))
    else {
        return Err(refuse("the compose file needs a services map", "services"));
    };
    if let Some(k) = top
        .keys()
        .find(|k| !["version", "name", "services", "volumes"].contains(&k.as_str()))
    {
        return Err(refuse(format!("top-level key {k} is not supported"), k));
    }
    let mut budget = MAX_EXPANDED_YAML;
    let resolved = resolve(&doc, &vars, &mut budget)?;
    let declared: BTreeSet<String> = match resolved.get("volumes") {
        None | Some(Value::Null) => BTreeSet::new(),
        Some(Value::Object(o)) => {
            for (name, options) in o {
                let b = name.as_bytes();
                let ok = (1..=63).contains(&b.len())
                    && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
                    && b.iter().all(|c| {
                        c.is_ascii_lowercase()
                            || c.is_ascii_digit()
                            || matches!(c, b'_' | b'.' | b'-')
                    });
                if !ok {
                    return Err(refuse(format!("volume name {name} is invalid"), "volumes"));
                }
                if !(options.is_null() || options.as_object().is_some_and(Map::is_empty)) {
                    return Err(refuse(
                        format!("volume {name} takes no options; the account's own store keeps it"),
                        "volumes",
                    ));
                }
            }
            o.keys().cloned().collect()
        }
        Some(_) => return Err(refuse("volumes must be a map", "volumes")),
    };
    let entries = resolved["services"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    if entries.is_empty() || entries.len() > MAX_SERVICES {
        return Err(refuse(
            format!("a stack has 1 to {MAX_SERVICES} services"),
            "services",
        ));
    }
    let mut services = Vec::new();
    for (name, raw) in &entries {
        if !is_name(name) || stack.len() + name.len() + 1 > 32 {
            return Err(refuse(
                format!("service name {name} must fit 32 chars together with the stack name"),
                "services",
            ));
        }
        let Some(o) = raw.as_object() else {
            return Err(refuse(format!("service {name} must be a map"), "services"));
        };
        if let Some(k) = o.keys().find(|k| !SERVICE_KEYS.contains(&k.as_str())) {
            return Err(refuse(format!("service key {k} is not supported"), k));
        }
        let image = qualify(
            o.get("image")
                .and_then(Value::as_str)
                .ok_or_else(|| refuse(format!("service {name} needs an image"), "image"))?,
        );
        if container_image_host(&image).is_none() {
            return Err(refuse(
                format!("image of {name} must name a registry, a tag or a digest"),
                "image",
            ));
        }
        let list = |key: &str, max: usize| -> Result<Vec<Value>> {
            match o.get(key) {
                None => Ok(Vec::new()),
                Some(Value::Array(a)) if a.len() <= max => Ok(a.clone()),
                Some(_) => Err(refuse(format!("{key} must be a short list"), key)),
            }
        };
        let ports = list("ports", MAX_PORTS)?
            .iter()
            .map(parse_port)
            .collect::<Result<Vec<_>>>()?;
        let mounts = list("volumes", MAX_MOUNTS)?
            .iter()
            .map(|m| parse_mount(m, &declared, stack))
            .collect::<Result<Vec<_>>>()?;
        let depends_on = match o.get("depends_on") {
            None => Vec::new(),
            Some(Value::Array(a)) => a.iter().filter_map(text_of).collect(),
            Some(Value::Object(m)) => m.keys().cloned().collect(),
            Some(_) => {
                return Err(refuse("depends_on must be a list or a map", "depends_on"));
            }
        };
        services.push(StackService {
            name: name.clone(),
            image,
            env: environment_of(o.get("environment"))?,
            command: command_of(o.get("command"))?,
            ports,
            mounts,
            restart: restart_of(o.get("restart"))?,
            depends_on,
            memory_mb: memory_of(o.get("mem_limit"))?,
            cpu_percent: cpus_of(o.get("cpus"))?,
        });
    }
    // One shared network namespace: a port number is unique across the whole stack.
    let mut seen = BTreeSet::new();
    for p in services.iter().flat_map(|s| &s.ports) {
        if !seen.insert(('h', p.host, p.protocol)) || !seen.insert(('c', p.container, p.protocol)) {
            return Err(refuse(
                format!("port {} or {} is listed twice", p.host, p.container),
                "ports",
            ));
        }
    }
    let mut ordered: Vec<StackService> = Vec::new();
    fn visit(
        name: &str,
        all: &[StackService],
        visiting: &mut BTreeSet<String>,
        out: &mut Vec<StackService>,
    ) -> Result<()> {
        if out.iter().any(|s| s.name == name) {
            return Ok(());
        }
        let s = all.iter().find(|s| s.name == name).ok_or_else(|| {
            refuse(
                format!("depends_on names unknown service {name}"),
                "depends_on",
            )
        })?;
        if !visiting.insert(name.to_owned()) {
            return Err(refuse("depends_on has a cycle", "depends_on"));
        }
        for dep in &s.depends_on {
            visit(dep, all, visiting, out)?;
        }
        out.push(s.clone());
        Ok(())
    }
    let mut visiting = BTreeSet::new();
    for s in &services {
        visit(&s.name, &services, &mut visiting, &mut ordered)?;
    }
    Ok(ordered)
}

/// The strict read of a saved stack; a stack that no longer parses fails the registry check.
pub fn is_valid_stack(s: &StackRecord) -> bool {
    s.notes.len() <= MAX_NOTES
        && !has_control(&s.notes)
        && s.app.as_deref().is_none_or(is_name)
        && !s.updated_at.is_empty()
        && s.networks.len() <= MAX_NETWORKS
        && s.networks.iter().all(|n| is_name(n))
        && [s.limits.memory_mb, s.limits.cpu_percent]
            .iter()
            .all(|l| l.is_none_or(|v| v > 0))
        && parse_compose_services(&s.name, &s.yaml, &s.env)
            .is_ok_and(|svcs| s.restart.keys().all(|k| svcs.iter().any(|x| &x.name == k)))
}

pub fn stack_folder(home: &str, stack: &str) -> String {
    format!("{home}/containers/{stack}")
}

pub fn service_container(stack: &str, service: &str) -> String {
    format!("{stack}-{service}")
}

/// The units of a stack's services, dependencies first; the first one is the primary.
pub fn stack_units(user: &str, s: &StackRecord) -> Vec<String> {
    parse_compose_services(&s.name, &s.yaml, &s.env)
        .map(|svcs| {
            svcs.iter()
                .map(|x| container_unit(user, &service_container(&s.name, &x.name)))
                .collect()
        })
        .unwrap_or_default()
}

pub fn stack_ports(s: &StackRecord) -> Vec<StackPort> {
    parse_compose_services(&s.name, &s.yaml, &s.env)
        .map(|svcs| svcs.into_iter().flat_map(|x| x.ports).collect())
        .unwrap_or_default()
}

/// The images a saved stack pulls.
pub fn stack_images(s: &StackRecord) -> Vec<String> {
    parse_compose_services(&s.name, &s.yaml, &s.env)
        .map(|svcs| svcs.into_iter().map(|x| x.image).collect())
        .unwrap_or_default()
}

/// The named volumes a saved stack keeps its data in.
pub fn stack_volumes(s: &StackRecord) -> Vec<String> {
    parse_compose_services(&s.name, &s.yaml, &s.env)
        .map(|svcs| {
            svcs.into_iter()
                .flat_map(|x| x.mounts)
                .filter(|m| m.volume)
                .map(|m| m.source)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORDPRESS: &str = "services:\n  db:\n    image: docker.io/library/mariadb:11\n    restart: always\n    environment:\n      MARIADB_PASSWORD: ${DB_PASSWORD}\n    volumes:\n      - ./database:/var/lib/mysql\n  app:\n    image: wordpress:${VERSION}\n    depends_on: [db]\n    environment:\n      - WORDPRESS_DB_HOST=127.0.0.1\n    ports:\n      - \"${BIND}:${HOST_PORT}:80\"\n    volumes:\n      - ./html:/var/www/html:U\n      - data:/data:ro\n    mem_limit: 512m\n    cpus: 0.5\nvolumes:\n  data:\n";

    #[test]
    fn yaml_subset_reads_compose_shapes_and_refuses_the_rest() {
        let v = parse_yaml("# c\nservices:\n  a:\n    command: [\"sh\", '-c', x]  # note\n    env: {A: 1, B: \"two\"}\n    list:\n    - one\n    - k: v\n      w: 2\n    text: |\n      line # kept\n\n      end\n    folded: >-\n      a\n      b\n").unwrap();
        let a = &v["services"]["a"];
        assert_eq!(a["command"], json!(["sh", "-c", "x"]));
        assert_eq!(a["env"], json!({ "A": 1, "B": "two" }));
        assert_eq!(a["list"], json!(["one", { "k": "v", "w": 2 }]));
        assert_eq!(a["text"], json!("line # kept\n\nend\n"));
        assert_eq!(a["folded"], json!("a b"));
        for bad in [
            "a: &x 1\nb: *x\n",
            "a: !!str 1\n",
            "a: 1\na: 2\n",
            "a:\n\tb: 1\n",
            "a: [1,\n  2]\n",
            "a: b: c\n",
            "a: 1\n---\nb: 2\n",
            "a: 1\n   b: 2\n",
        ] {
            assert!(parse_yaml(bad).is_err(), "{bad:?} must be refused");
        }
        for (open, close) in [("[", "]"), ("{a: ", "}")] {
            let nested = |n: usize| format!("a: {}1{}\n", open.repeat(n), close.repeat(n));
            assert!(parse_yaml(&nested(MAX_DEPTH)).is_ok());
            assert!(parse_yaml(&nested(MAX_YAML / 8)).is_err());
        }
        for (limit, mb) in [
            ("512m", Some(512)),
            ("1GB", Some(1024)),
            ("512م", None),
            ("", None),
        ] {
            assert_eq!(memory_of(Some(&json!(limit))).ok().flatten(), mb, "{limit}");
        }
    }

    #[test]
    fn compose_services_resolve_env_order_dependencies_and_qualify_images() {
        let env = "VERSION=6\nBIND=127.0.0.1\nHOST_PORT=8080\nDB_PASSWORD='s3cret'\n";
        let svcs = parse_compose_services("shop", WORDPRESS, env).unwrap();
        assert_eq!(
            svcs.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["db", "app"]
        );
        let app = &svcs[1];
        assert_eq!(app.image, "docker.io/library/wordpress:6");
        assert_eq!(
            app.ports,
            [StackPort {
                bind: "127.0.0.1".into(),
                host: 8080,
                container: 80,
                protocol: "tcp"
            }]
        );
        assert_eq!(app.mounts[1].source, "shop_data");
        assert!(app.mounts[1].volume && app.mounts[1].read_only);
        assert!(app.mounts[0].owned && !app.mounts[0].read_only && !app.mounts[1].owned);
        assert_eq!((app.memory_mb, app.cpu_percent), (Some(512), Some(50)));
        assert_eq!(svcs[0].env["MARIADB_PASSWORD"], "s3cret");
        assert_eq!(svcs[0].restart, Restart::Always);
    }

    #[test]
    fn compose_refuses_host_paths_privilege_unknown_keys_and_low_ports() {
        let env = "VERSION=6\nBIND=127.0.0.1\nHOST_PORT=8080\nDB_PASSWORD=x\n";
        for (yaml, field) in [
            (
                "services:\n  a:\n    image: nginx:1\n    privileged: true\n",
                "privileged",
            ),
            (
                "services:\n  a:\n    image: nginx:1\n    network_mode: host\n",
                "network_mode",
            ),
            (
                "services:\n  a:\n    image: nginx:1\n    cap_add: [NET_ADMIN]\n",
                "cap_add",
            ),
            (
                "services:\n  a:\n    image: nginx:1\n    volumes:\n      - /etc:/etc\n",
                "volumes",
            ),
            (
                "services:\n  a:\n    image: nginx:1\n    volumes:\n      - ./../x:/x\n",
                "volumes",
            ),
            (
                "services:\n  a:\n    image: nginx:1\n    ports:\n      - \"80:80\"\n",
                "ports",
            ),
            (
                "services:\n  a:\n    image: nginx:1\n    ports:\n      - \"10.0.0.1:8080:80\"\n",
                "ports",
            ),
            ("services:\n  a:\n    image: nginx\n", "image"),
            (
                "services:\n  a:\n    image: nginx:1\n    depends_on: [a]\n",
                "depends_on",
            ),
            ("services:\n  a:\n    image: nginx:${MISSING}\n", "env"),
            (
                "networks: {}\nservices:\n  a:\n    image: nginx:1\n",
                "networks",
            ),
        ] {
            let err = parse_compose_services("shop", yaml, env).unwrap_err();
            assert_eq!(err.detail["field"], field, "{yaml}");
        }
        assert!(parse_compose_services("shop", WORDPRESS, "VERSION=6\n").is_err());
        for forbidden in [
            "LD_PRELOAD=/home/alice/x.so",
            "LD_AUDIT=/home/alice/x.so",
            "LD_LIBRARY_PATH=/home/alice",
            "CONTAINERS_REGISTRIES_CONF=/home/alice/r.conf",
            "PATH=/home/alice/bin",
            "HOME=/home/alice/other",
            "XDG_RUNTIME_DIR=/tmp/x",
        ] {
            let yaml = format!(
                "services:\n  a:\n    image: nginx:1\n    environment:\n      - {forbidden}\n"
            );
            let saved = parse_compose_services("shop", &yaml, "").unwrap();
            let err = refuse_host_variables(&saved).unwrap_err();
            assert_eq!(err.detail["field"], "environment", "{forbidden}");
        }
        for allowed in [
            "PORT",
            "STORAGE_TYPE",
            "TZ",
            "MYSQL_USER",
            "LD_CSRF_TRUSTED_ORIGINS",
        ] {
            assert!(is_container_env_key(allowed), "{allowed}");
        }
        let big_env = format!("A={}\n", "x".repeat(16_000));
        let repeated = "$A".repeat(20);
        let bomb = format!("services:\n  a:\n    image: nginx:1\n    command: \"{repeated}\"\n");
        let bomb_err = parse_compose_services("shop", &bomb, &big_env).unwrap_err();
        assert_eq!(bomb_err.detail["field"], "yaml");
    }
}
