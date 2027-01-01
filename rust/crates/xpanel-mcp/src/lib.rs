//! Model Context Protocol server for xPanel.
//!
//! Its tools and resources are the API contract ([`xpanel_contract`]) filtered by the caller's
//! access: the role the credential inherits, its scopes, a reseller's ACL and a token's account
//! limit. A tool call becomes one ordinary API request sent by a [`Dispatch`], so the server
//! authorizes, validates and audits it exactly as any other call; this crate decides only what is
//! worth offering, never what is allowed.
//!
//! Both protocol eras are answered on one endpoint: the stateless 2026-07-28 protocol (version
//! in each request's `_meta`, `server/discover`) and the `initialize` handshake of 2025-11-25 and
//! earlier. The server keeps no session either way.

use std::future::Future;

use serde_json::{Map, Value, json};
use xpanel_contract::{AccessView, Effect, Operation};

pub const PROTOCOL_VERSION: &str = "2026-07-28";
/// Handshake versions answered with `initialize`, newest first.
pub const PRIOR_PROTOCOL_VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];
const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const PAGE: usize = 100;
const MAX_REPLY_TEXT: usize = 200 * 1024;

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const UNSUPPORTED_VERSION: i64 = -32022;

/// One API reply.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub status: u16,
    pub body: Value,
}

/// Sends one API request as the caller: `/api/...?query` with an optional JSON body.
pub trait Dispatch: Sync {
    fn call(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<Map<String, Value>>,
    ) -> impl Future<Output = Reply> + Send;
}

/// How operations become tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolMode {
    /// Four tools: find, describe, read and change an operation. Fits any client.
    Catalog,
    /// One tool per operation, with its own annotations and input schema.
    Operations,
}

impl ToolMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "catalog" => Some(Self::Catalog),
            "operations" => Some(Self::Operations),
            _ => None,
        }
    }
}

pub struct Server<'a, D: Dispatch> {
    pub access: &'a AccessView,
    pub mode: ToolMode,
    pub dispatch: &'a D,
}

/// A JSON-RPC error answer.
pub fn error(id: Value, code: i64, message: &str, data: Option<Value>) -> Value {
    let mut err = json!({ "code": code, "message": message });
    if let Some(d) = data {
        err["data"] = d;
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": err })
}

type Failure = (i64, String);
type Handled = Result<Value, Failure>;

fn invalid(message: impl Into<String>) -> Failure {
    (INVALID_PARAMS, message.into())
}

fn server_info() -> Value {
    json!({
        "name": "xpanel",
        "title": "xPanel",
        "version": xpanel_os::panel_release::version(),
        "description": "Manage this hosting server through its API, within the access of your credential.",
    })
}

fn encode(value: &str, keep_slash: bool) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b'/' if keep_slash => "/".to_owned(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(b) = value
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// The request path of `op` with `params` filled and `query` appended.
pub fn request_path(
    op: &Operation,
    params: &Map<String, Value>,
    query: &Map<String, Value>,
) -> Result<String, String> {
    let mut path = String::with_capacity(op.path.len() + 32);
    let mut rest = op.path;
    while let Some(open) = rest.find('{') {
        path.push_str(&rest[..open]);
        let close = rest[open..].find('}').ok_or("bad path template")? + open;
        let raw = &rest[open + 1..close];
        let (name, wildcard) = match raw.strip_prefix('*') {
            Some(n) => (n, true),
            None => (raw, false),
        };
        let value = params
            .get(name)
            .and_then(text_of)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| format!("the path parameter {name} is required"))?;
        if (!wildcard && value.contains('/')) || value.split('/').any(|s| s == ".." || s == ".") {
            return Err(format!(
                "the path parameter {name} must not hold path segments"
            ));
        }
        path.push_str(&encode(&value, wildcard));
        rest = &rest[close + 1..];
    }
    path.push_str(rest);
    let pairs: Vec<String> = query
        .iter()
        .filter_map(|(k, v)| {
            text_of(v).map(|t| format!("{}={}", encode(k, false), encode(&t, false)))
        })
        .collect();
    if !pairs.is_empty() {
        path.push('?');
        path.push_str(&pairs.join("&"));
    }
    Ok(path)
}

fn annotations(op: &Operation) -> Value {
    json!({
        "title": op.summary,
        "readOnlyHint": op.effect == Effect::Read,
        "destructiveHint": op.effect == Effect::Destructive,
        "idempotentHint": op.idempotent,
        "openWorldHint": false,
    })
}

fn operation_schema(op: &Operation) -> Value {
    let mut props = Map::new();
    let mut required: Vec<Value> = Vec::new();
    for p in &op.path_params {
        props.insert((*p).to_owned(), json!({ "type": "string", "minLength": 1 }));
        required.push(json!(p));
    }
    props.insert(
        "query".to_owned(),
        json!({
            "type": "object", "description": "Query string values.",
            "additionalProperties": { "type": ["string", "number", "boolean"] },
        }),
    );
    if op.method != "GET" {
        let mut body = op.body();
        body["description"] = json!("The JSON request body.");
        props.insert("body".to_owned(), body);
    }
    if op.effect == Effect::Destructive {
        props.insert(
            "confirm".to_owned(),
            json!({ "const": op.id, "description": "Repeat the operation id once a person has approved this change." }),
        );
        required.push(json!("confirm"));
    }
    json!({ "type": "object", "properties": props, "required": required, "additionalProperties": false })
}

fn brief(op: &Operation) -> Value {
    json!({
        "operation": op.id, "summary": op.summary, "method": op.method, "path": op.path,
        "params": op.path_params, "scope": op.scope, "effect": op.effect,
    })
}

/// Search only the operations offered by the caller, before applying the page limit.
pub fn search<'a>(
    operations: impl Iterator<Item = &'a Operation>,
    args: &Map<String, Value>,
) -> Value {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    let effect = args.get("effect").cloned();
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(25, |n| n.clamp(1, 100) as usize);
    let found: Vec<Value> = operations
        .filter(|op| effect.is_none() || serde_json::to_value(op.effect).ok() == effect)
        .filter(|op| {
            let hay = format!("{} {} {}", op.id, op.summary, op.path).to_ascii_lowercase();
            words.iter().all(|w| hay.contains(w))
        })
        .take(limit)
        .map(brief)
        .collect();
    json!({ "operations": found })
}

pub fn catalog_tools() -> Vec<Value> {
    let call_props = json!({
        "operation": { "type": "string", "description": "An operation id from find_operations." },
        "params": { "type": "object", "description": "Path parameters by name." },
        "query": { "type": "object", "description": "Query string values." },
    });
    let mut change_props = call_props.clone();
    change_props["body"] = json!({ "type": "object", "description": "The JSON request body." });
    change_props["confirm"] = json!({
        "type": "string",
        "description": "For a destructive operation: its id, sent only after a person approved the change.",
    });
    vec![
        json!({
            "name": "find_operations",
            "title": "Find operations",
            "description": "Search the operations this credential may call, by words in their id, summary or path.",
            "inputSchema": { "type": "object", "properties": {
                "query": { "type": "string" },
                "effect": { "enum": ["read", "write", "destructive"] },
                "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
            }, "additionalProperties": false },
            "annotations": { "readOnlyHint": true, "openWorldHint": false },
        }),
        json!({
            "name": "describe_operation",
            "title": "Describe an operation",
            "description": "Show one operation's method, path, parameters, request fields, scope and effect.",
            "inputSchema": { "type": "object", "properties": { "operation": { "type": "string" } }, "required": ["operation"], "additionalProperties": false },
            "annotations": { "readOnlyHint": true, "openWorldHint": false },
        }),
        json!({
            "name": "read",
            "title": "Read",
            "description": "Call a read operation (GET). It changes nothing.",
            "inputSchema": { "type": "object", "properties": call_props, "required": ["operation"], "additionalProperties": false },
            "annotations": { "readOnlyHint": true, "idempotentHint": true, "openWorldHint": false },
        }),
        json!({
            "name": "change",
            "title": "Change",
            "description": "Call an operation that changes the server. A destructive one runs only with confirm set to its id, after a person approved it.",
            "inputSchema": { "type": "object", "properties": change_props, "required": ["operation"], "additionalProperties": false },
            "annotations": { "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": false },
        }),
    ]
}

fn object_arg(args: &Map<String, Value>, key: &str) -> Result<Map<String, Value>, Failure> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Object(m)) => Ok(m.clone()),
        Some(_) => Err(invalid(format!("{key} must be an object"))),
    }
}

fn tool_result(text: String, structured: Value, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "structuredContent": structured, "isError": is_error })
}

/// One page of `items` from the opaque `cursor` (an offset), and the next cursor.
fn paged(items: Vec<Value>, key: &str, cursor: Option<&Value>) -> Handled {
    let start = match cursor {
        None | Some(Value::Null) => 0,
        Some(Value::String(c)) => c
            .parse::<usize>()
            .ok()
            .filter(|n| *n <= items.len())
            .ok_or_else(|| invalid("invalid cursor"))?,
        Some(_) => return Err(invalid("invalid cursor")),
    };
    let end = (start + PAGE).min(items.len());
    let mut out = json!({ key: items[start..end] });
    if end < items.len() {
        out["nextCursor"] = json!(end.to_string());
    }
    Ok(out)
}

const RESOURCE_PREFIX: &str = "xpanel://op/";
const ACCESS_URI: &str = "xpanel://access";

impl<D: Dispatch> Server<'_, D> {
    fn find(&self, id: &str) -> Result<&'static Operation, Failure> {
        self.access
            .operations()
            .find(|op| op.id == id)
            .ok_or_else(|| invalid(format!("unknown operation {id}")))
    }

    fn instructions(&self) -> String {
        format!(
            "You act as {} ({}) on the xPanel {} API, with {} operations available. Use \
             find_operations, then describe_operation, then read or change. The server \
             authorizes and audits every call as a call of this credential. Destructive \
             operations need a person's approval: ask first, then send confirm with the \
             operation id. Errors are RFC 9457 problems; stateChanged false means nothing \
             changed.",
            self.access.username,
            self.access.role.as_str(),
            self.access.surface.as_str(),
            self.access.operations().count(),
        )
    }

    fn capabilities() -> Value {
        json!({ "tools": { "listChanged": false }, "resources": { "listChanged": false } })
    }

    /// Answers one JSON-RPC message; `None` for a notification or a stray response.
    pub async fn handle(&self, message: &Value) -> Option<Value> {
        let Some(obj) = message.as_object() else {
            return Some(error(
                Value::Null,
                INVALID_REQUEST,
                "a JSON-RPC object is required",
                None,
            ));
        };
        let method = obj.get("method").and_then(Value::as_str);
        let (Some(method), Some(id)) = (method, obj.get("id").cloned()) else {
            return if method.is_some() || obj.contains_key("result") || obj.contains_key("error") {
                None
            } else {
                Some(error(
                    Value::Null,
                    INVALID_REQUEST,
                    "method is required",
                    None,
                ))
            };
        };
        let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
        let modern = params
            .get("_meta")
            .and_then(|m| m.get(META_VERSION))
            .and_then(Value::as_str);
        if let Some(version) = modern
            && version != PROTOCOL_VERSION
        {
            return Some(error(
                id,
                UNSUPPORTED_VERSION,
                "Unsupported protocol version",
                Some(json!({ "supported": [PROTOCOL_VERSION], "requested": version })),
            ));
        }
        match self.answer(method, &params, modern.is_some()).await {
            Ok(mut result) => {
                if modern.is_some() {
                    result["resultType"] = json!("complete");
                    result["_meta"] =
                        json!({ "io.modelcontextprotocol/serverInfo": server_info() });
                    if method != "tools/call" {
                        // Answers depend on the credential: never shared between callers.
                        result["ttlMs"] = json!(60_000);
                        result["cacheScope"] = json!("private");
                    }
                }
                Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
            }
            Err((code, msg)) => Some(error(id, code, &msg, None)),
        }
    }

    async fn answer(&self, method: &str, params: &Value, modern: bool) -> Handled {
        match method {
            "initialize" if !modern => {
                let asked = params.get("protocolVersion").and_then(Value::as_str);
                let version = asked
                    .filter(|v| PRIOR_PROTOCOL_VERSIONS.contains(v))
                    .unwrap_or(PRIOR_PROTOCOL_VERSIONS[0]);
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": Self::capabilities(),
                    "serverInfo": server_info(),
                    "instructions": self.instructions(),
                }))
            }
            "ping" if !modern => Ok(json!({})),
            "server/discover" => Ok(json!({
                "supportedVersions": [PROTOCOL_VERSION],
                "capabilities": Self::capabilities(),
                "instructions": self.instructions(),
            })),
            "tools/list" => paged(self.tools(), "tools", params.get("cursor")),
            "tools/call" => self.tools_call(params).await,
            "resources/list" => paged(self.resources(), "resources", params.get("cursor")),
            "resources/templates/list" => {
                paged(self.templates(), "resourceTemplates", params.get("cursor"))
            }
            "resources/read" => self.resources_read(params).await,
            _ => Err((METHOD_NOT_FOUND, format!("method not found: {method}"))),
        }
    }

    fn tools(&self) -> Vec<Value> {
        match self.mode {
            ToolMode::Catalog => catalog_tools(),
            ToolMode::Operations => self
                .access
                .operations()
                .map(|op| {
                    json!({
                        "name": op.id,
                        "title": op.summary,
                        "description": format!("{} {} (scope {})", op.method, op.path, op.scope),
                        "inputSchema": operation_schema(op),
                        "annotations": annotations(op),
                    })
                })
                .collect(),
        }
    }

    async fn tools_call(&self, params: &Value) -> Handled {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("name is required"))?;
        let args = match params.get("arguments") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(m)) => m.clone(),
            Some(_) => return Err(invalid("arguments must be an object")),
        };
        let operation_arg = || args.get("operation").and_then(Value::as_str).unwrap_or("");
        match (self.mode, name) {
            (ToolMode::Catalog, "find_operations") => Ok(self.find_operations(&args)),
            (ToolMode::Catalog, "describe_operation") => {
                let op = self.find(operation_arg())?;
                let mut view = serde_json::to_value(op).unwrap_or_default();
                if op.method != "GET" {
                    view["body"] = op.body();
                }
                view["reply"] = op.reply();
                Ok(tool_result(view.to_string(), view, false))
            }
            (ToolMode::Catalog, "read" | "change") => {
                let op = self.find(operation_arg())?;
                if (name == "read") != (op.effect == Effect::Read) {
                    let other = if name == "read" { "change" } else { "read" };
                    return Ok(tool_result(
                        format!("{} is called with the {other} tool", op.id),
                        json!({ "error": "wrong-tool", "tool": other }),
                        true,
                    ));
                }
                self.run(op, &object_arg(&args, "params")?, &args).await
            }
            (ToolMode::Catalog, _) => Err(invalid(format!("unknown tool {name}"))),
            (ToolMode::Operations, _) => self.run(self.find(name)?, &args, &args).await,
        }
    }

    fn find_operations(&self, args: &Map<String, Value>) -> Value {
        let view = search(self.access.operations(), args);
        tool_result(view.to_string(), view, false)
    }

    /// One call of `op`: path parameters from `params`; `query`, `body` and `confirm` from `args`.
    async fn run(
        &self,
        op: &Operation,
        params: &Map<String, Value>,
        args: &Map<String, Value>,
    ) -> Handled {
        if op.effect == Effect::Destructive
            && args.get("confirm").and_then(Value::as_str) != Some(op.id.as_str())
        {
            return Ok(tool_result(
                format!(
                    "{id} is destructive: ask a person to approve it, then call again with confirm set to \"{id}\"",
                    id = op.id
                ),
                json!({ "error": "confirmation-required", "operation": op.id }),
                true,
            ));
        }
        let query = object_arg(args, "query")?;
        let path = request_path(op, params, &query).map_err(invalid)?;
        let body = if op.method == "GET" {
            None
        } else {
            Some(object_arg(args, "body")?)
        };
        let reply = self.dispatch.call(op.method, &path, body).await;
        let mut text = serde_json::to_string_pretty(&reply.body).unwrap_or_default();
        if text.len() > MAX_REPLY_TEXT {
            let cut = (0..=MAX_REPLY_TEXT)
                .rev()
                .find(|i| text.is_char_boundary(*i))
                .unwrap_or(0);
            text.truncate(cut);
            text.push_str("\n... (cut; the structured result is complete)");
        }
        Ok(tool_result(
            format!("HTTP {}\n{text}", reply.status),
            json!({ "status": reply.status, "body": reply.body }),
            reply.status >= 400,
        ))
    }

    fn reads(&self) -> impl Iterator<Item = &'static Operation> + '_ {
        self.access
            .operations()
            .filter(|op| op.effect == Effect::Read)
    }

    fn resources(&self) -> Vec<Value> {
        let mut items = vec![json!({
            "uri": ACCESS_URI, "name": "access", "title": "Your access",
            "description": "The role, scopes and account limit of this credential.",
            "mimeType": "application/json",
        })];
        items.extend(self.reads().filter(|op| op.path_params.is_empty()).map(|op| {
            json!({
                "uri": format!("{RESOURCE_PREFIX}{}", op.id), "name": op.id, "title": op.summary,
                "mimeType": "application/json",
            })
        }));
        items
    }

    fn templates(&self) -> Vec<Value> {
        self.reads()
            .filter(|op| !op.path_params.is_empty())
            .map(|op| {
                let vars: String = op.path_params.iter().map(|p| format!("/{{{p}}}")).collect();
                json!({
                    "uriTemplate": format!("{RESOURCE_PREFIX}{}{vars}", op.id),
                    "name": op.id, "title": op.summary, "mimeType": "application/json",
                })
            })
            .collect()
    }

    async fn resources_read(&self, params: &Value) -> Handled {
        let uri = params
            .get("uri")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("uri is required"))?;
        let not_found = || invalid(format!("resource not found: {uri}"));
        let body = if uri == ACCESS_URI {
            serde_json::to_value(self.access).unwrap_or_default()
        } else {
            let rest = uri.strip_prefix(RESOURCE_PREFIX).ok_or_else(not_found)?;
            let (id, tail) = rest.split_once('/').unwrap_or((rest, ""));
            let op = self.reads().find(|op| op.id == id).ok_or_else(not_found)?;
            let mut values: Vec<String> = if tail.is_empty() {
                Vec::new()
            } else {
                tail.split('/').map(decode).collect()
            };
            // A trailing wildcard parameter takes the rest of the URI, slashes included.
            if op.path.contains("{*") && values.len() > op.path_params.len() {
                let joined = values.split_off(op.path_params.len() - 1).join("/");
                values.push(joined);
            }
            if values.len() != op.path_params.len() {
                return Err(not_found());
            }
            let filled: Map<String, Value> = op
                .path_params
                .iter()
                .zip(values)
                .map(|(k, v)| ((*k).to_owned(), json!(v)))
                .collect();
            let path = request_path(op, &filled, &Map::new()).map_err(invalid)?;
            let reply = self.dispatch.call("GET", &path, None).await;
            if reply.status >= 400 {
                return Err(invalid(format!("HTTP {}: {}", reply.status, reply.body)));
            }
            reply.body
        };
        Ok(json!({ "contents": [{
            "uri": uri, "mimeType": "application/json",
            "text": serde_json::to_string_pretty(&body).unwrap_or_default(),
        }] }))
    }
}

#[cfg(test)]
mod tests;
