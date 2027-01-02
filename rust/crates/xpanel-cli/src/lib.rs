//! Native CLI client library for `xuapi` and `xwhmapi` over the `xpanel-api` AF_UNIX socket.

pub mod commands;
mod complete;
mod follow;
pub mod functions;
mod host_key;
mod import_server;

use bytes::{Buf, Bytes};
use hyper::body::{Body, Frame, Incoming, SizeHint};
use hyper::header::{HeaderName, HeaderValue};
use hyper::{Method, Request};
use hyper_util::rt::TokioIo;
use serde_json::{Map, Value, json};
use std::convert::Infallible;
use std::future::{Future, poll_fn};
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};
use thiserror::Error;
use tokio::net::UnixStream;

pub use commands::{CliCommand, XUAPI_COMMANDS, XWHMAPI_COMMANDS, commands_for, find_command};
use commands::{Take, commands_of};
pub use complete::complete;
pub use functions::{
    CliApiCommand, CliApiFunction, CliApiMethod, XUAPI_FUNCTIONS, XWHMAPI_FUNCTIONS, find_function,
    functions_for,
};

pub const EXIT_OK: i32 = 0;
pub const EXIT_USAGE: i32 = 1;
pub const EXIT_REFUSED: i32 = 2;
pub const EXIT_FAILED: i32 = 3;
/// A job the call started was stopped before it finished.
pub const EXIT_CANCELLED: i32 = 4;
/// Ctrl-C stopped following a job; the job goes on.
pub const EXIT_INTERRUPTED: i32 = 130;

pub const DEFAULT_SOCKET_DIR: &str = "/run/xpanel-api";
pub const CLI_ACT_AS_HEADER: &str = "x-xpanel-act-as";
const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{message}")]
pub struct CliUsageError {
    pub message: String,
}

impl CliUsageError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{message}")]
pub struct CliTransportError {
    pub message: String,
}

impl CliTransportError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActAsKind {
    User,
    Reseller,
}

impl ActAsKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Reseller => "reseller",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActAs {
    pub kind: ActAsKind,
    pub name: String,
}

impl ActAs {
    pub fn header_value(&self) -> String {
        format!("{}:{}", self.kind.as_str(), self.name)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CliCall {
    pub command: CliApiCommand,
    pub act_as: Option<ActAs>,
    pub method: CliApiMethod,
    /// Path with its parameters filled and, for GET, the query string.
    pub path: String,
    pub body: Option<Map<String, Value>>,
    /// Follow a job the call starts until it ends; `--no-wait` answers as soon as it started.
    pub wait: bool,
    /// Write the progress of a followed job as one JSON object a line (`--json`).
    pub json: bool,
    /// The call reads a job to follow it (`job watch`), not to answer it once.
    pub watch: bool,
}

/// A command whose names and revision are looked up before its call can be made.
#[derive(Debug, Clone, PartialEq)]
pub struct Lookup {
    command: &'static CliCommand,
    params: OrderedParams,
    /// The call as far as it is known; its path and body come from the parameters.
    call: CliCall,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CliInvocation {
    /// The whole help, or the commands of one noun.
    Help(Option<String>),
    List {
        command: CliApiCommand,
        module: Option<String>,
    },
    Call(CliCall),
    Lookup(Lookup),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliResponse {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
}

/// A terminal that can move its cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Terminal {
    pub columns: usize,
    pub color: bool,
}

pub trait CliIo {
    fn write_stdout(&mut self, bytes: &[u8]);
    fn write_stderr(&mut self, text: &str);
    fn read_stdin(&mut self) -> io::Result<String>;
    fn default_account(&self) -> Option<String>;
    /// The terminal standard error goes to, where a job's progress is redrawn in place.
    fn stderr_terminal(&self) -> Option<Terminal>;
    /// The line the reader types on the terminal after `question`; `None` when no terminal is
    /// there to ask on, so that a pipe never answers.
    fn ask(&mut self, question: &str) -> Option<String>;
}

/// Resolves the CLI persona (`xuapi` or `xwhmapi`) from `XPANEL_CLI_COMMAND` or `argv[0]` basename.
///
/// Returns the command and the slice of arguments belonging to the invocation.
pub fn resolve_command<'a>(
    arg0: Option<&str>,
    args: &'a [String],
    env_command: Option<&str>,
) -> Result<(CliApiCommand, &'a [String]), CliUsageError> {
    if let Some(raw) = env_command.filter(|s| !s.is_empty()) {
        let cmd = CliApiCommand::parse_name(raw)
            .ok_or_else(|| CliUsageError::new("usage: xuapi|xwhmapi [arguments]"))?;
        return Ok((cmd, args));
    }
    if let Some(base) = arg0
        .and_then(|p| Path::new(p).file_name())
        .and_then(|s| s.to_str())
        && let Some(cmd) = CliApiCommand::parse_name(base)
    {
        return Ok((cmd, args));
    }
    if let Some(first) = args.first()
        && let Some(cmd) = CliApiCommand::parse_name(first)
    {
        return Ok((cmd, &args[1..]));
    }
    Err(CliUsageError::new("usage: xuapi|xwhmapi [arguments]"))
}

pub fn socket_path_for(command: CliApiCommand, socket_dir_override: Option<&str>) -> PathBuf {
    let dir = socket_dir_override
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_SOCKET_DIR);
    Path::new(dir).join(format!("{}.sock", command.as_str()))
}

pub fn help_text(command: CliApiCommand) -> String {
    let cmd = command.as_str();
    let usage_line = match command {
        CliApiCommand::Xuapi => {
            "Usage: xuapi [--user=<account>] <Module> <function> [key=value | key:=<json> | key=@-] ..."
        }
        CliApiCommand::Xwhmapi => {
            "Usage: xwhmapi [--reseller=<name>] <Module> <function> [key=value | key:=<json> | key=@-] ..."
        }
    };
    let description = match command {
        CliApiCommand::Xuapi => {
            "Runs an account API function as the calling hosting account. Root names the account with --user."
        }
        CliApiCommand::Xwhmapi => {
            "Runs a server API function as root. Root may act as a reseller with --reseller."
        }
    };
    let mut lines = vec![
        usage_line.to_string(),
        format!("       {cmd} [options] <METHOD> <path> [params]"),
        format!("       {cmd} [options] list [<Module>]"),
    ];
    if !commands_for(command).is_empty() {
        lines.push(format!(
            "       {cmd} [options] <noun> <verb> [<target>] [params]"
        ));
    }
    lines.extend([String::new(), description.to_string(), String::new()]);
    let all: Vec<_> = commands_for(command).iter().collect();
    if !all.is_empty() {
        lines.push("Commands:".to_string());
        lines.extend(commands_help(&all));
        lines.push(String::new());
    }
    lines.extend([
        "A target may be a name or an id. <noun> --help lists the commands of one noun; list shows every other function.".to_string(),
        "key=value sends a string, key:=<json> a JSON value, key=@- one value read from standard input.".to_string(),
        "Passwords, passphrases, secrets, tokens, hashes and private, API, access or signing keys are accepted only through key=@-; settings about them, such as passwordAuth, are not.".to_string(),
        "A call that starts a backup, restore or other job waits for it and shows its progress on standard error: a list of steps with times on a terminal, one line a step otherwise. NO_COLOR switches the colors off.".to_string(),
        "--no-wait answers as soon as the job started; --json writes the progress as one JSON object a line on standard output, then the result.".to_string(),
        "Ctrl-C stops following, not the job: job watch <id> follows it again, job stop <id> stops it where it can stop safely.".to_string(),
        "Output is one JSON document; import server ends with a table, or with one JSON document with --json. Exit status: 0 done, 1 usage error, 2 refused by the API, 3 API failure or unreachable, 4 the job was stopped before it finished, 130 Ctrl-C stopped following.".to_string(),
    ]);
    lines.join("\n")
}

fn commands_help(commands: &[&CliCommand]) -> Vec<String> {
    let usage = |c: &CliCommand| match c.target {
        Some(t) => format!("{} {} <{}>", c.noun, c.verb, t.trim_end_matches("[]")),
        None => format!("{} {}", c.noun, c.verb),
    };
    let width = commands.iter().map(|c| usage(c).len()).max().unwrap_or(0);
    commands
        .iter()
        .map(|c| format!("  {:width$}  {}", usage(c), c.summary))
        .collect()
}

pub fn list_functions(
    command: CliApiCommand,
    module: Option<&str>,
) -> Result<String, CliUsageError> {
    let rows: Vec<String> = functions_for(command)
        .iter()
        .filter(|entry| module.is_none_or(|m| entry.module == m))
        .map(|entry| {
            format!(
                "{} {}\t{} {}",
                entry.module,
                entry.fn_name,
                entry.method.as_str(),
                entry.path
            )
        })
        .collect();
    if rows.is_empty() {
        return Err(CliUsageError::new(format!(
            "no functions in module {}",
            module.unwrap_or("")
        )));
    }
    Ok(rows.join("\n"))
}

fn is_valid_act_as_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
}

fn is_valid_param_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    !bytes.is_empty()
        && (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'.' || *b == b'-')
}

/// Last words that name a secret value.
const SECRET_WORDS: [&str; 12] = [
    "pass",
    "passwd",
    "password",
    "passwords",
    "passphrase",
    "pwd",
    "secret",
    "secrets",
    "token",
    "tokens",
    "hash",
    "hashes",
];

/// Words that make a following `key` a secret one.
const SECRET_KEY_KINDS: [&str; 8] = [
    "private", "secret", "api", "access", "signing", "pass", "account", "recovery",
];

/// Splits a parameter name into lowercase words at `_`, `-`, `.` and camel-case humps.
fn key_words(key: &str) -> Vec<String> {
    let chars: Vec<char> = key.chars().collect();
    let mut words = vec![String::new()];
    for (i, &c) in chars.iter().enumerate() {
        if matches!(c, '_' | '-' | '.') {
            words.push(String::new());
            continue;
        }
        let hump = c.is_ascii_uppercase()
            && i > 0
            && (chars[i - 1].is_ascii_lowercase()
                || chars[i - 1].is_ascii_digit()
                || (chars[i - 1].is_ascii_uppercase()
                    && chars.get(i + 1).is_some_and(char::is_ascii_lowercase)));
        if hump {
            words.push(String::new());
        }
        if let Some(word) = words.last_mut() {
            word.push(c.to_ascii_lowercase());
        }
    }
    words.retain(|w| !w.is_empty());
    words
}

/// A parameter holds a secret when its last word names one: a password, passphrase, secret,
/// token or hash (`newPassword`, `apiToken`, `password_hash`), or a private, secret, API, access
/// or signing key (`privateKey`). A name that only starts with such a word is a setting about it
/// (`passwordAuth`, `tokenTtl`, `secretPresent`).
pub fn is_secret_key(key: &str) -> bool {
    match key_words(key).as_slice() {
        [.., last] if SECRET_WORDS.contains(&last.as_str()) => true,
        [.., kind, last] => {
            (last == "key" || last == "keys") && SECRET_KEY_KINDS.contains(&kind.as_str())
        }
        _ => false,
    }
}

fn parse_param<F>(arg: &str, read_stdin: &mut F) -> Result<(String, Value), CliUsageError>
where
    F: FnMut() -> Result<String, CliUsageError>,
{
    let Some(eq_pos) = arg.find('=') else {
        return Err(CliUsageError::new(format!(
            "parameter \"{arg}\" must be key=value, key:=<json> or key=@-"
        )));
    };
    let lhs = &arg[..eq_pos];
    let raw = &arg[eq_pos + 1..];
    let (typed, key) = if let Some(stripped) = lhs.strip_suffix(':') {
        (true, stripped)
    } else {
        (false, lhs)
    };
    if !is_valid_param_key(key) {
        return Err(CliUsageError::new(format!(
            "parameter \"{arg}\" must be key=value, key:=<json> or key=@-"
        )));
    }
    if raw == "@-" {
        let value = read_stdin()?;
        if !typed {
            return Ok((key.to_string(), Value::String(value)));
        }
        return serde_json::from_str::<Value>(&value)
            .map(|parsed| (key.to_string(), parsed))
            .map_err(|_| {
                CliUsageError::new(format!("standard input for {key} is not valid JSON"))
            });
    }
    if is_secret_key(key) {
        return Err(CliUsageError::new(format!(
            "{key} must not appear on the command line; pass it as {key}{}=@- on standard input",
            if typed { ":" } else { "" }
        )));
    }
    if !typed {
        return Ok((key.to_string(), Value::String(raw.to_string())));
    }
    serde_json::from_str::<Value>(raw)
        .map(|parsed| (key.to_string(), parsed))
        .map_err(|_| CliUsageError::new(format!("{key}:= needs a JSON value")))
}

#[derive(Debug, Clone, PartialEq)]
struct OrderedParams {
    entries: Vec<(String, Value)>,
}

impl OrderedParams {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    fn insert(&mut self, key: String, value: Value) {
        if let Some((_, existing)) = self.entries.iter_mut().find(|(k, _)| k == &key) {
            *existing = value;
        } else {
            self.entries.push((key, value));
        }
    }

    /// Sets `outer.inner` inside the object `outer`, any other key as it is.
    fn put(&mut self, key: &str, value: Value) {
        match key.split_once('.') {
            Some((outer, inner)) => {
                let mut object = self.take(outer).unwrap_or_else(|| json!({}));
                object[inner] = value;
                self.insert(outer.to_string(), object);
            }
            None => self.insert(key.to_string(), value),
        }
    }

    fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    fn get(&self, key: &str) -> Option<&Value> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    fn take(&mut self, key: &str) -> Option<Value> {
        let idx = self.entries.iter().position(|(k, _)| k == key)?;
        Some(self.entries.remove(idx).1)
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn has_forbidden_path_syntax(path: &str) -> bool {
    path.contains('?') || path.contains('#') || path.split('/').any(|seg| seg == "." || seg == "..")
}

/// Encodes a path component identically to ECMAScript `encodeURIComponent`.
fn encode_uri_component(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        let unescaped = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if unescaped {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// The segments of a value for `{*name}`, which takes the rest of the address with its slashes.
fn encode_rest_of_path(name: &str, value: &str) -> Result<String, CliUsageError> {
    if value.split('/').any(|seg| matches!(seg, "" | "." | "..")) {
        return Err(CliUsageError::new(format!(
            "{name} is the rest of the address, such as {name}=first/second"
        )));
    }
    let segments: Vec<String> = value.split('/').map(encode_uri_component).collect();
    Ok(segments.join("/"))
}

/// Encodes a query key or value identically to WHATWG `URLSearchParams`.
fn encode_query_component(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b == b' ' {
            out.push('+');
        } else if b.is_ascii_alphanumeric() || matches!(b, b'*' | b'-' | b'.' | b'_') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn substitute_path_placeholders(
    template: &str,
    command: CliApiCommand,
    act_as: Option<&ActAs>,
    params: &mut OrderedParams,
    default_account: &mut dyn FnMut() -> Option<String>,
) -> Result<String, CliUsageError> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open_idx) = rest.find('{') {
        out.push_str(&rest[..open_idx]);
        let after_open = &rest[open_idx + 1..];
        if let Some(close_idx) = after_open.find('}') {
            let name = &after_open[..close_idx];
            let (rest_of_path, name) = name
                .strip_prefix('*')
                .map_or((false, name), |name| (true, name));
            if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                let mut value = params.take(name);
                if value.is_none()
                    && command == CliApiCommand::Xuapi
                    && (name == "account" || name == "username")
                {
                    let fallback = match act_as {
                        Some(a) => Some(a.name.clone()),
                        None => default_account(),
                    };
                    value = fallback.map(Value::String);
                }
                match value {
                    Some(Value::String(s)) if !s.is_empty() => {
                        out.push_str(&if rest_of_path {
                            encode_rest_of_path(name, &s)?
                        } else {
                            encode_uri_component(&s)
                        });
                    }
                    _ => {
                        return Err(CliUsageError::new(format!("{name}=<value> is required")));
                    }
                }
                rest = &after_open[close_idx + 1..];
                continue;
            }
        }
        out.push('{');
        rest = after_open;
    }
    out.push_str(rest);
    Ok(out)
}

/// Parses everything after the command name. `io.read_stdin()` is called at most once.
pub fn parse_cli_args<I: CliIo + ?Sized>(
    command: CliApiCommand,
    argv: &[String],
    io: &mut I,
) -> Result<CliInvocation, CliUsageError> {
    let mut act_as: Option<ActAs> = None;
    let mut rest: Vec<&str> = Vec::new();
    let mut wait = true;
    let mut json = false;
    let mut params = OrderedParams::new();

    let mut words = argv.iter();
    while let Some(arg) = words.next() {
        if arg == "--help" || arg == "-h" {
            let noun = rest
                .first()
                .filter(|noun| !commands_of(command, noun).is_empty());
            return Ok(CliInvocation::Help(noun.map(ToString::to_string)));
        }
        if arg == "--no-wait" {
            wait = false;
        } else if arg == "--json" {
            json = true;
        } else if let Some(name) = arg.strip_prefix("--user=") {
            if command != CliApiCommand::Xuapi {
                return Err(CliUsageError::new(format!(
                    "--user is not an option of {}",
                    command.as_str()
                )));
            }
            if act_as.is_some() {
                return Err(CliUsageError::new("--user may be given once"));
            }
            if !is_valid_act_as_name(name) {
                return Err(CliUsageError::new("--user needs a valid name"));
            }
            act_as = Some(ActAs {
                kind: ActAsKind::User,
                name: name.to_string(),
            });
        } else if let Some(name) = arg.strip_prefix("--reseller=") {
            if command != CliApiCommand::Xwhmapi {
                return Err(CliUsageError::new(format!(
                    "--reseller is not an option of {}",
                    command.as_str()
                )));
            }
            if act_as.is_some() {
                return Err(CliUsageError::new("--reseller may be given once"));
            }
            if !is_valid_act_as_name(name) {
                return Err(CliUsageError::new("--reseller needs a valid name"));
            }
            act_as = Some(ActAs {
                kind: ActAsKind::Reseller,
                name: name.to_string(),
            });
        } else if arg.starts_with("--") {
            let moves_server = find_command(
                command,
                rest.first().unwrap_or(&""),
                rest.get(1).unwrap_or(&""),
            )
            .is_some_and(commands::moves_server);
            if !moves_server || !import_server::take_option(arg, &mut words, &mut params)? {
                return Err(CliUsageError::new(format!("unknown option {arg}")));
            }
        } else {
            rest.push(arg);
        }
    }

    if rest.is_empty() {
        return Ok(CliInvocation::Help(None));
    }
    if rest[0] == "list" {
        if rest.len() > 2 {
            return Err(CliUsageError::new(format!(
                "usage: {} list [<Module>]",
                command.as_str()
            )));
        }
        return Ok(CliInvocation::List {
            command,
            module: rest.get(1).map(|s| (*s).to_string()),
        });
    }
    if rest.len() < 2 {
        if !commands_of(command, rest[0]).is_empty() {
            return Ok(CliInvocation::Help(Some(rest[0].to_string())));
        }
        let cmd = command.as_str();
        return Err(CliUsageError::new(format!(
            "usage: {cmd} <Module> <function> [params] or {cmd} <METHOD> <path> [params]"
        )));
    }

    // A command's bare word after the verb is its target; key=value pairs follow.
    let shortcut = find_command(command, rest[0], rest[1]);
    let target = shortcut
        .and_then(|cmd| cmd.target)
        .zip(rest.get(2).copied().filter(|word| !word.contains('=')));
    let first_param = if target.is_some() { 3 } else { 2 };

    let mut stdin_used = false;
    for arg in &rest[first_param..] {
        let mut read_once = || -> Result<String, CliUsageError> {
            if stdin_used {
                return Err(CliUsageError::new(
                    "only one parameter may read standard input",
                ));
            }
            stdin_used = true;
            let mut content = io.read_stdin().map_err(|err| {
                CliUsageError::new(format!("failed to read standard input: {err}"))
            })?;
            if content.ends_with('\n') {
                content.pop();
                if content.ends_with('\r') {
                    content.pop();
                }
            }
            Ok(content)
        };
        let (k, v) = parse_param(arg, &mut read_once)?;
        params.insert(k, v);
    }

    if let Some(cmd) = shortcut {
        if let Some((key, word)) = target {
            match key.strip_suffix("[]") {
                Some(list) => params.insert(list.to_string(), Value::Array(vec![word.into()])),
                None => params.insert(key.to_string(), word.into()),
            }
        }
        for (key, json) in cmd.defaults {
            if !params.has(key) {
                let value = serde_json::from_str(json).expect("command defaults are JSON");
                params.insert((*key).to_string(), value);
            }
        }
    }

    let (method, template) = if let Some(cmd) = shortcut {
        (cmd.method, cmd.path.to_string())
    } else if let Some(m) = CliApiMethod::parse(rest[0]) {
        let raw_path = rest[1];
        let templ = if raw_path.starts_with("/api/") {
            raw_path.to_string()
        } else {
            format!("/api/{}", raw_path.trim_start_matches('/'))
        };
        if has_forbidden_path_syntax(&templ) {
            return Err(CliUsageError::new(
                "the path takes no query, fragment or dot segment; pass parameters as key=value",
            ));
        }
        (m, templ)
    } else {
        let found = find_function(command, rest[0], rest[1]).ok_or_else(|| {
            let commands = commands_of(command, rest[0]);
            if !commands.is_empty() {
                return CliUsageError::new(format!(
                    "unknown command {} {}; the commands are:\n{}",
                    rest[0],
                    rest[1],
                    commands_help(&commands).join("\n")
                ));
            }
            CliUsageError::new(format!(
                "unknown function {} {}; run {} list {}",
                rest[0],
                rest[1],
                command.as_str(),
                rest[0]
            ))
        })?;
        (found.method, found.path.to_string())
    };

    let call = CliCall {
        command,
        act_as,
        method,
        path: template,
        body: None,
        wait,
        json,
        watch: shortcut.is_some_and(commands::follows_job),
    };
    match shortcut {
        Some(command) if !command.takes.is_empty() => Ok(CliInvocation::Lookup(Lookup {
            command,
            params,
            call,
        })),
        _ => fill_call(call, params, io).map(CliInvocation::Call),
    }
}

/// Puts the parameters into the call: its path first, then the query of a GET or the body.
fn fill_call<I: CliIo + ?Sized>(
    mut call: CliCall,
    mut params: OrderedParams,
    io: &I,
) -> Result<CliCall, CliUsageError> {
    call.path = substitute_path_placeholders(
        &call.path,
        call.command,
        call.act_as.as_ref(),
        &mut params,
        &mut || io.default_account(),
    )?;
    if params.is_empty() {
        return Ok(call);
    }
    if call.method == CliApiMethod::Get {
        let query: Vec<String> = params
            .entries
            .iter()
            .map(|(key, value)| {
                let value = match value {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                format!(
                    "{}={}",
                    encode_query_component(key),
                    encode_query_component(&value)
                )
            })
            .collect();
        call.path = format!("{}?{}", call.path, query.join("&"));
    } else {
        call.body = Some(params.entries.into_iter().collect());
    }
    Ok(call)
}

/// Why a command stopped before its own call.
enum Stopped {
    Usage(CliUsageError),
    /// The answer of a read it needed, which the API refused.
    Answer(CliResponse),
    Transport(CliTransportError),
}

impl From<CliUsageError> for Stopped {
    fn from(err: CliUsageError) -> Self {
        Self::Usage(err)
    }
}

/// What the API answers to `call`; a refusal stops the command with that answer.
async fn send<T, Fut>(transport: &mut T, call: CliCall) -> Result<Value, Stopped>
where
    T: FnMut(CliCall) -> Fut,
    Fut: Future<Output = Result<CliResponse, CliTransportError>>,
{
    let answer = transport(call).await.map_err(Stopped::Transport)?;
    if !(200..300).contains(&answer.status) {
        return Err(Stopped::Answer(answer));
    }
    serde_json::from_slice(&answer.body)
        .map_err(|err| Stopped::Transport(CliTransportError::new(err.to_string())))
}

/// Adds every setting of the object at `pointer` that was not given, as it is saved.
fn keep_saved(
    command: &CliCommand,
    params: &mut OrderedParams,
    answer: &Value,
    from: &str,
    pointer: &str,
) -> Result<(), CliUsageError> {
    let saved = answer
        .pointer(pointer)
        .and_then(Value::as_object)
        .ok_or_else(|| CliUsageError::new(format!("{from} has no {pointer} now")))?;
    let names = || saved.keys().cloned().collect::<Vec<_>>().join(", ");
    let (noun, verb) = (command.noun, command.verb);
    let keys = params.entries.iter().map(|(key, _)| key);
    let given: Vec<&String> = keys.filter(|key| *key != "expectedRevision").collect();
    if given.is_empty() {
        return Err(CliUsageError::new(format!(
            "{noun} {verb} changes one or more of {}",
            names()
        )));
    }
    if let Some(other) = given.iter().find(|key| !saved.contains_key(**key)) {
        return Err(CliUsageError::new(format!(
            "{noun} {verb} has no setting {other}; it has {}",
            names()
        )));
    }
    for (key, value) in saved {
        if !params.has(key) {
            params.insert(key.clone(), value.clone());
        }
    }
    Ok(())
}

/// Looks up what the command [`Take`]s and answers its call with the parameters it is filled with.
async fn look_up<I, T, Fut>(
    lookup: Lookup,
    io: &mut I,
    transport: &mut T,
) -> Result<(CliCall, OrderedParams), Stopped>
where
    I: CliIo + ?Sized,
    T: FnMut(CliCall) -> Fut,
    Fut: Future<Output = Result<CliResponse, CliTransportError>>,
{
    let Lookup {
        command,
        mut params,
        call,
    } = lookup;
    for take in command.takes {
        // A lookup reads as whoever makes the call.
        let mut read = async |method: CliApiMethod, from: &str, params: &OrderedParams| {
            let path = substitute_path_placeholders(
                from,
                call.command,
                call.act_as.as_ref(),
                &mut params.clone(),
                &mut || None,
            )?;
            let read = CliCall {
                method,
                path,
                ..call.clone()
            };
            send(transport, read).await
        };
        match *take {
            Take::As { given, sent } => {
                if let Some(value) = params.take(given) {
                    params.put(sent, value);
                } else if command.target == Some(given) && !params.has(sent) {
                    return Err(CliUsageError::new(format!("{given}=<value> is required")).into());
                }
            }
            Take::Entry {
                given,
                sent,
                from,
                list,
                by,
                also,
            } => {
                let Some(name) = params.take(given) else {
                    if command.target == Some(given) && !params.has(sent) {
                        return Err(
                            CliUsageError::new(format!("{given}=<value> is required")).into()
                        );
                    }
                    continue;
                };
                let answer = read(CliApiMethod::Get, from, &params).await?;
                let rows = answer.pointer(list).unwrap_or(&Value::Null);
                // An account that was deleted and imported again has a record of each import.
                let made: Value = rows
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|row| command.imported_account && row["createdAccountId"].is_string())
                    .cloned()
                    .collect();
                let entry = find_entry(&made, given, &name, by)
                    .or_else(|_| find_entry(rows, given, &name, by))?;
                params.put(sent, entry["id"].clone());
                for (key, pointer) in also {
                    if let Some(value) = entry.pointer(pointer).filter(|_| !params.has(key)) {
                        params.insert((*key).to_string(), value.clone());
                    }
                }
            }
            Take::Read {
                sent,
                method,
                from,
                pointer,
            } => {
                if !params.has(sent) {
                    let answer = read(method, from, &params).await?;
                    let value = answer
                        .pointer(pointer)
                        .filter(|value| !value.is_null())
                        .ok_or_else(|| {
                            CliUsageError::new(format!("{from} has no {pointer} now"))
                        })?;
                    params.insert(sent.to_string(), value.clone());
                }
            }
            Take::Saved { from, pointer } => {
                let answer = read(CliApiMethod::Get, from, &params).await?;
                keep_saved(command, &mut params, &answer, from, pointer)?;
            }
            Take::Policy {
                from,
                pointer,
                revision,
            } => {
                let answer = read(CliApiMethod::Get, from, &params).await?;
                keep_saved(command, &mut params, &answer, from, pointer)?;
                let given = params.take("expectedRevision");
                let policy: serde_json::Map<String, Value> = params.entries.drain(..).collect();
                params.insert("policy".to_owned(), Value::Object(policy));
                let read_with = answer.pointer(revision).cloned().unwrap_or(Value::Null);
                params.insert("expectedRevision".to_owned(), given.unwrap_or(read_with));
            }
            Take::Password => {
                let given = |(key, value): &(String, Value)| {
                    key == "password" && value.as_str().is_some_and(|v| !v.is_empty())
                };
                if !params.entries.iter().any(given) {
                    return Err(CliUsageError::new(
                        "give the new password on standard input: password=@-",
                    )
                    .into());
                }
            }
            Take::HostKey => host_key::confirm(&call, &mut params, io, transport).await?,
            Take::Review => {
                if !params.has("reviewDigest") {
                    let unconfirmed = fill_call(call.clone(), params.clone(), io)?;
                    let review = send(transport, unconfirmed).await?;
                    params.insert("reviewDigest".to_owned(), review["digest"].clone());
                }
            }
        }
    }
    Ok((call, params))
}

/// The one entry with this id, or with this value at one of the pointers `by`. A server saved under
/// `whm.<server>`, a name that leads to its xWHM, answers to the server's own name too.
fn find_entry<'a>(
    list: &'a Value,
    given: &str,
    name: &Value,
    by: &[&str],
) -> Result<&'a Value, CliUsageError> {
    let rows = list.as_array().map_or(&[][..], Vec::as_slice);
    if let Some(row) = rows.iter().find(|row| &row["id"] == name) {
        return Ok(row);
    }
    let is_named = |row: &Value, pointer: &str| {
        row.pointer(pointer).is_some_and(|value| {
            value == name
                || pointer.ends_with("/hostname")
                    && value
                        .as_str()
                        .and_then(|v| v.strip_prefix("whm."))
                        .is_some_and(|server| name == server)
        })
    };
    let found: Vec<&Value> = rows
        .iter()
        .filter(|row| by.iter().any(|pointer| is_named(row, pointer)))
        .collect();
    let shown = name
        .as_str()
        .map_or_else(|| name.to_string(), str::to_owned);
    match found[..] {
        [row] => Ok(row),
        [] => Err(CliUsageError::new(format!("no {given} is named {shown}"))),
        _ => {
            let ids: Vec<&str> = found.iter().filter_map(|row| row["id"].as_str()).collect();
            Err(CliUsageError::new(format!(
                "{} entries are named {shown}; give the id of one: {}",
                found.len(),
                ids.join(", ")
            )))
        }
    }
}

struct BytesBody {
    data: Option<Bytes>,
}

impl BytesBody {
    fn new(bytes: Bytes) -> Self {
        if bytes.is_empty() {
            Self { data: None }
        } else {
            Self { data: Some(bytes) }
        }
    }

    fn empty() -> Self {
        Self { data: None }
    }
}

impl Body for BytesBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match self.data.take() {
            Some(bytes) => Poll::Ready(Some(Ok(Frame::data(bytes)))),
            None => Poll::Ready(None),
        }
    }

    fn is_end_stream(&self) -> bool {
        self.data.is_none()
    }

    fn size_hint(&self) -> SizeHint {
        let len = self.data.as_ref().map_or(0, Bytes::remaining) as u64;
        SizeHint::with_exact(len)
    }
}

async fn read_incoming_body(mut body: Incoming) -> Result<Vec<u8>, CliTransportError> {
    let mut out = Vec::new();
    while let Some(frame_res) = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
        let frame = frame_res
            .map_err(|err| CliTransportError::new(format!("failed to read response: {err}")))?;
        if let Ok(chunk) = frame.into_data() {
            if out.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                return Err(CliTransportError::new(
                    "response body exceeds transport limit",
                ));
            }
            out.extend_from_slice(&chunk);
        }
    }
    Ok(out)
}

/// Sends one HTTP/1.1 request over the local AF_UNIX socket of the running API service.
pub async fn send_unix_http_request(
    socket_path: &Path,
    call: &CliCall,
) -> Result<CliResponse, CliTransportError> {
    let stream = UnixStream::connect(socket_path)
        .await
        .map_err(|err| CliTransportError::new(err.to_string()))?;
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(|err| CliTransportError::new(err.to_string()))?;

    tokio::spawn(async move {
        let _ = conn.await;
    });

    let method = Method::from_bytes(call.method.as_str().as_bytes())
        .map_err(|err| CliTransportError::new(err.to_string()))?;

    let mut builder = Request::builder()
        .method(method)
        .uri(&call.path)
        .header("host", "localhost")
        .header("connection", "close")
        .header("accept", "application/json");

    if let Some(act_as) = &call.act_as {
        let val = HeaderValue::from_str(&act_as.header_value())
            .map_err(|err| CliTransportError::new(err.to_string()))?;
        builder = builder.header(HeaderName::from_static(CLI_ACT_AS_HEADER), val);
    }

    let req_body = if let Some(body_map) = &call.body {
        let encoded = serde_json::to_vec(&Value::Object(body_map.clone()))
            .map_err(|err| CliTransportError::new(err.to_string()))?;
        builder = builder
            .header("content-type", "application/json")
            .header("content-length", encoded.len().to_string());
        BytesBody::new(Bytes::from(encoded))
    } else {
        BytesBody::empty()
    };

    let req = builder
        .body(req_body)
        .map_err(|err| CliTransportError::new(err.to_string()))?;

    let resp = sender
        .send_request(req)
        .await
        .map_err(|err| CliTransportError::new(err.to_string()))?;

    let status = resp.status().as_u16();
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let body = read_incoming_body(resp.into_body()).await?;

    Ok(CliResponse {
        status,
        content_type,
        body,
    })
}

fn is_json_content_type(content_type: &str) -> bool {
    let lower = content_type.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("application/problem+json") {
        r
    } else if let Some(r) = lower.strip_prefix("application/json") {
        r
    } else {
        return false;
    };
    rest.is_empty()
        || rest
            .as_bytes()
            .first()
            .is_some_and(|b| !b.is_ascii_alphanumeric() && *b != b'_')
}

/// Runs one invocation against an arbitrary async transport and returns the exit status.
pub async fn run_cli_api<I, T, Fut>(
    command: CliApiCommand,
    argv: &[String],
    io: &mut I,
    transport: T,
) -> i32
where
    I: CliIo + ?Sized,
    T: FnMut(CliCall) -> Fut,
    Fut: Future<Output = Result<CliResponse, CliTransportError>>,
{
    let mut transport = transport;
    let mut interrupt = std::pin::pin!(tokio::signal::ctrl_c());
    let call = {
        let parsed = parse_cli_args(command, argv, io);
        match parsed {
            Ok(CliInvocation::Help(noun)) => {
                let text = match noun {
                    Some(noun) => commands_help(&commands_of(command, &noun)).join("\n"),
                    None => help_text(command),
                };
                io.write_stdout(format!("{text}\n").as_bytes());
                return EXIT_OK;
            }
            Ok(CliInvocation::List { command, module }) => {
                match list_functions(command, module.as_deref()) {
                    Ok(listing) => {
                        let text = format!("{listing}\n");
                        io.write_stdout(text.as_bytes());
                        return EXIT_OK;
                    }
                    Err(err) => {
                        io.write_stderr(&format!("{}: {}\n", command.as_str(), err.message));
                        return EXIT_USAGE;
                    }
                }
            }
            Ok(CliInvocation::Call(call)) => Ok(call),
            Ok(CliInvocation::Lookup(lookup)) if commands::moves_server(lookup.command) => {
                match import_server::run(lookup, io, &mut transport, interrupt.as_mut()).await {
                    Ok(exit) => return exit,
                    Err(stopped) => Err(stopped),
                }
            }
            Ok(CliInvocation::Lookup(lookup)) => look_up(lookup, io, &mut transport)
                .await
                .and_then(|(call, params)| Ok(fill_call(call, params, io)?)),
            Err(err) => Err(err.into()),
        }
    };

    let (call, answer) = match call {
        Ok(call) => {
            let answer = transport(call.clone()).await;
            (Some(call), answer.map_err(Stopped::Transport))
        }
        Err(Stopped::Answer(answer)) => (None, Ok(answer)),
        Err(stopped) => (None, Err(stopped)),
    };
    let response = match answer {
        Ok(response) | Err(Stopped::Answer(response)) => response,
        Err(Stopped::Usage(err)) => {
            io.write_stderr(&format!("{}: {}\n", command.as_str(), err.message));
            return EXIT_USAGE;
        }
        Err(Stopped::Transport(err)) => {
            io.write_stderr(&format!(
                "{}: the xPanel API service is unreachable: {}; xpanel-ctl doctor, run as root, says why\n",
                command.as_str(),
                err.message
            ));
            return EXIT_FAILED;
        }
    };

    let exit = if (200..300).contains(&response.status) {
        EXIT_OK
    } else if (400..500).contains(&response.status) {
        EXIT_REFUSED
    } else {
        EXIT_FAILED
    };

    if !is_json_content_type(&response.content_type) {
        io.write_stdout(&response.body);
        let ct = if response.content_type.is_empty() {
            "without content type"
        } else {
            &response.content_type
        };
        io.write_stderr(&format!(
            "{}: HTTP {} {}\n",
            command.as_str(),
            response.status,
            ct
        ));
        return exit;
    }

    let text = String::from_utf8_lossy(&response.body);
    let parsed: Value = if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or_else(|_| Value::String(text.into_owned()))
    };
    if let Some(call) = call.filter(|call| {
        call.wait
            && (follow::started_job(response.status, &parsed) || follow::watched_job(call, &parsed))
    }) {
        return follow::follow(&call, parsed, io, &mut transport, interrupt).await;
    }
    let key_changed = host_key::is_refused(response.status, &parsed);

    let mut wrapper = Map::new();
    wrapper.insert("status".to_string(), Value::from(response.status));
    let payload_key = if exit == EXIT_OK { "data" } else { "error" };
    wrapper.insert(payload_key.to_string(), parsed);

    let formatted =
        serde_json::to_string_pretty(&Value::Object(wrapper)).unwrap_or_else(|_| "{}".to_string());
    io.write_stdout(formatted.as_bytes());
    io.write_stdout(b"\n");
    if key_changed {
        io.write_stderr(&format!("{}: {}\n", command.as_str(), host_key::CHANGED));
    }
    exit
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use hyper::service::service_fn;
    use serde_json::json;
    use std::collections::{HashMap, HashSet};
    use std::sync::{Arc, Mutex};
    use tokio::net::UnixListener;

    pub(crate) struct MockIo {
        stdin_data: Option<String>,
        account: Option<String>,
        stdout: Vec<u8>,
        pub(crate) stderr: String,
        terminal: bool,
        /// What the reader types on the terminal; `None` without one.
        pub(crate) typed: Option<&'static str>,
    }

    impl MockIo {
        pub(crate) fn new(stdin_data: Option<&str>, account: Option<&str>) -> Self {
            Self {
                stdin_data: stdin_data.map(ToString::to_string),
                account: account.map(ToString::to_string),
                stdout: Vec::new(),
                stderr: String::new(),
                terminal: false,
                typed: None,
            }
        }

        pub(crate) fn stdout_str(&self) -> String {
            String::from_utf8_lossy(&self.stdout).into_owned()
        }
    }

    impl CliIo for MockIo {
        fn write_stdout(&mut self, bytes: &[u8]) {
            self.stdout.extend_from_slice(bytes);
        }

        fn write_stderr(&mut self, text: &str) {
            self.stderr.push_str(text);
        }

        fn read_stdin(&mut self) -> io::Result<String> {
            match &self.stdin_data {
                Some(data) => Ok(data.clone()),
                None => panic!("stdin must not be read"),
            }
        }

        fn default_account(&self) -> Option<String> {
            self.account.clone()
        }

        fn stderr_terminal(&self) -> Option<Terminal> {
            self.terminal.then_some(Terminal {
                columns: 80,
                color: false,
            })
        }

        fn ask(&mut self, question: &str) -> Option<String> {
            let typed = self.typed?;
            self.stderr.push_str(question);
            Some(format!("{typed}\n"))
        }
    }

    pub(crate) fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_string()).collect()
    }

    fn parse_call(
        command: CliApiCommand,
        argv: &[&str],
        stdin: Option<&str>,
    ) -> Result<CliCall, CliUsageError> {
        let mut io = MockIo::new(stdin, Some("alice"));
        match parse_cli_args(command, &s(argv), &mut io)? {
            CliInvocation::Call(c) => Ok(c),
            other => panic!("expected call, got {other:?}"),
        }
    }

    type Answer = std::future::Ready<Result<CliResponse, CliTransportError>>;

    /// A transport that answers each call with the next reply and keeps the paths it was asked.
    fn replies(
        answers: Vec<(u16, Value)>,
    ) -> (Arc<Mutex<Vec<String>>>, impl FnMut(CliCall) -> Answer) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let mut answers = answers.into_iter();
        let transport = move |call: CliCall| {
            log.lock()
                .unwrap()
                .push(format!("{} {}", call.method.as_str(), call.path));
            let (status, body) = answers.next().expect("no more replies");
            std::future::ready(Ok(CliResponse {
                status,
                content_type: "application/json".to_string(),
                body: body.to_string().into_bytes(),
            }))
        };
        (seen, transport)
    }

    fn backup_job(status: &str, extra: Value) -> Value {
        let mut job = json!({
            "id": "6f1f5c3e-8f7a-4a43-9a52-2f7f0c7b6a11",
            "kind": "backup.account",
            "status": status,
            "summary": "Back up alice",
            "meter": { "phase": "archive", "bytes": 2048, "steps": [] },
        });
        if let (Some(job), Value::Object(extra)) = (job.as_object_mut(), extra) {
            job.extend(extra);
        }
        json!({ "job": job })
    }

    #[tokio::test]
    async fn a_started_job_is_followed_to_its_result() {
        let (seen, transport) = replies(vec![
            (202, backup_job("running", json!({}))),
            (
                200,
                backup_job(
                    "succeeded",
                    json!({ "result": { "backup": { "file": "a.tar.zst" } } }),
                ),
            ),
        ]);
        let mut io = MockIo::new(None, Some("alice"));
        let code = run_cli_api(
            CliApiCommand::Xuapi,
            &s(&["backups", "create"]),
            &mut io,
            transport,
        )
        .await;
        assert_eq!(code, EXIT_OK);
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                "POST /api/account/backups".to_string(),
                "GET /api/account/jobs/6f1f5c3e-8f7a-4a43-9a52-2f7f0c7b6a11".to_string(),
            ]
        );
        let out: Value = serde_json::from_str(&io.stdout_str()).unwrap();
        assert_eq!(
            out,
            json!({ "status": 200, "data": { "backup": { "file": "a.tar.zst" } } })
        );
        // One line a step when standard error is not a terminal.
        assert_eq!(
            io.stderr,
            "Back up alice: Writing the archive · 2.0 KiB\nBack up alice: done\n"
        );
    }

    #[tokio::test]
    async fn job_watch_follows_a_running_job_and_a_plain_read_does_not() {
        let id = "6f1f5c3e-8f7a-4a43-9a52-2f7f0c7b6a11";
        let (seen, transport) = replies(vec![
            (200, backup_job("running", json!({}))),
            (
                200,
                backup_job(
                    "succeeded",
                    json!({ "result": { "backup": { "file": "a.tar.zst" } } }),
                ),
            ),
        ]);
        let mut io = MockIo::new(None, Some("alice"));
        let code = run_cli_api(
            CliApiCommand::Xwhmapi,
            &s(&["job", "watch", id]),
            &mut io,
            transport,
        )
        .await;
        assert_eq!(code, EXIT_OK);
        assert_eq!(
            *seen.lock().unwrap(),
            vec![format!("GET /api/jobs/{id}"), format!("GET /api/jobs/{id}")]
        );
        let out: Value = serde_json::from_str(&io.stdout_str()).unwrap();
        assert_eq!(out["data"]["backup"]["file"], "a.tar.zst");

        let (seen, transport) = replies(vec![(200, backup_job("running", json!({})))]);
        let mut io = MockIo::new(None, Some("alice"));
        let code = run_cli_api(
            CliApiCommand::Xuapi,
            &s(&["jobs", "get_item", &format!("id={id}")]),
            &mut io,
            transport,
        )
        .await;
        assert_eq!(code, EXIT_OK);
        assert_eq!(seen.lock().unwrap().len(), 1);
        let (seen, transport) = replies(vec![(
            200,
            json!({ "job": { "id": id, "status": "cancelled" } }),
        )]);
        let mut io = MockIo::new(None, Some("alice"));
        run_cli_api(
            CliApiCommand::Xuapi,
            &s(&["job", "stop", id]),
            &mut io,
            transport,
        )
        .await;
        assert_eq!(
            *seen.lock().unwrap(),
            vec![format!("POST /api/account/jobs/{id}/cancel")]
        );
    }

    #[tokio::test]
    async fn a_terminal_sees_the_running_step_and_then_the_end() {
        let (_, transport) = replies(vec![
            (202, backup_job("running", json!({}))),
            (200, backup_job("succeeded", json!({ "result": {} }))),
        ]);
        let mut io = MockIo::new(None, Some("alice"));
        io.terminal = true;
        run_cli_api(
            CliApiCommand::Xuapi,
            &s(&["backups", "create"]),
            &mut io,
            transport,
        )
        .await;
        assert_eq!(
            io.stderr,
            concat!(
                "\n  Back up alice\n\n",
                "  ●  Writing the archive                                          0s\n     2.0 KiB\n",
                "\x1b[2A\r\x1b[J\n  ✓  Done in 0s\n\n",
            )
        );
    }

    #[tokio::test]
    async fn a_failed_or_stopped_job_exits_as_its_request_would() {
        let failure =
            json!({ "status": 422, "code": "LIMIT_EXCEEDED", "message": "Disk quota exceeded" });
        let (_, transport) = replies(vec![
            (202, backup_job("running", json!({}))),
            (
                200,
                backup_job(
                    "failed",
                    json!({ "error": "Disk quota exceeded", "failure": failure }),
                ),
            ),
        ]);
        let mut io = MockIo::new(None, Some("alice"));
        let code = run_cli_api(
            CliApiCommand::Xuapi,
            &s(&["backups", "create"]),
            &mut io,
            transport,
        )
        .await;
        assert_eq!(code, EXIT_REFUSED);
        let out: Value = serde_json::from_str(&io.stdout_str()).unwrap();
        assert_eq!(out["status"], 422);
        assert_eq!(out["error"]["code"], "LIMIT_EXCEEDED");

        let (_, transport) = replies(vec![
            (202, backup_job("running", json!({}))),
            (200, backup_job("cancelled", json!({}))),
        ]);
        let mut io = MockIo::new(None, None);
        let code = run_cli_api(
            CliApiCommand::Xwhmapi,
            &s(&["POST", "/api/backups/workspace/runs"]),
            &mut io,
            transport,
        )
        .await;
        assert_eq!(code, EXIT_CANCELLED);
        assert_eq!(
            serde_json::from_str::<Value>(&io.stdout_str()).unwrap()["error"]["code"],
            "CANCELLED"
        );

        let (_, transport) = replies(vec![
            (202, backup_job("running", json!({}))),
            (
                200,
                backup_job(
                    "failed",
                    json!({ "error": "The agent stopped while this job ran" }),
                ),
            ),
        ]);
        let mut io = MockIo::new(None, Some("alice"));
        let code = run_cli_api(
            CliApiCommand::Xuapi,
            &s(&["backups", "create"]),
            &mut io,
            transport,
        )
        .await;
        assert_eq!(code, EXIT_FAILED);
    }

    #[tokio::test]
    async fn json_progress_is_one_object_a_line_and_no_wait_answers_at_once() {
        let (_, transport) = replies(vec![
            (202, backup_job("running", json!({}))),
            (
                200,
                backup_job("succeeded", json!({ "result": { "ok": true } })),
            ),
        ]);
        let mut io = MockIo::new(None, None);
        let code = run_cli_api(
            CliApiCommand::Xwhmapi,
            &s(&["--json", "POST", "/api/backups/workspace/runs"]),
            &mut io,
            transport,
        )
        .await;
        assert_eq!(code, EXIT_OK);
        let lines: Vec<Value> = io
            .stdout_str()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["event"], "progress");
        assert_eq!(lines[0]["job"]["meter"]["phase"], "archive");
        assert_eq!(lines[1]["job"]["status"], "succeeded");
        assert_eq!(lines[2], json!({ "status": 200, "data": { "ok": true } }));
        assert!(io.stderr.is_empty());

        let (seen, transport) = replies(vec![(202, backup_job("running", json!({})))]);
        let mut io = MockIo::new(None, Some("alice"));
        let code = run_cli_api(
            CliApiCommand::Xuapi,
            &s(&["--no-wait", "backups", "create"]),
            &mut io,
            transport,
        )
        .await;
        assert_eq!(code, EXIT_OK);
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert_eq!(
            serde_json::from_str::<Value>(&io.stdout_str()).unwrap()["status"],
            202
        );
    }

    #[tokio::test]
    async fn a_job_that_cannot_be_read_has_an_unknown_outcome() {
        let (_, transport) = replies(vec![
            (202, backup_job("running", json!({}))),
            (500, json!({})),
        ]);
        let mut io = MockIo::new(None, Some("alice"));
        let code = run_cli_api(
            CliApiCommand::Xuapi,
            &s(&["backups", "create"]),
            &mut io,
            transport,
        )
        .await;
        assert_eq!(code, EXIT_FAILED);
        assert!(
            io.stderr
                .contains("it may still be running: job 6f1f5c3e-8f7a-4a43-9a52-2f7f0c7b6a11")
        );
        assert!(io.stdout.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_panel_that_restarts_under_its_job_is_waited_for() {
        let job = |status: &str| Ok((200, backup_job(status, json!({ "result": {} }))));
        let away = || Err("No such file or directory (os error 2)");
        let watch = async |answers: Vec<std::result::Result<(u16, Value), &'static str>>| {
            let mut answers = answers.into_iter();
            let mut io = MockIo::new(None, None);
            let code = run_cli_api(
                CliApiCommand::Xwhmapi,
                &s(&["POST", "/api/server/upgrade/start"]),
                &mut io,
                move |_| {
                    std::future::ready(match answers.next().unwrap_or_else(away) {
                        Ok((status, body)) => Ok(CliResponse {
                            status,
                            content_type: "application/json".to_string(),
                            body: body.to_string().into_bytes(),
                        }),
                        Err(message) => Err(CliTransportError::new(message)),
                    })
                },
            )
            .await;
            (code, io.stderr)
        };
        let started = || Ok((202, backup_job("running", json!({}))));

        let (code, said) = watch(vec![
            started(),
            away(),
            Ok((503, json!({}))),
            Ok((429, json!({}))),
            job("running"),
            job("succeeded"),
        ])
        .await;
        assert_eq!(code, EXIT_OK, "{said}");
        assert_eq!(
            said.matches("waiting for it to come back").count(),
            1,
            "{said}"
        );

        // One that stays away leaves the outcome unknown.
        let (code, said) = watch(vec![started()]).await;
        assert_eq!(code, EXIT_FAILED);
        assert!(said.contains("it may still be running: job"), "{said}");
    }

    #[test]
    fn a_command_fills_its_target_defaults_and_given_values() {
        let restart = parse_call(
            CliApiCommand::Xwhmapi,
            &["service", "restart", "nginx"],
            None,
        )
        .unwrap();
        assert_eq!(restart.method, CliApiMethod::Post);
        assert_eq!(restart.path, "/api/server/services/nginx/restart");
        assert!(restart.body.is_none());

        let repair = parse_call(
            CliApiCommand::Xwhmapi,
            &["account", "repair", "alice", "fixes:=[\"ownership\"]"],
            None,
        )
        .unwrap();
        let body = Value::Object(repair.body.unwrap());
        assert_eq!(
            body,
            serde_json::json!({ "fixes": ["ownership"], "accounts": ["alice"] })
        );

        let login = parse_call(
            CliApiCommand::Xwhmapi,
            &["login", "create", "lifetimeMinutes:=30"],
            None,
        )
        .unwrap();
        let body = Value::Object(login.body.unwrap());
        assert_eq!(
            body,
            serde_json::json!({ "lifetimeMinutes": 30, "note": "command line" })
        );

        let status = parse_call(CliApiCommand::Xwhmapi, &["server", "status"], None).unwrap();
        assert_eq!(
            (status.method, status.path.as_str()),
            (CliApiMethod::Get, "/api/server/overview")
        );

        let web = parse_call(CliApiCommand::Xwhmapi, &["service", "web-status"], None).unwrap();
        assert_eq!(web.method, CliApiMethod::Get);
        assert_eq!(web.path, "/api/server/services/web-status");
        assert!(parse_call(CliApiCommand::Xuapi, &["service", "web-status"], None).is_err());

        let missing = parse_call(CliApiCommand::Xwhmapi, &["service", "restart"], None);
        assert!(missing.is_err(), "a command without its target is refused");
        assert!(parse_call(CliApiCommand::Xuapi, &["service", "restart", "nginx"], None).is_err());

        let help = help_text(CliApiCommand::Xwhmapi);
        assert!(help.contains("service restart <id>") && help.contains("Restart one service"));
        let help = help_text(CliApiCommand::Xuapi);
        assert!(help.contains("alert-channel test <id>") && !help.contains("alert evaluate"));
        let ack = parse_call(
            CliApiCommand::Xuapi,
            &["alert", "acknowledge", "al_1"],
            None,
        )
        .unwrap();
        assert_eq!(ack.path, "/api/account/alerting/alerts/al_1/acknowledge");
        let update = parse_call(
            CliApiCommand::Xuapi,
            &["alert-channel", "update", "ch_1", "name=Ops"],
            None,
        )
        .unwrap();
        assert_eq!(
            (update.method, update.path.as_str()),
            (CliApiMethod::Put, "/api/account/alerting/channels/ch_1")
        );
        let policy = parse_call(CliApiCommand::Xwhmapi, &["alert-policy", "save"], None).unwrap();
        assert_eq!(
            (policy.method, policy.path.as_str()),
            (CliApiMethod::Put, "/api/alerting/policy")
        );
        let rules = parse_call(CliApiCommand::Xwhmapi, &["alert-rule", "save"], None).unwrap();
        assert_eq!(rules.path, "/api/alerting/rules");
        assert!(parse_call(CliApiCommand::Xuapi, &["alert-rule", "save"], None).is_err());
    }

    /// The help of `alert-channel create` names a call the panel accepts, for every type.
    #[test]
    fn the_alert_channel_help_describes_calls_the_panel_accepts() {
        for (command, path, account) in [
            (CliApiCommand::Xwhmapi, "/api/alerting/channels", false),
            (CliApiCommand::Xuapi, "/api/account/alerting/channels", true),
        ] {
            let help = commands_for(command)
                .iter()
                .find(|c| (c.noun, c.verb) == ("alert-channel", "create"))
                .unwrap()
                .summary;
            let (call, types) = help.split_once("by type: ").unwrap();
            let categories = call
                .split(' ')
                .find(|word| word.starts_with("categories:="))
                .unwrap();
            let mut seen = Vec::new();
            for example in types.split("; ") {
                let (kind, rest) = example.split_once(' ').unwrap();
                let (settings, secret) = rest.split_once(" and ").unwrap();
                let settings = settings
                    .replace("<sid>", &format!("AC{}", "0".repeat(32)))
                    .replace("<topic>", "ops-7Kd");
                // What follows is about the type, not a part of its call.
                let secret = secret.split(" or none").next().unwrap();
                let secret = secret.split(", then").next().unwrap();
                let secret = secret
                    .replace("<token>", &format!("123456:{}", "A".repeat(35)))
                    .replace(
                        "<url>",
                        match kind {
                            "slack" => "https://hooks.slack.com/services/T0/B0/abc",
                            _ => "https://discord.com/api/webhooks/123456/abc",
                        },
                    );
                let argv = [
                    "alert-channel".to_owned(),
                    "create".to_owned(),
                    format!("type={kind}"),
                    "name=Ops".to_owned(),
                    "enabled:=true".to_owned(),
                    "minSeverity=warning".to_owned(),
                    categories.to_owned(),
                    format!("settings:={settings}"),
                    "secret:=@-".to_owned(),
                ];
                let given = if secret == "none" { 8 } else { 9 };
                let argv: Vec<&str> = argv[..given].iter().map(String::as_str).collect();
                let made = parse_call(command, &argv, Some(&secret)).unwrap();
                assert_eq!(made.path, path);
                let body = Value::Object(made.body.unwrap());
                let channel = xpanel_state::monitoring_alerts::parse_channel(
                    &body, None, account, "ch_1", "root", "now",
                );
                let (channel, sent) =
                    channel.unwrap_or_else(|e| panic!("{example}: {}", e.message));
                let takes = channel.kind.secret_field().filter(|f| *f != "signingKey");
                assert_eq!(sent.is_some(), takes.is_some(), "{example}");
                seen.push(kind);
            }
            assert_eq!(
                seen,
                [
                    "email", "telegram", "sms", "sms", "webhook", "slack", "discord", "ntfy",
                    "browser"
                ]
            );
        }
        let off = ["alert-browser", "remove", "br_1"];
        let off = parse_call(CliApiCommand::Xuapi, &off, None).unwrap();
        assert_eq!(
            (off.method, off.path.as_str()),
            (CliApiMethod::Delete, "/api/account/alerting/browsers/br_1")
        );
        let typed = parse_call(
            CliApiCommand::Xwhmapi,
            &["alert-channel", "create", r#"secret:={"botToken":"x"}"#],
            None,
        );
        assert!(typed.unwrap_err().to_string().contains("secret:=@-"));
    }

    /// A command by name reads the id and the revision first, then makes its one call.
    #[tokio::test]
    async fn a_command_looks_up_names_and_the_revision() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let run = async |argv: &[&str], stdin: Option<&str>, answers: Vec<(u16, Value)>| {
            calls.lock().unwrap().clear();
            let mut io = MockIo::new(stdin, None);
            let mut answers = answers.into_iter();
            let transport = |call: CliCall| {
                let sent = format!("{} {}", call.method.as_str(), call.path);
                calls
                    .lock()
                    .unwrap()
                    .push((sent, call.body.map(Value::Object)));
                let (status, body) = answers.next().expect("no more replies");
                std::future::ready(Ok(CliResponse {
                    status,
                    content_type: "application/json".to_string(),
                    body: body.to_string().into_bytes(),
                }))
            };
            let exit = run_cli_api(CliApiCommand::Xwhmapi, &s(argv), &mut io, transport).await;
            (exit, io, std::mem::take(&mut *calls.lock().unwrap()))
        };
        let ok = || (200, json!({}));

        let revision = || (200, json!({ "revision": "r7" }));
        let (exit, _, sent) = run(&["php", "install", "8.1"], None, vec![revision(), ok()]).await;
        assert_eq!(exit, EXIT_OK);
        assert_eq!(sent[0], ("GET /api/server/php/manage".to_string(), None));
        let body =
            json!({ "version": "8.1", "operation": "install-version", "expectedRevision": "r7" });
        assert_eq!(
            sent[1],
            ("POST /api/server/php/manage/apply".to_string(), Some(body))
        );

        let plans = || {
            (
                200,
                json!({ "plans": [{ "id": "p1", "name": "Small" }, { "id": "p2", "name": "Twin" }, { "id": "p3", "name": "Twin" }] }),
            )
        };
        let account = [
            "account",
            "create",
            "alice",
            "domain=alice.test",
            "password=@-",
        ];
        let with_plan = |plan| [&account[..], &[plan]].concat();
        let (exit, _, sent) = run(&with_plan("plan=Small"), Some("s"), vec![plans(), ok()]).await;
        assert_eq!(exit, EXIT_OK);
        let body = json!({ "username": "alice", "primaryDomain": "alice.test", "password": "s", "planId": "p1" });
        assert_eq!(sent[1], ("POST /api/accounts".to_string(), Some(body)));
        for (plan, why) in [
            ("plan=None", "no plan is named None"),
            ("plan=Twin", "give the id of one: p2, p3"),
        ] {
            let (exit, io, sent) = run(&with_plan(plan), Some("s"), vec![plans()]).await;
            assert_eq!((exit, sent.len()), (EXIT_USAGE, 1));
            assert!(io.stderr.contains(why), "{}", io.stderr);
        }

        // An application in containers comes with its newest version, its own port and its name.
        let offered =
            json!({ "applications": [{ "id": "gitea", "versions": ["29", "28"], "port": 3000 }] });
        let argv = ["container-application", "install", "gitea", "account=alice"];
        let given = ["name=git", "port:=21000", "bind=0.0.0.0"];
        for (given, name, port, bind) in [
            (&given[..0], "gitea", 3000, "127.0.0.1"),
            (&given[..], "git", 21000, "0.0.0.0"),
        ] {
            let answers = vec![revision(), (200, offered.clone()), ok()];
            let (exit, _, sent) = run(&[&argv[..], given].concat(), None, answers).await;
            assert_eq!(exit, EXIT_OK);
            let scope = "GET /api/server/software/containers/scope?account=alice";
            assert_eq!(sent[0].0, scope);
            let action = json!({ "op": "app.install", "app": "gitea", "name": name, "version": "29",
                "bind": bind, "port": port, "url": null, "memoryMb": null, "cpuPercent": null });
            let body = json!({ "account": "alice", "expectedRevision": "r7", "action": action });
            let to = "POST /api/server/software/containers/op".to_string();
            assert_eq!(sent[2], (to, Some(body)));
        }
        let argv = ["container-application", "remove", "git", "account=alice"];
        let (_, _, sent) = run(&argv, None, vec![revision(), ok()]).await;
        let action = json!({ "op": "stack.remove", "name": "git" });
        assert_eq!(sent[1].1.as_ref().unwrap()["action"], action);

        // A plan changes by its name, in what is given alone.
        let argv = [
            "plan",
            "update",
            "Small",
            "name=Medium",
            r#"resources:={"diskMb":20480}"#,
        ];
        let (exit, _, sent) = run(&argv, None, vec![plans(), ok()]).await;
        assert_eq!(exit, EXIT_OK);
        let body = json!({ "name": "Medium", "resources": { "diskMb": 20480 } });
        assert_eq!(sent[1], ("PATCH /api/plans/p1".to_string(), Some(body)));

        let argv = ["root", "set-password", "password=@-"];
        let (exit, _, sent) = run(&argv, Some("own-pass-1\n"), vec![ok()]).await;
        assert_eq!(exit, EXIT_OK);
        let body = json!({ "newPassword": "own-pass-1" });
        let path = "POST /api/auth/change-password".to_string();
        assert_eq!(sent, [(path, Some(body))]);
        let argv = ["root", "set-password", "password=own-pass-1"];
        let (exit, io, sent) = run(&argv, None, vec![]).await;
        assert_eq!((exit, sent.len()), (EXIT_USAGE, 0));
        assert!(!io.stderr.contains("own-pass-1"), "{}", io.stderr);

        let domains = json!({ "domains": [{ "id": "m1", "name": "alice.test" }] });
        let argv = [
            "domain",
            "create",
            "shop.alice.test",
            "account=alice",
            "kind=subdomain",
            "parent=alice.test",
        ];
        let (_, _, sent) = run(&argv, None, vec![(200, domains), ok()]).await;
        assert_eq!(sent[0].0, "GET /api/domains");
        assert_eq!(sent[1].1.as_ref().unwrap()["parentId"], "m1");

        let databases = (
            200,
            json!({ "databases": [{ "id": "d1", "name": "alice_shop" }] }),
        );
        let argv = ["database", "delete", "alice_shop", "account=alice"];
        let (_, _, sent) = run(&argv, None, vec![databases, ok()]).await;
        assert_eq!(sent[0].0, "GET /api/databases?accountId=alice");
        assert_eq!(sent[1].0, "DELETE /api/databases/d1");

        for (noun, path) in [
            ("domain", "/api/domains"),
            ("dns-zone", "/api/dns/zones"),
            ("database", "/api/databases"),
            ("database-user", "/api/databases/users"),
            ("mailbox", "/api/service-users"),
        ] {
            let (_, _, sent) = run(&[noun, "list", "account=alice"], None, vec![ok()]).await;
            assert_eq!(sent[0].0, format!("GET {path}?accountId=alice"));
        }

        let logins = || {
            let rows = json!([{ "id": "s1", "login": "info@alice.test" }, { "id": "s2", "login": "up@alice.test", "ftpLogin": "alice_up" }]);
            (200, json!({ "serviceUsers": rows }))
        };
        for (noun, login, path) in [
            ("mailbox", "info@alice.test", "PATCH /api/service-users/s1"),
            ("ftp-login", "up@alice.test", "PATCH /api/service-users/s2"),
            ("ftp-login", "alice_up", "PATCH /api/service-users/s2"),
        ] {
            let argv = [noun, "set-password", login, "password=@-"];
            let (exit, io, sent) = run(&argv, Some("New-pass-1\n"), vec![logins(), ok()]).await;
            assert_eq!(exit, EXIT_OK);
            let body = json!({ "password": "New-pass-1" });
            assert_eq!(sent[1], (path.to_string(), Some(body)));
            assert!(!format!("{}{}", io.stdout_str(), io.stderr).contains("New-pass-1"));
            // Without a password, or with an empty one, the API would change nothing and answer well.
            for (argv, stdin) in [(&argv[..3], None), (&argv[..], Some("\n"))] {
                let (exit, io, sent) = run(argv, stdin, vec![]).await;
                assert_eq!((exit, sent.len()), (EXIT_USAGE, 0));
                assert!(io.stderr.contains("password=@-"), "{}", io.stderr);
            }
            let typed = [noun, "set-password", login, "password=New-pass-1"];
            let (exit, io, sent) = run(&typed, None, vec![]).await;
            assert_eq!((exit, sent.len()), (EXIT_USAGE, 0));
            assert!(!io.stderr.contains("New-pass-1"), "{}", io.stderr);
        }

        let imports = (
            200,
            json!({ "cpanelImports": [{ "id": "i1", "revision": 3, "filename": "a.tar.gz",
            "targetUsername": "alice" }] }),
        );
        let argv = ["import", "start", "alice", "planFromSource:=true"];
        let (_, _, sent) = run(&argv, None, vec![imports, ok()]).await;
        assert_eq!(sent[1].0, "PATCH /api/transfers/cpanel-imports/i1");
        let body = json!({ "action": "import", "cleanup": "all", "planFromSource": true, "expectedRevision": 3 });
        assert_eq!(sent[1].1, Some(body));

        // A fetched account is found by its source name before its backup is read.
        let reading = (
            200,
            json!({ "cpanelImports": [{ "id": "i2", "revision": 1, "filename": "cpmove-bob.tar.gz",
                "plan": null, "ssh": { "cpanelUser": "bob" } }] }),
        );
        let (_, _, sent) = run(&["import", "discard", "bob"], None, vec![reading, ok()]).await;
        assert_eq!(sent[1].0, "PATCH /api/transfers/cpanel-imports/i2");

        // An account that was deleted and imported again: the commands about it take the import
        // whose account is here, the others ask which one.
        let again = || {
            let row = |id: &str, made: Value| json!({ "id": id, "revision": id, "targetUsername": "alice", "createdAccountId": made });
            let rows = [
                row("new", Value::Null),
                row("here", json!("a1")),
                row("gone", Value::Null),
            ];
            (200, json!({ "cpanelImports": rows }))
        };
        for verb in ["sync", "switch", "switch-back"] {
            let (_, _, sent) = run(&["import", verb, "alice"], None, vec![again(), ok()]).await;
            assert_eq!(sent[1].0, "PATCH /api/transfers/cpanel-imports/here");
            let body = sent[1].1.as_ref().expect("a body");
            assert_eq!(body["expectedRevision"], "here");
        }
        let argv = ["import", "switch-plan", "alice"];
        let (_, _, sent) = run(&argv, None, vec![again(), ok()]).await;
        assert_eq!(sent[1].0, "GET /api/transfers/cpanel-imports/switch/here");
        let argv = ["import", "discard", "alice"];
        let (exit, io, sent) = run(&argv, None, vec![again()]).await;
        assert_eq!((exit, sent.len()), (EXIT_USAGE, 1));
        assert!(
            io.stderr.contains("3 entries are named alice"),
            "{}",
            io.stderr
        );

        let nodes = (
            200,
            json!({ "config": { "nodes": [{ "id": "n1", "label": "old", "hostname": "whm.old.example" }] } }),
        );
        let argv = ["transfer", "create", "old.example", "live:=true"];
        let (_, _, sent) = run(&argv, None, vec![nodes, ok()]).await;
        assert_eq!(sent[1].0, "POST /api/transfers/sessions");
        let body = json!({ "auth": { "kind": "node", "nodeId": "n1" }, "live": true });
        assert_eq!(sent[1].1, Some(body));

        let transfers = || {
            let row = json!({ "id": "t1", "revision": "r1", "digest": "d1",
                "session": { "source": { "hostname": "old.example" } } });
            (200, json!({ "sessions": [row] }))
        };
        let argv = [
            "transfer",
            "select",
            "old.example",
            r#"accounts:=["alice"]"#,
        ];
        let (_, _, sent) = run(&argv, None, vec![transfers(), ok()]).await;
        assert_eq!(sent[1].0, "PATCH /api/transfers/sessions/t1");
        let body = json!({ "action": "select", "accounts": ["alice"], "plans": [], "expectedRevision": "r1" });
        assert_eq!(sent[1].1, Some(body));
        let (_, _, sent) = run(&["transfer", "start", "t1"], None, vec![transfers(), ok()]).await;
        let body = json!({ "action": "run", "expectedRevision": "r1", "digest": "d1" });
        assert_eq!(sent[1].1, Some(body));

        // A refused read is the answer, and nothing is changed.
        let refused = vec![(403, json!({ "code": "FORBIDDEN" }))];
        let (exit, io, sent) = run(&["php", "remove", "8.1"], None, refused).await;
        assert_eq!((exit, sent.len()), (EXIT_REFUSED, 1));
        assert!(io.stdout_str().contains("FORBIDDEN"));

        let idle = vec![(200, json!({ "pending": null }))];
        let (exit, io, _) = run(&["firewall", "confirm"], None, idle).await;
        assert_eq!(exit, EXIT_USAGE);
        assert!(io.stderr.contains("has no /pending/id now"));

        let (exit, io, _) = run(&["domain", "delete"], None, vec![]).await;
        assert_eq!(exit, EXIT_USAGE);
        assert!(io.stderr.contains("domain=<value> is required"));
        for argv in [&["php", "--help"][..], &["php"]] {
            let (exit, io, _) = run(argv, None, vec![]).await;
            let help = io.stdout_str();
            assert_eq!(exit, EXIT_OK);
            assert!(help.contains("php install <version>") && !help.contains("account create"));
        }
        let (exit, io, _) = run(&["php", "upgrade"], None, vec![]).await;
        assert_eq!(exit, EXIT_USAGE);
        assert!(
            io.stderr.contains("unknown command php upgrade")
                && io.stderr.contains("php set-default")
        );
    }

    /// The way back in for an administrator who no longer knows the secret entrance.
    #[tokio::test]
    async fn the_panel_gate_is_opened_from_the_shell() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let gate = json!({ "entrance": { "path": "side-door-7", "listeners": ["xwhm"] },
            "response": { "kind": "blank", "url": null }, "basicAuth": null, "stopped": ["xmail"] });
        let transport = |call: CliCall| {
            sent.lock().unwrap().push((call.path, call.body));
            std::future::ready(Ok(CliResponse {
                status: 200,
                content_type: "application/json".to_string(),
                body: json!({ "gate": gate, "revision": "r7" })
                    .to_string()
                    .into_bytes(),
            }))
        };
        let argv = s(&["panel-gate", "set", "entrance:=null"]);
        let mut io = MockIo::new(None, None);
        assert_eq!(
            run_cli_api(CliApiCommand::Xwhmapi, &argv, &mut io, transport).await,
            EXIT_OK
        );
        let (path, body) = sent.lock().unwrap().pop().unwrap();
        assert_eq!(path, "/api/server/panel-access/gate");
        assert_eq!(
            body.map(Value::Object),
            Some(
                json!({ "entrance": null, "basicAuth": null, "stopped": ["xmail"],
                "response": { "kind": "blank", "url": null }, "expectedRevision": "r7" })
            )
        );
    }

    /// Nightly work is one policy: what was not given goes back as it is saved.
    #[tokio::test]
    async fn the_nightly_work_is_changed_one_setting_at_a_time() {
        let run = async |argv: &[&str]| {
            let sent = Arc::new(Mutex::new(Vec::new()));
            let transport = |call: CliCall| {
                sent.lock().unwrap().push((call.path, call.body));
                std::future::ready(Ok(CliResponse {
                    status: 200,
                    content_type: "application/json".to_string(),
                    body: json!({ "revision": "r1", "policy": { "nightly": true, "clean": false },
                        "nightRevision": "r2", "night": { "check": true, "updates": false } })
                    .to_string()
                    .into_bytes(),
                }))
            };
            let mut io = MockIo::new(None, None);
            let code = run_cli_api(CliApiCommand::Xwhmapi, &s(argv), &mut io, transport).await;
            (code, sent.lock().unwrap().pop())
        };
        let (code, last) = run(&["cleaner", "night", "clean:=true"]).await;
        let (path, body) = last.unwrap();
        assert_eq!((code, path.as_str()), (EXIT_OK, "/api/server/sec/cleaner"));
        assert_eq!(
            body.map(Value::Object),
            Some(json!({ "policy": { "nightly": true, "clean": true }, "expectedRevision": "r1" }))
        );
        let (code, last) = run(&["repair", "night", "updates:=true"]).await;
        let (path, body) = last.unwrap();
        assert_eq!((code, path.as_str()), (EXIT_OK, "/api/server/repair/night"));
        assert_eq!(
            body.map(Value::Object),
            Some(json!({ "policy": { "check": true, "updates": true }, "expectedRevision": "r2" }))
        );
        // A name it does not have is told, and nothing is sent but the reading.
        let (code, last) = run(&["repair", "night", "update:=true"]).await;
        assert_ne!(code, EXIT_OK);
        assert!(last.unwrap().1.is_none());
    }

    /// A change of the schedule sends the settings that were not given as they are saved.
    #[tokio::test]
    async fn a_schedule_change_keeps_the_other_settings_and_takes_no_unknown_name() {
        let run = async |argv: &[&str]| {
            let sent = Arc::new(Mutex::new(Vec::new()));
            let transport = |call: CliCall| {
                let line = format!("{} {}", call.method.as_str(), call.path);
                sent.lock()
                    .unwrap()
                    .push((line, call.body.map(Value::Object)));
                std::future::ready(Ok(CliResponse {
                    status: 200,
                    content_type: "application/json".to_string(),
                    body: json!({ "revision": "r4", "schedule": {
                        "enabled": false, "frequency": "weekly", "cron": null, "selectedAccounts": ["bob"] } })
                    .to_string()
                    .into_bytes(),
                }))
            };
            let mut io = MockIo::new(None, None);
            let exit = run_cli_api(CliApiCommand::Xwhmapi, &s(argv), &mut io, transport).await;
            (exit, io.stderr, std::mem::take(&mut *sent.lock().unwrap()))
        };
        let (exit, _, sent) = run(&["backup-schedule", "set", "enabled:=true"]).await;
        assert_eq!(exit, EXIT_OK);
        let read = || ("GET /api/backups/schedule".to_string(), None);
        let body = json!({ "enabled": true, "frequency": "weekly", "cron": null,
            "selectedAccounts": ["bob"], "expectedRevision": "r4" });
        let save = ("PUT /api/backups/schedule".to_string(), Some(body));
        assert_eq!(sent, [read(), read(), save]);

        let wrong = r#"selectedAccountIds:=["a1"]"#;
        let (exit, said, sent) = run(&["backup-schedule", "set", wrong]).await;
        assert_ne!(exit, EXIT_OK);
        assert!(said.contains("no setting selectedAccountIds"), "{said}");
        assert_eq!(sent, [read(), read()]);

        // Without a setting nothing is saved; the names of the settings are said.
        let (exit, said, sent) = run(&["backup-schedule", "set"]).await;
        assert_ne!(exit, EXIT_OK);
        let names = "changes one or more of cron, enabled, frequency, selectedAccounts";
        assert!(said.contains(names), "{said}");
        assert!(
            sent.iter().all(|(line, _)| line.starts_with("GET ")),
            "{sent:?}"
        );
    }

    /// The restore sends the revision of a preview it asks for itself.
    #[tokio::test]
    async fn a_restore_reads_the_revision_of_its_own_preview() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let mut answers = [
            json!({ "preview": { "revision": "r9" } }),
            json!({ "backup": { "readback": "sizes-matched" } }),
        ]
        .into_iter();
        let transport = |call: CliCall| {
            let line = format!("{} {}", call.method.as_str(), call.path);
            sent.lock()
                .unwrap()
                .push((line, call.body.map(Value::Object)));
            std::future::ready(Ok(CliResponse {
                status: 200,
                content_type: "application/json".to_string(),
                body: answers.next().unwrap().to_string().into_bytes(),
            }))
        };
        let mut io = MockIo::new(None, Some("alice"));
        let argv = s(&["backup", "restore", "a.tar.gz"]);
        let exit = run_cli_api(CliApiCommand::Xuapi, &argv, &mut io, transport).await;
        assert_eq!(exit, EXIT_OK);
        let base = "POST /api/account/backups/a.tar.gz";
        assert_eq!(
            *sent.lock().unwrap(),
            [
                (format!("{base}/preview"), None),
                (
                    format!("{base}/restore"),
                    Some(json!({ "expectedRevision": "r9" }))
                ),
            ]
        );
    }

    #[test]
    fn catalog_has_complete_unique_entries() {
        assert_eq!(XUAPI_FUNCTIONS.len(), 375);
        assert_eq!(XWHMAPI_FUNCTIONS.len(), 1037);
        for cmd in [CliApiCommand::Xuapi, CliApiCommand::Xwhmapi] {
            let list = functions_for(cmd);
            let mut names = HashSet::new();
            let mut routes = HashSet::new();
            for entry in list {
                assert!(
                    entry.path.starts_with("/api/"),
                    "invalid path {}",
                    entry.path
                );
                assert!(
                    names.insert((entry.module, entry.fn_name)),
                    "duplicate name {} {} in {:?}",
                    entry.module,
                    entry.fn_name,
                    cmd
                );
                // Normalize {param} segments to {} to verify route uniqueness per command.
                let mut norm = String::new();
                let mut rest = entry.path;
                while let Some(open) = rest.find('{') {
                    norm.push_str(&rest[..open]);
                    if let Some(close) = rest[open..].find('}') {
                        norm.push_str("{}");
                        rest = &rest[open + close + 1..];
                    } else {
                        break;
                    }
                }
                norm.push_str(rest);
                assert!(
                    routes.insert((entry.method, norm.clone())),
                    "duplicate route {:?} {} in {:?}",
                    entry.method,
                    norm,
                    cmd
                );
            }
        }
    }

    /// Every address in the lists and commands takes its values and is one that its route answers.
    #[test]
    fn the_address_of_every_function_is_built_from_its_parameters() {
        for command in [CliApiCommand::Xuapi, CliApiCommand::Xwhmapi] {
            for f in functions_for(command) {
                let mut argv = s(&[f.module, f.fn_name]);
                let mut expected = Vec::new();
                for segment in f.path.split('/') {
                    let Some(name) = segment.strip_prefix('{').and_then(|n| n.strip_suffix('}'))
                    else {
                        expected.push(segment);
                        continue;
                    };
                    match name.strip_prefix('*') {
                        Some(name) => {
                            argv.push(format!("{name}=first/a second"));
                            expected.extend(["first", "a%20second"]);
                        }
                        None => {
                            argv.push(format!("{name}=one/value"));
                            expected.push("one%2Fvalue");
                        }
                    }
                }
                let built = parse_cli_args(command, &argv, &mut MockIo::new(None, None));
                let Ok(CliInvocation::Call(call)) = built else {
                    panic!("{} {}: {built:?}", f.module, f.fn_name);
                };
                assert_eq!(call.path, expected.join("/"), "{} {}", f.module, f.fn_name);
                assert_eq!(call.method, f.method, "{} {}", f.module, f.fn_name);
            }
        }
    }

    #[test]
    fn the_rest_of_an_address_stays_below_its_function() {
        let call = |rest: &str| {
            let argv = s(&["server", "php_get", &format!("rest={rest}")]);
            parse_cli_args(CliApiCommand::Xwhmapi, &argv, &mut MockIo::new(None, None))
        };
        for outside in ["../settings", "8.3/../../settings", "/8.3", "8.3//ini", "."] {
            let err = call(outside).unwrap_err().to_string();
            assert!(err.contains("rest=first/second"), "{outside}: {err}");
        }
        assert_eq!(
            call("").unwrap_err().to_string(),
            "rest=<value> is required"
        );
    }

    #[test]
    fn resolves_persona_from_env_or_argv0_basename() {
        let args = s(&["cron", "list"]);
        let (cmd, rest) = resolve_command(Some("/opt/xpanel/bin/xuapi"), &args, None).unwrap();
        assert_eq!(cmd, CliApiCommand::Xuapi);
        assert_eq!(rest, &args[..]);

        let (cmd, rest) = resolve_command(Some("/usr/local/bin/xwhmapi"), &args, None).unwrap();
        assert_eq!(cmd, CliApiCommand::Xwhmapi);
        assert_eq!(rest, &args[..]);

        let (cmd, rest) = resolve_command(Some("xpanel-cli"), &args, Some("xwhmapi")).unwrap();
        assert_eq!(cmd, CliApiCommand::Xwhmapi);
        assert_eq!(rest, &args[..]);

        let (cmd, rest) =
            resolve_command(Some("/usr/local/bin/xwhmapi"), &args, Some("xuapi")).unwrap();
        assert_eq!(cmd, CliApiCommand::Xuapi);
        assert_eq!(rest, &args[..]);

        let prefixed = s(&["xuapi", "cron", "list"]);
        let (cmd, rest) = resolve_command(Some("xpanel-cli"), &prefixed, None).unwrap();
        assert_eq!(cmd, CliApiCommand::Xuapi);
        assert_eq!(rest, &prefixed[1..]);

        assert!(resolve_command(Some("xpanel-cli"), &args, None).is_err());
        assert!(resolve_command(Some("xuapi"), &args, Some("bogus")).is_err());
    }

    #[test]
    fn maps_named_function_to_method_and_path_and_fills_params() {
        let c1 = parse_call(CliApiCommand::Xuapi, &["cron", "list"], None).unwrap();
        assert_eq!(c1.method, CliApiMethod::Get);
        assert_eq!(c1.path, "/api/account/cron");
        assert!(c1.act_as.is_none());
        assert!(c1.body.is_none());

        let c2 = parse_call(
            CliApiCommand::Xuapi,
            &["cron", "run", "id=0f6b5d3e-6c1a-4d3b-9a4f-2b7d1c9e8a01"],
            None,
        )
        .unwrap();
        assert_eq!(c2.method, CliApiMethod::Post);
        assert_eq!(
            c2.path,
            "/api/account/cron/0f6b5d3e-6c1a-4d3b-9a4f-2b7d1c9e8a01/run"
        );
        assert!(c2.body.is_none());

        let c3 = parse_call(
            CliApiCommand::Xwhmapi,
            &["accounts", "list", "status=active"],
            None,
        )
        .unwrap();
        assert_eq!(c3.method, CliApiMethod::Get);
        assert_eq!(c3.path, "/api/accounts?status=active");
    }

    #[test]
    fn parses_strings_typed_json_and_single_stdin_secret() {
        let c = parse_call(
            CliApiCommand::Xuapi,
            &[
                "cron",
                "create",
                "command=php run.php",
                "enabled:=true",
                "minute:=5",
            ],
            None,
        )
        .unwrap();
        assert_eq!(
            Value::Object(c.body.unwrap()),
            json!({ "command": "php run.php", "enabled": true, "minute": 5 })
        );

        let c_stdin = parse_call(
            CliApiCommand::Xuapi,
            &["POST", "account/team", "password=@-", "name=dev"],
            Some("s3cret pass\n"),
        )
        .unwrap();
        assert_eq!(
            Value::Object(c_stdin.body.unwrap()),
            json!({ "password": "s3cret pass", "name": "dev" })
        );

        let c_stdin_crlf = parse_call(
            CliApiCommand::Xuapi,
            &["POST", "account/team", "apiToken:=@-", "name=dev"],
            Some("\"tok_123\"\r\n"),
        )
        .unwrap();
        assert_eq!(
            Value::Object(c_stdin_crlf.body.unwrap()),
            json!({ "apiToken": "tok_123", "name": "dev" })
        );

        let err = parse_call(
            CliApiCommand::Xuapi,
            &["POST", "account/team", "a=@-", "b=@-"],
            Some("x"),
        )
        .unwrap_err();
        assert!(err.message.contains("only one parameter"));
    }

    #[test]
    fn refuses_secrets_on_command_line() {
        for arg in [
            "password=hunter2",
            "newPassword=x",
            "apiToken=x",
            "passphrase:=\"x\"",
            "clientSecret=x",
            "PASS_KEY=abc",
            "privateKey=x",
            "secret_access_key=x",
            "passwordHash=x",
            "rootPassword=x",
            "csrfToken=x",
            "APIKey=x",
        ] {
            let err =
                parse_call(CliApiCommand::Xuapi, &["POST", "account/team", arg], None).unwrap_err();
            assert!(
                err.message.contains("standard input"),
                "expected secret rejection for {arg}, got {}",
                err.message
            );
        }
    }

    #[test]
    fn accepts_settings_named_after_a_secret_on_command_line() {
        for (arg, key, value) in [
            ("passwordAuth:=true", "passwordAuth", json!(true)),
            ("pubkeyAuth:=false", "pubkeyAuth", json!(false)),
            (
                "forcePasswordChange:=true",
                "forcePasswordChange",
                json!(true),
            ),
            ("passwordMinLength:=12", "passwordMinLength", json!(12)),
            ("tokenTtl:=3600", "tokenTtl", json!(3600)),
            ("secretPresent:=false", "secretPresent", json!(false)),
            ("keyId=abc", "keyId", json!("abc")),
            ("key=sender@example.com", "key", json!("sender@example.com")),
            ("sshKeys:=[]", "sshKeys", json!([])),
            ("passed:=true", "passed", json!(true)),
            ("ipAssignment=dedicated", "ipAssignment", json!("dedicated")),
        ] {
            let call = parse_call(CliApiCommand::Xwhmapi, &["PUT", "server/ssh", arg], None)
                .unwrap_or_else(|e| panic!("{arg} refused: {}", e.message));
            assert_eq!(call.body.as_ref().map(|b| &b[key]), Some(&value), "{arg}");
        }
    }

    #[test]
    fn fills_account_from_user_or_default_account() {
        let c1 = parse_call(
            CliApiCommand::Xuapi,
            &["accounts", "certificates_list"],
            None,
        )
        .unwrap();
        assert_eq!(c1.path, "/api/accounts/alice/certificates");

        let c2 = parse_call(
            CliApiCommand::Xuapi,
            &["--user=bobby", "accounts", "certificates_list"],
            None,
        )
        .unwrap();
        assert_eq!(
            c2.act_as,
            Some(ActAs {
                kind: ActAsKind::User,
                name: "bobby".to_string()
            })
        );
        assert_eq!(c2.path, "/api/accounts/bobby/certificates");

        let err = parse_call(CliApiCommand::Xuapi, &["accounts", "get"], None).unwrap_err();
        assert!(err.message.contains("id=<value> is required"));
    }

    #[test]
    fn rejects_query_fragment_and_dot_segments_in_raw_path() {
        let c1 = parse_call(CliApiCommand::Xuapi, &["GET", "account/cron"], None).unwrap();
        assert_eq!(c1.path, "/api/account/cron");

        let c2 = parse_call(
            CliApiCommand::Xuapi,
            &["DELETE", "/api/account/ssh/keys", "fingerprint=SHA256:abc"],
            None,
        )
        .unwrap();
        assert_eq!(c2.path, "/api/account/ssh/keys");
        assert_eq!(
            Value::Object(c2.body.unwrap()),
            json!({ "fingerprint": "SHA256:abc" })
        );

        for bad in [
            "account/cron?x=1",
            "/api/files?path=/etc/passwd",
            "account/../server",
            "/api/./cron",
            "/api/cron/..",
            "/api/account/cron#a",
        ] {
            assert!(
                parse_call(CliApiCommand::Xuapi, &["GET", bad], None).is_err(),
                "path {bad} should be rejected"
            );
        }
    }

    #[test]
    fn enforces_option_personas_and_validation() {
        let e1 = parse_call(
            CliApiCommand::Xuapi,
            &["--reseller=r1", "cron", "list"],
            None,
        )
        .unwrap_err();
        assert!(e1.message.contains("not an option of xuapi"));

        let e2 = parse_call(
            CliApiCommand::Xwhmapi,
            &["--user=alice", "accounts", "list"],
            None,
        )
        .unwrap_err();
        assert!(e2.message.contains("not an option of xwhmapi"));

        let c = parse_call(
            CliApiCommand::Xwhmapi,
            &["--reseller=r1", "accounts", "list"],
            None,
        )
        .unwrap();
        assert_eq!(
            c.act_as,
            Some(ActAs {
                kind: ActAsKind::Reseller,
                name: "r1".to_string()
            })
        );

        assert!(
            parse_call(
                CliApiCommand::Xuapi,
                &["--user=Bad Name", "cron", "list"],
                None
            )
            .is_err()
        );
        assert!(
            parse_call(
                CliApiCommand::Xuapi,
                &["--user=a", "--user=b", "cron", "list"],
                None
            )
            .is_err()
        );
        assert!(parse_call(CliApiCommand::Xuapi, &["--bogus", "cron", "list"], None).is_err());

        let e3 = parse_call(CliApiCommand::Xuapi, &["cron", "nosuch"], None).unwrap_err();
        assert!(e3.message.contains("unknown function"));
    }

    #[test]
    fn lists_module_functions_and_rejects_unknown_module() {
        let out = list_functions(CliApiCommand::Xuapi, Some("cron")).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert!(lines.contains(&"cron list\tGET /api/account/cron"));
        assert!(lines.contains(&"cron run\tPOST /api/account/cron/{id}/run"));

        let all = list_functions(CliApiCommand::Xwhmapi, None).unwrap();
        assert_eq!(all.lines().count(), XWHMAPI_FUNCTIONS.len());

        assert!(list_functions(CliApiCommand::Xuapi, Some("nosuch")).is_err());
    }

    #[tokio::test]
    async fn run_cli_api_maps_status_codes_and_formats_output() {
        let mut io_ok = MockIo::new(None, Some("alice"));
        let code = run_cli_api(
            CliApiCommand::Xuapi,
            &s(&["cron", "list"]),
            &mut io_ok,
            |_| async {
                Ok(CliResponse {
                    status: 200,
                    content_type: "application/json; charset=utf-8".to_string(),
                    body: br#"{"jobs":[]}"#.to_vec(),
                })
            },
        )
        .await;
        assert_eq!(code, EXIT_OK);
        let parsed: Value = serde_json::from_str(&io_ok.stdout_str()).unwrap();
        assert_eq!(parsed, json!({ "status": 200, "data": { "jobs": [] } }));

        let mut io_refused = MockIo::new(None, Some("alice"));
        let code = run_cli_api(
            CliApiCommand::Xuapi,
            &s(&["cron", "list"]),
            &mut io_refused,
            |_| async {
                Ok(CliResponse {
                    status: 403,
                    content_type: "application/problem+json".to_string(),
                    body: br#"{"code":"FORBIDDEN"}"#.to_vec(),
                })
            },
        )
        .await;
        assert_eq!(code, EXIT_REFUSED);
        let parsed: Value = serde_json::from_str(&io_refused.stdout_str()).unwrap();
        assert_eq!(
            parsed,
            json!({ "status": 403, "error": { "code": "FORBIDDEN" } })
        );

        let mut io_5xx = MockIo::new(None, Some("alice"));
        let code = run_cli_api(
            CliApiCommand::Xuapi,
            &s(&["cron", "list"]),
            &mut io_5xx,
            |_| async {
                Ok(CliResponse {
                    status: 503,
                    content_type: "application/json".to_string(),
                    body: b"{}".to_vec(),
                })
            },
        )
        .await;
        assert_eq!(code, EXIT_FAILED);

        let mut io_err = MockIo::new(None, Some("alice"));
        let code = run_cli_api(
            CliApiCommand::Xuapi,
            &s(&["cron", "list"]),
            &mut io_err,
            |_| async { Err(CliTransportError::new("connect ENOENT")) },
        )
        .await;
        assert_eq!(code, EXIT_FAILED);
        assert!(io_err.stderr.contains("unreachable"));

        let mut io_raw = MockIo::new(None, Some("alice"));
        let code = run_cli_api(
            CliApiCommand::Xuapi,
            &s(&["cron", "list"]),
            &mut io_raw,
            |_| async {
                Ok(CliResponse {
                    status: 200,
                    content_type: "text/csv".to_string(),
                    body: b"a,b\n".to_vec(),
                })
            },
        )
        .await;
        assert_eq!(code, EXIT_OK);
        assert_eq!(io_raw.stdout_str(), "a,b\n");
        assert!(io_raw.stderr.contains("HTTP 200 text/csv"));

        let mut io_usage = MockIo::new(None, Some("alice"));
        let code = run_cli_api(
            CliApiCommand::Xuapi,
            &s(&["cron"]),
            &mut io_usage,
            |_| async { panic!("must not connect") },
        )
        .await;
        assert_eq!(code, EXIT_USAGE);

        let mut io_help = MockIo::new(None, Some("alice"));
        let code = run_cli_api(
            CliApiCommand::Xuapi,
            &s(&["--help"]),
            &mut io_help,
            |_| async { panic!("must not connect") },
        )
        .await;
        assert_eq!(code, EXIT_OK);
        assert!(io_help.stdout_str().contains("Usage: xuapi"));

        let mut io_list = MockIo::new(None, Some("alice"));
        let code = run_cli_api(
            CliApiCommand::Xuapi,
            &s(&["list", "cron"]),
            &mut io_list,
            |_| async { panic!("must not connect") },
        )
        .await;
        assert_eq!(code, EXIT_OK);
        assert!(
            io_list
                .stdout_str()
                .contains("cron list\tGET /api/account/cron")
        );
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let pid = std::process::id();
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir().join(format!("{prefix}-{pid}-{nanos}"));
            std::fs::create_dir_all(&dir).expect("create temp socket dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Debug, Clone)]
    struct RecordedRequest {
        method: String,
        uri: String,
        headers: HashMap<String, String>,
        body: Vec<u8>,
    }

    async fn spawn_mock_unix_server(
        socket_path: &Path,
        next_response: Arc<Mutex<(u16, String, Vec<u8>)>>,
    ) -> (
        Arc<Mutex<Vec<RecordedRequest>>>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let listener = UnixListener::bind(socket_path).expect("bind test unix socket");
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let recorded_clone = recorded.clone();
        let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut stop_rx => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else { break };
                        let rec = recorded_clone.clone();
                        let resp_cfg = next_response.clone();
                        tokio::spawn(async move {
                            let io = TokioIo::new(stream);
                            let svc = service_fn(move |req: Request<Incoming>| {
                                let rec = rec.clone();
                                let resp_cfg = resp_cfg.clone();
                                async move {
                                    let method = req.method().to_string();
                                    let uri = req
                                        .uri()
                                        .path_and_query()
                                        .map_or_else(|| "/".to_string(), |pq| pq.as_str().to_string());
                                    let mut headers = HashMap::new();
                                    for (k, v) in req.headers() {
                                        if let Ok(vs) = v.to_str() {
                                            headers.insert(k.as_str().to_ascii_lowercase(), vs.to_string());
                                        }
                                    }
                                    let body = read_incoming_body(req.into_body()).await.unwrap_or_default();
                                    rec.lock().unwrap().push(RecordedRequest {
                                        method,
                                        uri,
                                        headers,
                                        body,
                                    });
                                    let (status, ct, resp_body) = resp_cfg.lock().unwrap().clone();
                                    let resp = hyper::Response::builder()
                                        .status(status)
                                        .header("content-type", ct)
                                        .body(BytesBody::new(Bytes::from(resp_body)))
                                        .unwrap();
                                    Ok::<_, Infallible>(resp)
                                }
                            });
                            let _ = hyper::server::conn::http1::Builder::new()
                                .serve_connection(io, svc)
                                .await;
                        });
                    }
                }
            }
        });

        (recorded, stop_tx)
    }

    #[tokio::test]
    async fn unix_socket_roundtrip_forwards_act_as_and_stdin_secret_and_exit_codes() {
        let dir = TempDir::new("xpanel-cli-rt");
        let xuapi_sock = socket_path_for(CliApiCommand::Xuapi, Some(dir.0.to_str().unwrap()));
        let xwhmapi_sock = socket_path_for(CliApiCommand::Xwhmapi, Some(dir.0.to_str().unwrap()));

        let next_resp = Arc::new(Mutex::new((
            201u16,
            "application/json; charset=utf-8".to_string(),
            br#"{"created":true}"#.to_vec(),
        )));
        let (xuapi_rec, xuapi_stop) = spawn_mock_unix_server(&xuapi_sock, next_resp.clone()).await;
        let (xwhmapi_rec, xwhmapi_stop) =
            spawn_mock_unix_server(&xwhmapi_sock, next_resp.clone()).await;

        // 1. xuapi --user=alice POST with key=@- secret -> exit 0, x-xpanel-act-as: user:alice
        let mut io1 = MockIo::new(Some("super-secret-pw\n"), Some("root"));
        let code1 = run_cli_api(
            CliApiCommand::Xuapi,
            &s(&[
                "--user=alice",
                "database-engines",
                "postgresql_users_create",
                "name=alice_app",
                "password=@-",
            ]),
            &mut io1,
            |call| {
                let sock = xuapi_sock.clone();
                async move { send_unix_http_request(&sock, &call).await }
            },
        )
        .await;
        assert_eq!(code1, EXIT_OK);
        let out1: Value = serde_json::from_str(&io1.stdout_str()).unwrap();
        assert_eq!(out1, json!({ "status": 201, "data": { "created": true } }));
        {
            let reqs = xuapi_rec.lock().unwrap();
            assert_eq!(reqs.len(), 1);
            assert_eq!(reqs[0].method, "POST");
            assert_eq!(
                reqs[0].uri,
                "/api/account/database-engines/postgresql/users"
            );
            assert_eq!(
                reqs[0].headers.get("x-xpanel-act-as").map(String::as_str),
                Some("user:alice")
            );
            let sent_json: Value = serde_json::from_slice(&reqs[0].body).unwrap();
            assert_eq!(
                sent_json,
                json!({ "name": "alice_app", "password": "super-secret-pw" })
            );
        }

        // 2. xwhmapi --reseller=res1 GET with 403 -> exit 2, x-xpanel-act-as: reseller:res1
        *next_resp.lock().unwrap() = (
            403,
            "application/problem+json; charset=utf-8".to_string(),
            br#"{"code":"FORBIDDEN","detail":"denied"}"#.to_vec(),
        );
        let mut io2 = MockIo::new(None, None);
        let code2 = run_cli_api(
            CliApiCommand::Xwhmapi,
            &s(&["--reseller=res1", "accounts", "list", "status=active"]),
            &mut io2,
            |call| {
                let sock = xwhmapi_sock.clone();
                async move { send_unix_http_request(&sock, &call).await }
            },
        )
        .await;
        assert_eq!(code2, EXIT_REFUSED);
        let out2: Value = serde_json::from_str(&io2.stdout_str()).unwrap();
        assert_eq!(
            out2,
            json!({ "status": 403, "error": { "code": "FORBIDDEN", "detail": "denied" } })
        );
        {
            let reqs = xwhmapi_rec.lock().unwrap();
            assert_eq!(reqs.len(), 1);
            assert_eq!(reqs[0].method, "GET");
            assert_eq!(reqs[0].uri, "/api/accounts?status=active");
            assert_eq!(
                reqs[0].headers.get("x-xpanel-act-as").map(String::as_str),
                Some("reseller:res1")
            );
            assert!(reqs[0].body.is_empty());
        }

        // 3. 500 server error -> exit 3
        *next_resp.lock().unwrap() = (
            500,
            "application/json".to_string(),
            br#"{"code":"INTERNAL"}"#.to_vec(),
        );
        let mut io3 = MockIo::new(None, None);
        let xwhmapi_sock2 = socket_path_for(CliApiCommand::Xwhmapi, Some(dir.0.to_str().unwrap()));
        let code3 = run_cli_api(
            CliApiCommand::Xwhmapi,
            &s(&["accounts", "list"]),
            &mut io3,
            |call| {
                let sock = xwhmapi_sock2.clone();
                async move { send_unix_http_request(&sock, &call).await }
            },
        )
        .await;
        assert_eq!(code3, EXIT_FAILED);
        let out3: Value = serde_json::from_str(&io3.stdout_str()).unwrap();
        assert_eq!(
            out3,
            json!({ "status": 500, "error": { "code": "INTERNAL" } })
        );

        // 4. Unreachable socket -> exit 3
        let missing_sock = dir.0.join("missing.sock");
        let mut io4 = MockIo::new(None, Some("alice"));
        let code4 = run_cli_api(
            CliApiCommand::Xuapi,
            &s(&["cron", "list"]),
            &mut io4,
            |call| {
                let sock = missing_sock.clone();
                async move { send_unix_http_request(&sock, &call).await }
            },
        )
        .await;
        assert_eq!(code4, EXIT_FAILED);
        assert!(io4.stderr.contains("unreachable"));

        // 5. Usage error (CLI secret) -> exit 1 without connecting
        let mut io5 = MockIo::new(None, Some("alice"));
        let code5 = run_cli_api(
            CliApiCommand::Xuapi,
            &s(&["POST", "/api/account/team", "password=plaintext"]),
            &mut io5,
            |_| async { panic!("must not connect on usage error") },
        )
        .await;
        assert_eq!(code5, EXIT_USAGE);
        assert!(io5.stderr.contains("standard input"));

        let _ = xuapi_stop.send(());
        let _ = xwhmapi_stop.send(());
    }
}
