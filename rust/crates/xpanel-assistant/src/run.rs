//! One assistant run: the loop between the model and the tools, with the gate between them.
//!
//! The loop owns no I/O. A [`Host`] sends provider requests, runs tools, and saves the run at each
//! checkpoint, where it can also stop it (kill switch, budget). Everything the run did is in
//! [`Run`]: the provider's own message history, the transcript the operator reads, findings and
//! proposals.

use std::future::Future;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::gate::{self, Decision, Mode, Risk};
use crate::provider::{self, Provider, ProviderError, ToolCall, ToolResult, ToolSpec, Usage};
use crate::specialty::Specialty;
use crate::{prompt, redact};

/// The local tool that records one finding.
pub const RECORD_FINDING: &str = "record_finding";
/// The MCP catalog tool that changes the server.
pub const CHANGE: &str = "change";
/// The MCP catalog tools that only read.
pub const READ_TOOLS: [&str; 3] = ["find_operations", "describe_operation", "read"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Running,
    /// Finished; proposals may still wait for a person.
    Done,
    /// Stopped by the kill switch, the budget or a limit.
    Stopped,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Low,
    Medium,
    High,
    Critical,
}

impl Severity {
    pub fn parse(raw: &str) -> Option<Self> {
        [
            Self::Info,
            Self::Low,
            Self::Medium,
            Self::High,
            Self::Critical,
        ]
        .into_iter()
        .find(|s| s.as_str() == raw)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    pub title: String,
    pub severity: Severity,
    pub area: String,
    pub detail: String,
    pub recommendation: String,
    /// Ids of this run's tool calls whose output shows the problem; only ids that exist.
    pub evidence: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProposalState {
    Pending,
    Rejected,
    Applied,
    Failed,
    /// Sent, but the server could not say whether it changed anything.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Proposal {
    pub id: String,
    pub call_id: String,
    pub operation: String,
    pub method: String,
    pub path: String,
    pub risk: Risk,
    pub reason: String,
    /// The `change` arguments as the model sent them; they may hold values that are shown only
    /// redacted, and the file that keeps them is readable by root only.
    pub arguments: Map<String, Value>,
    pub state: ProposalState,
    #[serde(default)]
    pub decided_by: Option<String>,
    #[serde(default)]
    pub decided_at: Option<String>,
    /// HTTP status and redacted reply of the call once it ran.
    #[serde(default)]
    pub result: Option<Value>,
    /// The state read back after the call, when the operation has a read on the same path.
    #[serde(default)]
    pub recheck: Option<Value>,
}

impl Proposal {
    /// The proposal as the operator and the API see it: arguments redacted.
    pub fn view(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        v["arguments"] = redact::value(&Value::Object(self.arguments.clone()));
        v
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub at: String,
    /// `operator`, `assistant`, `tool`, `note` or `error`.
    pub kind: String,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call: Option<CallRecord>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallRecord {
    pub id: String,
    pub tool: String,
    #[serde(default)]
    pub operation: Option<String>,
    /// Redacted.
    pub arguments: Value,
    /// `ran`, `auto-applied`, `proposed`, `refused` or `failed`.
    pub outcome: String,
    #[serde(default)]
    pub status: Option<u16>,
    /// Redacted and cut as the model read it.
    pub output: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    pub provider: Provider,
    pub model: String,
    pub mode: Mode,
    pub specialties: Vec<Specialty>,
    pub status: Status,
    #[serde(default)]
    pub stop_reason: Option<String>,
    /// The provider's own message list, sent back on every request.
    pub messages: Vec<Value>,
    pub events: Vec<Event>,
    pub findings: Vec<Finding>,
    pub proposals: Vec<Proposal>,
    pub usage: Usage,
    pub steps: u32,
}

impl Run {
    pub fn new(provider: Provider, model: &str, mode: Mode, specialties: Vec<Specialty>) -> Self {
        Self {
            provider,
            model: model.to_owned(),
            mode,
            specialties,
            status: Status::Running,
            stop_reason: None,
            messages: Vec::new(),
            events: Vec::new(),
            findings: Vec::new(),
            proposals: Vec::new(),
            usage: Usage::default(),
            steps: 0,
        }
    }

    /// Adds the operator's message and marks the run running again.
    pub fn ask(&mut self, now: &str, text: &str) {
        self.messages.push(provider::user_text(self.provider, text));
        self.events.push(Event {
            at: now.to_owned(),
            kind: "operator".into(),
            text: text.to_owned(),
            call: None,
        });
        self.status = Status::Running;
        self.stop_reason = None;
    }

    fn note(&mut self, now: &str, kind: &str, text: String) {
        self.events.push(Event {
            at: now.to_owned(),
            kind: kind.into(),
            text,
            call: None,
        });
    }

    fn finish(&mut self, now: &str, status: Status, reason: Option<String>) {
        if let Some(r) = &reason {
            self.note(
                now,
                if status == Status::Failed {
                    "error"
                } else {
                    "note"
                },
                r.clone(),
            );
        }
        self.status = status;
        self.stop_reason = reason;
    }

    fn known_call(&self, id: &str) -> bool {
        self.events.iter().any(|e| {
            e.call.as_ref().is_some_and(|c| {
                c.id == id && c.tool == "read" && c.outcome == "ran" && c.status == Some(200)
            })
        })
    }

    /// The tools this run offers the model: the catalog tools its mode allows and
    /// `record_finding`.
    pub fn tools(&self, catalog: &[ToolSpec]) -> Vec<ToolSpec> {
        let mut out: Vec<ToolSpec> = catalog
            .iter()
            .filter(|t| t.name != CHANGE || self.mode.may_change())
            .cloned()
            .map(|mut t| {
                if t.name == CHANGE
                    && let Some(props) = t.schema.get_mut("properties").and_then(Value::as_object_mut)
                {
                    props.insert(
                        "reason".into(),
                        json!({ "type": "string", "description": "Why this change fixes a finding, in one sentence." }),
                    );
                }
                t
            })
            .collect();
        if self.mode != Mode::Chat {
            out.push(finding_tool());
        }
        out
    }
}

fn finding_tool() -> ToolSpec {
    ToolSpec {
        name: RECORD_FINDING.into(),
        description: "Record one confirmed problem with the tool calls that prove it.".into(),
        schema: json!({
            "type": "object",
            "properties": {
                "title": { "type": "string" },
                "severity": { "type": "string", "enum": ["info", "low", "medium", "high", "critical"] },
                "area": { "type": "string", "description": "system, web, database, mail, dns, security, devops or performance" },
                "detail": { "type": "string" },
                "recommendation": { "type": "string" },
                "evidence": { "type": "array", "items": { "type": "string" }, "description": "Ids of the tool calls whose output shows the problem." },
            },
            "required": ["title", "severity", "detail", "evidence"],
        }),
    }
}

/// What a `change` call names, as the host resolves it from the API contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub operation: String,
    pub method: String,
    pub path: String,
    pub risk: Risk,
    pub allow_listed: bool,
}

/// One tool call's answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    pub text: String,
    pub is_error: bool,
    pub status: Option<u16>,
}

/// What a checkpoint decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    Continue,
    Stop(String),
}

pub trait Host: Sync {
    fn now(&self) -> String;
    /// One provider request; the host adds the key, retries and timeouts.
    fn complete(&self, body: Value) -> impl Future<Output = Result<Value, ProviderError>> + Send;
    /// Resolves a `change` call's operation; `Err` explains why it cannot be called.
    fn target(&self, args: &Map<String, Value>) -> Result<Target, String>;
    /// Runs one catalog tool call the gate let through; refuses an operation [`gate::forbidden`]
    /// names.
    fn call(&self, name: &str, args: &Map<String, Value>) -> impl Future<Output = Output> + Send;
    /// Saves the run; may stop it.
    fn checkpoint(&self, run: &Run) -> impl Future<Output = Control> + Send;
}

pub struct Limits {
    pub max_steps: u32,
    pub max_tokens: u32,
}

/// Drives the run until the model stops calling tools, a limit or the host stops it.
pub async fn drive<H: Host>(
    host: &H,
    run: &mut Run,
    system: &str,
    catalog: &[ToolSpec],
    limits: &Limits,
) {
    let tools = run.tools(catalog);
    loop {
        if let Control::Stop(reason) = host.checkpoint(run).await {
            run.finish(&host.now(), Status::Stopped, Some(reason));
            break;
        }
        if run.steps >= limits.max_steps {
            run.finish(
                &host.now(),
                Status::Stopped,
                Some(format!(
                    "stopped after {} model requests, the limit of one run",
                    run.steps
                )),
            );
            break;
        }
        let body = provider::body(
            run.provider,
            &run.model,
            system,
            &tools,
            &run.messages,
            limits.max_tokens,
        );
        let reply = match host
            .complete(body)
            .await
            .and_then(|b| provider::parse(run.provider, &b))
        {
            Ok(r) => r,
            Err(e) => {
                run.finish(&host.now(), Status::Failed, Some(e.to_string()));
                break;
            }
        };
        run.steps += 1;
        run.usage.add(&reply.usage);
        run.messages.extend(reply.messages.iter().cloned());
        if !reply.text.trim().is_empty() {
            run.note(&host.now(), "assistant", reply.text.clone());
        }
        if reply.calls.is_empty() {
            let reason = match reply.stop {
                provider::Stop::Refused => Some("the provider declined to answer".to_owned()),
                provider::Stop::Length => {
                    Some("the answer reached the output token limit".to_owned())
                }
                _ => None,
            };
            let status = if reply.stop == provider::Stop::Refused {
                Status::Failed
            } else {
                Status::Done
            };
            run.finish(&host.now(), status, reason);
            break;
        }
        let mut results = Vec::with_capacity(reply.calls.len());
        for call in &reply.calls {
            results.push(handle(host, run, call).await);
        }
        let messages = provider::tool_results(run.provider, &results);
        run.messages.extend(messages);
    }
    let _ = host.checkpoint(run).await;
}

async fn handle<H: Host>(host: &H, run: &mut Run, call: &ToolCall) -> ToolResult {
    let mut record = CallRecord {
        id: call.id.clone(),
        tool: call.name.clone(),
        operation: call
            .args
            .get("operation")
            .and_then(Value::as_str)
            .map(str::to_owned),
        arguments: redact::value(&Value::Object(call.args.clone())),
        outcome: "ran".into(),
        status: None,
        output: String::new(),
    };
    let (text, is_error) = if let Some(problem) = &call.invalid {
        record.outcome = "refused".into();
        (
            format!("The arguments were not valid JSON: {problem}"),
            true,
        )
    } else if call.name == RECORD_FINDING && run.mode != Mode::Chat {
        match finding_of(run, &call.args) {
            Ok(f) => {
                let text = format!("Recorded finding {}: {}", run.findings.len() + 1, f.title);
                run.findings.push(f);
                (text, false)
            }
            Err(e) => {
                record.outcome = "refused".into();
                (e, true)
            }
        }
    } else if call.name == CHANGE {
        change(host, run, call, &mut record).await
    } else if READ_TOOLS.contains(&call.name.as_str()) {
        let out = host.call(&call.name, &call.args).await;
        record.status = out.status;
        if out.is_error {
            record.outcome = "failed".into();
        }
        (out.text, out.is_error)
    } else {
        record.outcome = "refused".into();
        (
            format!("There is no tool named {} in this run.", call.name),
            true,
        )
    };
    let wrapped = prompt::wrap(&call.id, &call.name, &text);
    record.output = redact::clip(&redact::text(&text), prompt::MAX_TOOL_TEXT);
    run.events.push(Event {
        at: host.now(),
        kind: "tool".into(),
        text: String::new(),
        call: Some(record),
    });
    ToolResult {
        id: call.id.clone(),
        name: call.name.clone(),
        text: wrapped,
        is_error,
    }
}

async fn change<H: Host>(
    host: &H,
    run: &mut Run,
    call: &ToolCall,
    record: &mut CallRecord,
) -> (String, bool) {
    let target = match host.target(&call.args) {
        Ok(t) => t,
        Err(e) => {
            record.outcome = "refused".into();
            return (e, true);
        }
    };
    match gate::decide(run.mode, target.risk, target.allow_listed) {
        Decision::Refuse(why) => {
            record.outcome = "refused".into();
            (why.to_owned(), true)
        }
        Decision::Run => {
            let mut args = call.args.clone();
            args.remove("reason");
            let out = host.call(CHANGE, &args).await;
            record.status = out.status;
            record.outcome = if out.is_error {
                "failed"
            } else {
                "auto-applied"
            }
            .into();
            (
                format!(
                    "{}\n(This allow-listed change ran. Read the state again before saying it worked.)",
                    out.text
                ),
                out.is_error,
            )
        }
        Decision::Propose => {
            let id = format!("P{}", run.proposals.len() + 1);
            let mut arguments = call.args.clone();
            let reason = arguments
                .remove("reason")
                .and_then(|r| r.as_str().map(str::to_owned))
                .unwrap_or_default();
            run.proposals.push(Proposal {
                id: id.clone(),
                call_id: call.id.clone(),
                operation: target.operation.clone(),
                method: target.method,
                path: target.path,
                risk: target.risk,
                reason,
                arguments,
                state: ProposalState::Pending,
                decided_by: None,
                decided_at: None,
                result: None,
                recheck: None,
            });
            record.outcome = "proposed".into();
            (
                format!(
                    "Proposal {id} ({}) waits for the operator's approval. It has NOT been applied; \
                     do not say it was. Continue, or finish with a summary.",
                    target.operation
                ),
                false,
            )
        }
    }
}

fn text_arg(args: &Map<String, Value>, key: &str, max: usize) -> String {
    redact::clip(
        args.get(key).and_then(Value::as_str).unwrap_or("").trim(),
        max,
    )
}

fn finding_of(run: &Run, args: &Map<String, Value>) -> Result<Finding, String> {
    let title = text_arg(args, "title", 200);
    let severity = args
        .get("severity")
        .and_then(Value::as_str)
        .and_then(Severity::parse)
        .ok_or("severity must be info, low, medium, high or critical")?;
    if title.is_empty() {
        return Err("a finding needs a title".into());
    }
    let evidence: Vec<String> = args
        .get("evidence")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| run.known_call(id))
        .map(str::to_owned)
        .collect();
    if evidence.is_empty() {
        return Err(
            "cite at least one id of a tool call from this run whose output shows the problem"
                .into(),
        );
    }
    Ok(Finding {
        title,
        severity,
        area: text_arg(args, "area", 40),
        detail: text_arg(args, "detail", 4000),
        recommendation: text_arg(args, "recommendation", 2000),
        evidence,
    })
}
