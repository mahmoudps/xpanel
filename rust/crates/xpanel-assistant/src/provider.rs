//! The AI providers behind one shape: Anthropic Messages, OpenAI Responses, DeepSeek Chat
//! Completions and Gemini `generateContent`, all non-streaming JSON with tool calls.
//!
//! A run keeps the provider's own message items and sends them back unchanged, so what each
//! provider requires to be echoed (Claude thinking blocks, OpenAI reasoning items, DeepSeek
//! `reasoning_content`, Gemini `thoughtSignature`) is kept without being understood here.
//! Catalog facts were read from each provider's documentation on 2026-12-19, DeepSeek's on 2026-12-20.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::redact;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Anthropic,
    Openai,
    Deepseek,
    Gemini,
}

/// One model the panel knows, with list prices in micro-USD per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub id: &'static str,
    pub label: &'static str,
    pub input_price: u64,
    pub output_price: u64,
    pub context: u32,
    pub max_output: u32,
}

const fn m(
    id: &'static str,
    label: &'static str,
    input_usd_cents_per_mtok: u64,
    output_usd_cents_per_mtok: u64,
    context: u32,
    max_output: u32,
) -> Model {
    Model {
        id,
        label,
        input_price: input_usd_cents_per_mtok * 10_000,
        output_price: output_usd_cents_per_mtok * 10_000,
        context,
        max_output,
    }
}

const ANTHROPIC: &[Model] = &[
    m(
        "claude-opus-5-5",
        "Claude Opus 5.5",
        400,
        2000,
        1_000_000,
        128_000,
    ),
    m(
        "claude-sonnet-5-5",
        "Claude Sonnet 5.5",
        200,
        1000,
        1_000_000,
        128_000,
    ),
    m(
        "claude-haiku-5-5",
        "Claude Haiku 5.5",
        10,
        50,
        1_000_000,
        128_000,
    ),
];
const OPENAI: &[Model] = &[
    m(
        "gpt-6.3-astra",
        "GPT-6.3 Astra",
        800,
        4000,
        1_050_000,
        128_000,
    ),
    m("gpt-6.2-sol", "GPT-6.2 Sol", 200, 1000, 1_050_000, 128_000),
    m(
        "gpt-6.1-terra",
        "GPT-6.1 Terra",
        100,
        500,
        1_050_000,
        128_000,
    ),
    m("gpt-6-luna", "GPT-6 Luna", 10, 50, 1_050_000, 128_000),
];
// Peak-hour prices, so a budget never spends more than it says.
const DEEPSEEK: &[Model] = &[
    m(
        "deepseek-flash",
        "DeepSeek V4.1 Flash",
        30,
        120,
        1_000_000,
        384_000,
    ),
    m(
        "deepseek-v4-pro",
        "DeepSeek V4 Pro",
        132,
        396,
        1_000_000,
        384_000,
    ),
];
const GEMINI: &[Model] = &[
    m(
        "gemini-4-carbon",
        "Gemini 4 Carbon",
        400,
        2000,
        1_048_576,
        65_536,
    ),
    m(
        "gemini-4-neon",
        "Gemini 4 Neon",
        300,
        1500,
        1_048_576,
        65_536,
    ),
    m(
        "gemini-helium",
        "Gemini Helium",
        150,
        750,
        1_048_576,
        65_536,
    ),
    m(
        "gemini-3.5-flash-lite",
        "Gemini 3.5 Flash-Lite",
        30,
        250,
        1_048_576,
        65_536,
    ),
];

const ANTHROPIC_VERSION: &str = "2026-10-21";

impl Provider {
    pub const ALL: [Self; 4] = [Self::Anthropic, Self::Openai, Self::Deepseek, Self::Gemini];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Openai => "openai",
            Self::Deepseek => "deepseek",
            Self::Gemini => "gemini",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == raw)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Anthropic => "Anthropic Claude",
            Self::Openai => "OpenAI",
            Self::Deepseek => "DeepSeek",
            Self::Gemini => "Google Gemini",
        }
    }

    /// Known models, the default first.
    pub const fn models(self) -> &'static [Model] {
        match self {
            Self::Anthropic => ANTHROPIC,
            Self::Openai => OPENAI,
            Self::Deepseek => DEEPSEEK,
            Self::Gemini => GEMINI,
        }
    }

    pub const fn default_model(self) -> &'static Model {
        &self.models()[0]
    }

    pub fn model(self, id: &str) -> Option<&'static Model> {
        self.models().iter().find(|m| m.id == id)
    }

    /// The only host the panel sends this provider's requests to.
    pub const fn host(self) -> &'static str {
        match self {
            Self::Anthropic => "api.anthropic.com",
            Self::Openai => "api.openai.com",
            Self::Deepseek => "api.deepseek.com",
            Self::Gemini => "generativelanguage.googleapis.com",
        }
    }

    /// The request URL; `model` must pass [`is_model_id`].
    pub fn url(self, model: &str) -> String {
        match self {
            Self::Anthropic => "https://api.anthropic.com/v1/messages".into(),
            Self::Openai => "https://api.openai.com/v1/responses".into(),
            Self::Deepseek => "https://api.deepseek.com/chat/completions".into(),
            Self::Gemini => format!(
                "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
            ),
        }
    }

    /// Request headers with the key; they go to curl only on standard input.
    pub fn headers(self, key: &str) -> Vec<(String, String)> {
        let mut h = vec![
            ("Content-Type".to_owned(), "application/json".to_owned()),
            ("Accept".to_owned(), "application/json".to_owned()),
        ];
        match self {
            Self::Anthropic => {
                h.push(("x-api-key".into(), key.into()));
                h.push(("anthropic-version".into(), ANTHROPIC_VERSION.into()));
            }
            Self::Openai | Self::Deepseek => {
                h.push(("Authorization".into(), format!("Bearer {key}")))
            }
            Self::Gemini => h.push(("x-goog-api-key".into(), key.into())),
        }
        h
    }
}

/// A model id the operator may name: letters, digits, `.`, `-`, `_` and `:`, up to 80.
pub fn is_model_id(raw: &str) -> bool {
    (1..=80).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':'))
        && raw.as_bytes()[0].is_ascii_alphanumeric()
}

/// A provider key as entered: printable ASCII without spaces, 16 to 512 bytes.
pub fn is_key(raw: &str) -> bool {
    (16..=512).contains(&raw.len()) && raw.bytes().all(|b| b.is_ascii_graphic())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema of the arguments.
    pub schema: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: Map<String, Value>,
    /// Set when the provider sent arguments that are not a JSON object.
    pub invalid: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolResult {
    pub id: String,
    pub name: String,
    pub text: String,
    pub is_error: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Input tokens, cached ones included.
    pub input: u64,
    /// Output tokens, reasoning included.
    pub output: u64,
}

impl Usage {
    pub fn add(&mut self, other: &Usage) {
        self.input += other.input;
        self.output += other.output;
    }

    pub const fn total(&self) -> u64 {
        self.input + self.output
    }

    /// The list-price cost in micro-USD, cached input billed as uncached.
    pub fn cost(&self, model: &Model) -> u64 {
        (u128::from(self.input) * u128::from(model.input_price)
            + u128::from(self.output) * u128::from(model.output_price))
        .div_ceil(1_000_000) as u64
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Done,
    Tools,
    Length,
    Refused,
}

/// One provider answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    /// The items to append to the run's history, as the provider sent them.
    pub messages: Vec<Value>,
    pub text: String,
    pub calls: Vec<ToolCall>,
    pub usage: Usage,
    pub stop: Stop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderError {
    pub status: Option<u16>,
    pub retryable: bool,
    pub message: String,
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.status {
            Some(s) => write!(f, "provider answered HTTP {s}: {}", self.message),
            None => write!(f, "provider request failed: {}", self.message),
        }
    }
}

/// The provider's error answer to `status`, with its message redacted and cut.
pub fn error_of(status: u16, body: &str) -> ProviderError {
    let parsed: Value = serde_json::from_str(body.trim()).unwrap_or(Value::Null);
    let err = parsed.get("error").unwrap_or(&parsed);
    let field = |k: &str| {
        err.get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let message = [field("message"), field("status"), field("type")]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_else(|| "no error message".into());
    let code = format!("{} {}", field("code"), field("type")).to_ascii_lowercase();
    let billing = ["insufficient_quota", "credit", "billing"]
        .iter()
        .any(|w| code.contains(w));
    ProviderError {
        status: Some(status),
        retryable: !billing && (status == 429 || status >= 500),
        message: redact::clip(&redact::text(&message), 300),
    }
}

pub fn user_text(p: Provider, text: &str) -> Value {
    match p {
        Provider::Gemini => json!({ "role": "user", "parts": [{ "text": text }] }),
        _ => json!({ "role": "user", "content": text }),
    }
}

/// The request body of one model turn.
pub fn body(
    p: Provider,
    model: &str,
    system: &str,
    tools: &[ToolSpec],
    messages: &[Value],
    max_tokens: u32,
) -> Value {
    match p {
        Provider::Anthropic => json!({
            "model": model,
            "max_tokens": max_tokens,
            // Caches the stable prefix: tools, system and earlier turns.
            "cache_control": { "type": "ephemeral" },
            "system": system,
            "tools": tools.iter().map(|t| json!({
                "name": t.name, "description": t.description, "input_schema": t.schema,
            })).collect::<Vec<_>>(),
            "messages": messages,
        }),
        Provider::Openai => json!({
            "model": model,
            "instructions": system,
            "input": messages,
            "tools": tools.iter().map(|t| json!({
                "type": "function", "name": t.name, "description": t.description, "parameters": t.schema,
            })).collect::<Vec<_>>(),
            "max_output_tokens": max_tokens,
            // Stateless: nothing is kept at OpenAI; reasoning comes back encrypted and is replayed.
            "store": false,
            "include": ["reasoning.encrypted_content"],
        }),
        Provider::Deepseek => {
            let mut all = vec![json!({ "role": "system", "content": system })];
            all.extend(messages.iter().cloned());
            json!({
                "model": model,
                "messages": all,
                "tools": tools.iter().map(|t| json!({
                    "type": "function",
                    "function": { "name": t.name, "description": t.description, "parameters": t.schema },
                })).collect::<Vec<_>>(),
                "max_tokens": max_tokens,
            })
        }
        Provider::Gemini => json!({
            "systemInstruction": { "parts": [{ "text": system }] },
            "contents": messages,
            "tools": [{ "functionDeclarations": tools.iter().map(|t| json!({
                "name": t.name, "description": t.description, "parametersJsonSchema": t.schema,
            })).collect::<Vec<_>>() }],
            "generationConfig": { "maxOutputTokens": max_tokens },
        }),
    }
}

/// The history items that answer `results`.
pub fn tool_results(p: Provider, results: &[ToolResult]) -> Vec<Value> {
    match p {
        Provider::Anthropic => vec![json!({
            "role": "user",
            "content": results.iter().map(|r| json!({
                "type": "tool_result", "tool_use_id": r.id, "content": r.text, "is_error": r.is_error,
            })).collect::<Vec<_>>(),
        })],
        Provider::Openai => results
            .iter()
            .map(|r| json!({ "type": "function_call_output", "call_id": r.id, "output": r.text }))
            .collect(),
        Provider::Deepseek => results
            .iter()
            .map(|r| json!({ "role": "tool", "tool_call_id": r.id, "content": r.text }))
            .collect(),
        Provider::Gemini => vec![json!({
            "role": "user",
            "parts": results.iter().map(|r| {
                let key = if r.is_error { "error" } else { "output" };
                let mut fr = json!({ "name": r.name, "response": { key: r.text } });
                if !r.id.starts_with("gemini-") {
                    fr["id"] = json!(r.id);
                }
                json!({ "functionResponse": fr })
            }).collect::<Vec<_>>(),
        })],
    }
}

fn unrecognized(what: &str) -> ProviderError {
    ProviderError {
        status: None,
        retryable: false,
        message: format!("the provider's answer has no {what}"),
    }
}

fn args_of(raw: &Value) -> (Map<String, Value>, Option<String>) {
    let parsed = match raw {
        Value::String(s) if s.trim().is_empty() => Ok(Value::Object(Map::new())),
        Value::String(s) => serde_json::from_str::<Value>(s).map_err(|e| e.to_string()),
        Value::Null => Ok(Value::Object(Map::new())),
        other => Ok(other.clone()),
    };
    match parsed {
        Ok(Value::Object(m)) => (m, None),
        Ok(_) => (Map::new(), Some("arguments must be a JSON object".into())),
        Err(e) => (Map::new(), Some(e)),
    }
}

fn u(v: &Value, ptr: &str) -> u64 {
    v.pointer(ptr).and_then(Value::as_u64).unwrap_or(0)
}

/// Reads one successful (2xx) answer.
pub fn parse(p: Provider, body: &Value) -> Result<Reply, ProviderError> {
    match p {
        Provider::Anthropic => {
            let content = body
                .get("content")
                .and_then(Value::as_array)
                .ok_or_else(|| unrecognized("content"))?;
            let mut text = String::new();
            let mut calls = Vec::new();
            for block in content {
                match block["type"].as_str() {
                    Some("text") => text.push_str(block["text"].as_str().unwrap_or_default()),
                    Some("tool_use") => {
                        let (args, invalid) = args_of(&block["input"]);
                        calls.push(ToolCall {
                            id: block["id"].as_str().unwrap_or_default().to_owned(),
                            name: block["name"].as_str().unwrap_or_default().to_owned(),
                            args,
                            invalid,
                        });
                    }
                    _ => {}
                }
            }
            let stop = match body["stop_reason"].as_str() {
                Some("tool_use") => Stop::Tools,
                Some("max_tokens") => Stop::Length,
                Some("refusal") => Stop::Refused,
                _ if !calls.is_empty() => Stop::Tools,
                _ => Stop::Done,
            };
            Ok(Reply {
                messages: vec![json!({ "role": "assistant", "content": content })],
                text,
                calls,
                usage: Usage {
                    input: u(body, "/usage/input_tokens")
                        + u(body, "/usage/cache_read_input_tokens")
                        + u(body, "/usage/cache_creation_input_tokens"),
                    output: u(body, "/usage/output_tokens"),
                },
                stop,
            })
        }
        Provider::Openai => {
            let output = body
                .get("output")
                .and_then(Value::as_array)
                .ok_or_else(|| unrecognized("output"))?;
            let mut text = String::new();
            let mut calls = Vec::new();
            let mut refused = false;
            for item in output {
                match item["type"].as_str() {
                    Some("message") => {
                        for part in item["content"].as_array().into_iter().flatten() {
                            match part["type"].as_str() {
                                Some("output_text") => {
                                    text.push_str(part["text"].as_str().unwrap_or_default())
                                }
                                Some("refusal") => refused = true,
                                _ => {}
                            }
                        }
                    }
                    Some("function_call") => {
                        let (args, invalid) = args_of(&item["arguments"]);
                        calls.push(ToolCall {
                            id: item["call_id"].as_str().unwrap_or_default().to_owned(),
                            name: item["name"].as_str().unwrap_or_default().to_owned(),
                            args,
                            invalid,
                        });
                    }
                    _ => {}
                }
            }
            let stop = if !calls.is_empty() {
                Stop::Tools
            } else if refused
                || body
                    .pointer("/incomplete_details/reason")
                    .and_then(Value::as_str)
                    == Some("content_filter")
            {
                Stop::Refused
            } else if body["status"].as_str() == Some("incomplete") {
                Stop::Length
            } else {
                Stop::Done
            };
            Ok(Reply {
                messages: output.clone(),
                text,
                calls,
                usage: Usage {
                    input: u(body, "/usage/input_tokens"),
                    output: u(body, "/usage/output_tokens"),
                },
                stop,
            })
        }
        Provider::Deepseek => {
            let choice = body
                .pointer("/choices/0")
                .ok_or_else(|| unrecognized("choices"))?;
            let message = choice
                .get("message")
                .ok_or_else(|| unrecognized("message"))?;
            let calls: Vec<ToolCall> = message["tool_calls"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| {
                    let (args, invalid) = args_of(&c["function"]["arguments"]);
                    ToolCall {
                        id: c["id"].as_str().unwrap_or_default().to_owned(),
                        name: c["function"]["name"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                        args,
                        invalid,
                    }
                })
                .collect();
            let stop = match choice["finish_reason"].as_str() {
                _ if !calls.is_empty() => Stop::Tools,
                Some("length") => Stop::Length,
                Some("content_filter") => Stop::Refused,
                _ => Stop::Done,
            };
            // Kept whole: with tools, DeepSeek wants every earlier `reasoning_content` back.
            let mut kept = message.clone();
            if let Some(o) = kept.as_object_mut() {
                o.retain(|_, v| !v.is_null());
            }
            Ok(Reply {
                messages: vec![kept],
                text: message["content"].as_str().unwrap_or_default().to_owned(),
                calls,
                usage: Usage {
                    input: u(body, "/usage/prompt_tokens"),
                    output: u(body, "/usage/completion_tokens"),
                },
                stop,
            })
        }
        Provider::Gemini => {
            if body.pointer("/promptFeedback/blockReason").is_some() {
                return Ok(Reply {
                    messages: Vec::new(),
                    text: String::new(),
                    calls: Vec::new(),
                    usage: Usage {
                        input: u(body, "/usageMetadata/promptTokenCount"),
                        output: 0,
                    },
                    stop: Stop::Refused,
                });
            }
            let candidate = body
                .pointer("/candidates/0")
                .ok_or_else(|| unrecognized("candidates"))?;
            let content = candidate
                .get("content")
                .cloned()
                .unwrap_or_else(|| json!({ "role": "model", "parts": [] }));
            let mut text = String::new();
            let mut calls = Vec::new();
            for (i, part) in content["parts"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                if part["thought"].as_bool() == Some(true) {
                    continue;
                }
                if let Some(t) = part["text"].as_str() {
                    text.push_str(t);
                }
                if let Some(fc) = part.get("functionCall") {
                    let (args, invalid) = args_of(&fc["args"]);
                    calls.push(ToolCall {
                        id: fc["id"]
                            .as_str()
                            .map_or_else(|| format!("gemini-{i}"), str::to_owned),
                        name: fc["name"].as_str().unwrap_or_default().to_owned(),
                        args,
                        invalid,
                    });
                }
            }
            let stop = match candidate["finishReason"].as_str() {
                _ if !calls.is_empty() => Stop::Tools,
                Some("MAX_TOKENS") => Stop::Length,
                Some("SAFETY" | "PROHIBITED_CONTENT" | "BLOCKLIST" | "SPII" | "RECITATION") => {
                    Stop::Refused
                }
                _ => Stop::Done,
            };
            Ok(Reply {
                messages: vec![content],
                text,
                calls,
                usage: Usage {
                    input: u(body, "/usageMetadata/promptTokenCount")
                        + u(body, "/usageMetadata/toolUsePromptTokenCount"),
                    output: u(body, "/usageMetadata/candidatesTokenCount")
                        + u(body, "/usageMetadata/thoughtsTokenCount"),
                },
                stop,
            })
        }
    }
}
