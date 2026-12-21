//! Sieve filters of hosting accounts (account-wide) and of single mailboxes, saved in the account's
//! `mail/filters.json` files (`xpanel_state::account_mail`). A rule is saved only when its fields
//! pass the checks below and the routing plan the host compiles from accepts it, so a saved rule
//! always reaches the mailbox script. The renderer is the grammar: a rule it cannot render is
//! refused.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::mail_routing::check_change;
use xpanel_os::mail_sieve::{
    MAX_FILTERS, SampleHeader, SampleMessage, TraceActual, mail_filter_of, render_sieve_script,
    trace_mail_filters,
};
use xpanel_os::validate::normalize_email;
use xpanel_state::server_settings::revision_of;
use xpanel_state::{MutationOptions, StateStore, now_iso_utc};

use crate::mail_routing::{context, in_scope, records, scope};
use crate::routes::CallerContext;

const MAX_ACTIONS: usize = 10;
const MAX_CONDITIONS: usize = 50;
const COMPILATION_BUDGET_BYTES: usize = 1024 * 1024;
const CONTENT_KEYS: [&str; 6] = [
    "name",
    "priority",
    "enabled",
    "matchAll",
    "conditions",
    "actions",
];
const HINT_KEYS: [&str; 4] = ["accountId", "scope", "mailbox", "expectedRevision"];

pub(crate) fn err(code: ErrorCode, msg: impl Into<String>) -> XpanelError {
    XpanelError::new(code, msg)
}

pub(crate) fn invalid(msg: impl Into<String>) -> XpanelError {
    err(ErrorCode::Validation, msg)
}

fn unsafe_char(c: char) -> bool {
    c.is_control() || c == '\u{2028}' || c == '\u{2029}'
}

/// Text without control characters or line and paragraph separators, `min..=max` characters long.
pub(crate) fn printable(v: Option<&Value>, label: &str, max: usize, min: usize) -> Result<String> {
    let s = v
        .and_then(Value::as_str)
        .filter(|s| !s.chars().any(unsafe_char))
        .ok_or_else(|| invalid(format!("{label} must be a bounded printable string")))?;
    let n = s.chars().count();
    if n < min || n > max {
        return Err(invalid(format!(
            "{label} must have {min} to {max} characters"
        )));
    }
    Ok(s.to_owned())
}

pub(crate) fn object<'a>(v: &'a Value, label: &str) -> Result<&'a Map<String, Value>> {
    v.as_object()
        .ok_or_else(|| invalid(format!("{label} must be an object")))
}

pub(crate) fn known_keys(m: &Map<String, Value>, allowed: &[&str], what: &str) -> Result<()> {
    match m.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(k) => Err(invalid(format!("unknown {what} field {k}"))),
        None => Ok(()),
    }
}

fn boolean(v: Option<&Value>, label: &str) -> Result<bool> {
    v.and_then(Value::as_bool)
        .ok_or_else(|| invalid(format!("{label} must be a boolean")))
}

pub(crate) fn is_revision(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_header_token(name: &str) -> bool {
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c))
}

// ---- scope ----------------------------------------------------------------------------------

/// The rules one script part runs: account-wide (`mailbox == None`) or one mailbox's own.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Context {
    account_id: String,
    mailbox: Option<String>,
}

impl Context {
    fn scope(&self) -> &'static str {
        if self.mailbox.is_some() {
            "mailbox"
        } else {
            "global"
        }
    }

    fn to_json(&self) -> Value {
        json!({ "accountId": self.account_id, "scope": self.scope(), "mailbox": self.mailbox })
    }

    fn account_wide(&self) -> Self {
        Self {
            account_id: self.account_id.clone(),
            mailbox: None,
        }
    }

    fn holds(&self, r: &Value) -> bool {
        r.get("accountId").and_then(Value::as_str) == Some(self.account_id.as_str())
            && r.get("scope").and_then(Value::as_str) == Some(self.scope())
            && match &self.mailbox {
                None => r.get("mailbox") == Some(&Value::Null),
                Some(m) => r
                    .get("mailbox")
                    .and_then(Value::as_str)
                    .is_some_and(|v| v.to_ascii_lowercase() == *m),
            }
    }

    /// The context a saved record names, when it names a well-formed one.
    fn of(r: &Value) -> Option<Self> {
        let account_id = r.get("accountId").and_then(Value::as_str)?.to_owned();
        let mailbox = match (r.get("scope").and_then(Value::as_str)?, r.get("mailbox")?) {
            ("global", Value::Null) => None,
            ("mailbox", Value::String(m)) => Some(m.to_ascii_lowercase()),
            _ => return None,
        };
        Some(Self {
            account_id,
            mailbox,
        })
    }
}

/// The mailbox a mailbox login is bound to: its address, account id and service-user id.
pub(crate) fn mailbox_binding(
    store: &StateStore,
    caller: &CallerContext,
) -> Result<(String, String, String)> {
    let login = caller
        .mailbox
        .as_deref()
        .filter(|_| caller.is_mailbox)
        .ok_or_else(|| err(ErrorCode::Forbidden, "a mailbox login is required"))?
        .to_ascii_lowercase();
    let su = store
        .get_service_user_by_login(&login)?
        .filter(|u| u.services.email)
        .ok_or_else(|| err(ErrorCode::NotFound, "mailbox not found"))?;
    Ok((su.login.to_ascii_lowercase(), su.account_id, su.id))
}

#[derive(Debug, Default)]
struct Hints {
    account_id: Option<String>,
    scope: Option<String>,
    /// `Some(None)` selects no mailbox explicitly
    mailbox: Option<Option<String>>,
}

/// The selection a request names in its query and body; both may name it only alike.
fn hints(query: &Map<String, Value>, body: &Map<String, Value>) -> Result<Hints> {
    let mut h = Hints::default();
    for key in ["accountId", "scope", "mailbox"] {
        let value = match (query.get(key), body.get(key)) {
            (Some(q), Some(b)) if q != b => {
                return Err(invalid("conflicting filter selection"));
            }
            (_, Some(v)) | (Some(v), None) => v,
            (None, None) => continue,
        };
        match key {
            "scope" => match value.as_str() {
                Some(s @ ("global" | "mailbox")) => h.scope = Some(s.to_owned()),
                _ => return Err(invalid("scope must be global or mailbox")),
            },
            "mailbox" => {
                h.mailbox = Some(match value {
                    Value::Null => None,
                    v => {
                        let raw = printable(Some(v), "mailbox", 320, 1)?;
                        Some(normalize_email(&raw, "mailbox")?.address)
                    }
                })
            }
            _ => h.account_id = Some(printable(Some(value), "accountId", 128, 1)?),
        }
    }
    match (h.scope.as_deref(), &h.mailbox) {
        (Some("global"), Some(Some(_))) => {
            Err(invalid("account-wide filters cannot select a mailbox"))
        }
        (Some("mailbox"), Some(None)) => Err(invalid("mailbox filters require a mailbox")),
        _ => Ok(h),
    }
}

fn authorize(store: &StateStore, caller: &CallerContext, h: &Hints) -> Result<Context> {
    if caller.is_mailbox {
        if h.scope.as_deref() == Some("global") {
            return Err(err(
                ErrorCode::Forbidden,
                "mailbox principals cannot manage account-wide filters",
            ));
        }
        let (mailbox, account_id, _) = mailbox_binding(store, caller)?;
        if h.account_id.as_ref().is_some_and(|a| *a != account_id) {
            return Err(err(ErrorCode::NotFound, "account not found"));
        }
        if matches!(&h.mailbox, Some(Some(m)) if *m != mailbox) {
            return Err(err(ErrorCode::NotFound, "mailbox not found"));
        }
        return Ok(Context {
            account_id,
            mailbox: Some(mailbox),
        });
    }
    let account_id = account_of(store, caller, h.account_id.as_deref())?;
    let mailbox = h.mailbox.clone().flatten();
    let wanted = h.scope.as_deref().unwrap_or(if mailbox.is_some() {
        "mailbox"
    } else {
        "global"
    });
    if wanted == "global" {
        return Ok(Context {
            account_id,
            mailbox: None,
        });
    }
    let login = mailbox.ok_or_else(|| invalid("mailbox scope requires a mailbox"))?;
    let su = store
        .get_service_user_by_login(&login)?
        .filter(|u| u.account_id == account_id && u.services.email)
        .ok_or_else(|| err(ErrorCode::NotFound, "mailbox not found"))?;
    Ok(Context {
        account_id,
        mailbox: Some(su.login.to_ascii_lowercase()),
    })
}

/// The hosting account a panel caller names (its own when it names none), if it may act for it.
pub(crate) fn account_of(
    store: &StateStore,
    caller: &CallerContext,
    requested: Option<&str>,
) -> Result<String> {
    let allowed = scope(store, caller)?;
    let account_id = requested
        .or(caller.account_id())
        .ok_or_else(|| invalid("accountId is required"))?
        .to_owned();
    if !in_scope(&allowed, &account_id) || store.get_account_by_id(&account_id)?.is_none() {
        return Err(err(ErrorCode::NotFound, "account not found"));
    }
    Ok(account_id)
}

// ---- field checks ---------------------------------------------------------------------------

fn size_bytes(text: &str) -> Option<u64> {
    let t = text.trim();
    let (digits, multiplier) = match t.chars().last()?.to_ascii_uppercase() {
        'K' => (&t[..t.len() - 1], 1u64 << 10),
        'M' => (&t[..t.len() - 1], 1 << 20),
        'G' => (&t[..t.len() - 1], 1 << 30),
        _ => (t, 1),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits
        .parse::<u64>()
        .ok()?
        .checked_mul(multiplier)
        .filter(|b| *b <= 2_147_483_647)
}

fn condition(v: &Value) -> Result<Value> {
    let m = object(v, "condition")?;
    known_keys(
        m,
        &["field", "headerName", "comparator", "value"],
        "condition",
    )?;
    let field = m
        .get("field")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    if !["from", "to", "subject", "header", "size", "body"].contains(&field.as_str()) {
        return Err(invalid("unknown condition field"));
    }
    let text = printable(m.get("value"), "condition value", 1024, 0)?;
    let comparator = m.get("comparator").and_then(Value::as_str).unwrap_or("");
    if field == "size" {
        if m.contains_key("headerName") || !matches!(comparator, "over" | "under") {
            return Err(invalid("size requires over or under"));
        }
        let bytes = size_bytes(&text).ok_or_else(|| {
            invalid("size must be a whole number of bytes up to 2 GiB, with optional K, M or G")
        })?;
        return Ok(
            json!({ "field": "size", "comparator": comparator, "value": bytes.to_string() }),
        );
    }
    if !matches!(comparator, "contains" | "is" | "matches") {
        return Err(invalid("string conditions require contains, is or matches"));
    }
    let mut out = json!({ "field": field, "comparator": comparator, "value": text });
    if field == "header" {
        let name = printable(m.get("headerName"), "header name", 78, 1)?;
        if !is_header_token(&name) {
            return Err(invalid("invalid header name"));
        }
        out["headerName"] = json!(name);
    } else if m.contains_key("headerName") {
        return Err(invalid("headerName is only valid for header conditions"));
    }
    Ok(out)
}

fn action(v: &Value) -> Result<Value> {
    let m = object(v, "action")?;
    known_keys(m, &["type", "target"], "action")?;
    let kind = m.get("type").and_then(Value::as_str).unwrap_or("");
    let target = m.get("target");
    Ok(match kind {
        "keep" | "discard" | "mark-read" | "stop" => {
            if target.is_some_and(|t| t != "") {
                return Err(invalid(format!("{kind} does not accept a target")));
            }
            json!({ "type": kind })
        }
        "redirect" => {
            let raw = printable(target, "redirect target", 320, 1)?;
            json!({ "type": kind, "target": normalize_email(&raw, "redirect target")?.address })
        }
        "fileinto" => json!({ "type": kind, "target": printable(target, "folder", 255, 1)? }),
        "reject" => {
            json!({ "type": kind, "target": printable(target, "reject message", 1024, 1)? })
        }
        _ => return Err(invalid("unknown filter action")),
    })
}

fn list_of(
    v: Option<&Value>,
    label: &str,
    min: usize,
    max: usize,
    each: fn(&Value) -> Result<Value>,
) -> Result<Value> {
    let items = v
        .and_then(Value::as_array)
        .filter(|a| (min..=max).contains(&a.len()))
        .ok_or_else(|| invalid(format!("{label} must contain {min} to {max} entries")))?;
    Ok(Value::Array(
        items.iter().map(each).collect::<Result<Vec<_>>>()?,
    ))
}

fn name(v: Option<&Value>) -> Result<String> {
    let n = printable(v, "filter name", 128, 1)?.trim().to_owned();
    if n.is_empty() {
        return Err(invalid("filter name cannot be empty"));
    }
    Ok(n)
}

fn priority(v: Option<&Value>) -> Result<i64> {
    v.and_then(Value::as_i64)
        .filter(|p| (1..=10_000).contains(p))
        .ok_or_else(|| invalid("priority must be an integer between 1 and 10000"))
}

/// Refuses a rule the host renderer cannot render, enabled or not.
fn renderable(rule: &Value) -> Result<()> {
    let mut on = rule.clone();
    on["enabled"] = json!(true);
    render_sieve_script(&[mail_filter_of(&on)?], None, false)
        .map(drop)
        .map_err(|e| invalid(e.message))
}

/// The content of a new rule.
fn draft(body: &Map<String, Value>, default_priority: i64) -> Result<Value> {
    let allowed: Vec<&str> = CONTENT_KEYS.iter().chain(&HINT_KEYS).copied().collect();
    known_keys(body, &allowed, "filter")?;
    if !body.contains_key("conditions") {
        return Err(invalid("explicit conditions are required"));
    }
    let rule = json!({
        "name": name(body.get("name"))?,
        "priority": match body.get("priority") {
            Some(p) => priority(Some(p))?,
            None => priority(Some(&json!(default_priority)))?,
        },
        "enabled": body.get("enabled").map_or(Ok(true), |v| boolean(Some(v), "enabled"))?,
        "matchAll": body.get("matchAll").map_or(Ok(true), |v| boolean(Some(v), "matchAll"))?,
        "conditions": list_of(body.get("conditions"), "conditions", 0, MAX_CONDITIONS, condition)?,
        "actions": list_of(body.get("actions"), "actions", 1, MAX_ACTIONS, action)?,
    });
    renderable(&rule)?;
    Ok(rule)
}

/// The fields a change replaces.
fn patch(body: &Map<String, Value>) -> Result<Map<String, Value>> {
    known_keys(
        body,
        &[
            "name",
            "enabled",
            "matchAll",
            "conditions",
            "actions",
            "expectedRevision",
        ],
        "filter",
    )?;
    let mut out = Map::new();
    for (key, v) in body {
        let checked = match key.as_str() {
            "name" => json!(name(Some(v))?),
            "enabled" | "matchAll" => json!(boolean(Some(v), key)?),
            "conditions" => list_of(Some(v), "conditions", 0, MAX_CONDITIONS, condition)?,
            "actions" => list_of(Some(v), "actions", 1, MAX_ACTIONS, action)?,
            _ => continue,
        };
        out.insert(key.clone(), checked);
    }
    if out.is_empty() {
        return Err(invalid("at least one editable filter field is required"));
    }
    Ok(out)
}

/// A saved rule of `ctx`, every field checked, in its saved form.
fn stored(raw: &Value, ctx: &Context) -> Result<Value> {
    let m = object(raw, "saved filter")?;
    let saved: Vec<&str> = CONTENT_KEYS
        .iter()
        .copied()
        .chain([
            "id",
            "accountId",
            "scope",
            "mailbox",
            "createdAt",
            "compiledSieve",
        ])
        .collect();
    known_keys(m, &saved, "saved filter")?;
    if !ctx.holds(raw) {
        return Err(invalid("filter does not belong to this scope"));
    }
    let created_at = printable(m.get("createdAt"), "createdAt", 64, 1)?;
    OffsetDateTime::parse(&created_at, &Rfc3339)
        .map_err(|_| invalid("invalid filter creation date"))?;
    let rule = json!({
        "id": printable(m.get("id"), "filter id", 128, 1)?,
        "accountId": ctx.account_id,
        "scope": ctx.scope(),
        "mailbox": ctx.mailbox,
        "name": name(m.get("name"))?,
        "priority": priority(m.get("priority"))?,
        "enabled": boolean(m.get("enabled"), "enabled")?,
        "matchAll": boolean(m.get("matchAll"), "matchAll")?,
        "conditions": list_of(m.get("conditions"), "conditions", 0, MAX_CONDITIONS, condition)?,
        "actions": list_of(m.get("actions"), "actions", 1, MAX_ACTIONS, action)?,
        "createdAt": created_at,
    });
    renderable(&rule)?;
    Ok(rule)
}

fn rank(r: &Value) -> i64 {
    r.get("priority")
        .and_then(Value::as_i64)
        .unwrap_or(i64::MAX)
}

/// The rules of `ctx` in run order.
fn selected<'a>(values: &'a [Value], ctx: &Context) -> Vec<&'a Value> {
    let mut out: Vec<&Value> = values.iter().filter(|r| ctx.holds(r)).collect();
    out.sort_by_key(|r| rank(r));
    out
}

/// The script part of checked rules exactly as the host renders it.
fn compile(rules: &[Value]) -> Result<String> {
    let mut active: Vec<&Value> = rules
        .iter()
        .filter(|r| r.get("enabled") == Some(&Value::Bool(true)))
        .collect();
    active.sort_by_key(|r| rank(r));
    let filters = active
        .into_iter()
        .map(mail_filter_of)
        .collect::<Result<Vec<_>>>()?;
    let text = render_sieve_script(&filters, None, false)?;
    if text.len() > COMPILATION_BUDGET_BYTES {
        return Err(invalid("filter compilation budget exceeded"));
    }
    Ok(text)
}

/// Current-value identity of a scope; a derived script is not part of it.
fn scope_revision(ctx: &Context, recs: &[&Value]) -> String {
    let records: Vec<Value> = recs
        .iter()
        .map(|r| {
            let mut r = (*r).clone();
            if let Some(m) = r.as_object_mut() {
                m.remove("compiledSieve");
            }
            r
        })
        .collect();
    revision_of(&json!({ "context": ctx.to_json(), "records": records }))
}

fn meta(raw: &Value, key: &str, max: usize) -> Value {
    printable(raw.get(key), key, max, 1).map_or(Value::Null, Value::String)
}

/// A saved rule for a response: checked, with its script, or what is safe to show of it.
fn project(raw: &Value, ctx: &Context) -> Value {
    match stored(raw, ctx) {
        Ok(mut rule) => {
            rule["compiledSieve"] =
                compile(std::slice::from_ref(&rule)).map_or(Value::Null, Value::String);
            rule["validation"] = json!({ "status": "valid" });
            rule
        }
        Err(_) => {
            let mut out = ctx.to_json();
            for (key, v) in [
                ("id", meta(raw, "id", 128)),
                ("name", meta(raw, "name", 128)),
                ("createdAt", meta(raw, "createdAt", 64)),
                (
                    "priority",
                    raw.get("priority")
                        .filter(|p| p.is_i64())
                        .cloned()
                        .unwrap_or(Value::Null),
                ),
                (
                    "enabled",
                    raw.get("enabled")
                        .filter(|b| b.is_boolean())
                        .cloned()
                        .unwrap_or(Value::Null),
                ),
                (
                    "matchAll",
                    raw.get("matchAll")
                        .filter(|b| b.is_boolean())
                        .cloned()
                        .unwrap_or(Value::Null),
                ),
                ("conditions", json!([])),
                ("actions", json!([])),
                ("compiledSieve", Value::Null),
                (
                    "validation",
                    json!({ "status": "invalid", "reasonCode": "invalid_saved_filter" }),
                ),
            ] {
                out[key] = v;
            }
            out
        }
    }
}

/// One scope: its rules, revision and the script part they render.
fn view(values: &[Value], ctx: &Context) -> Value {
    let recs = selected(values, ctx);
    let compiled = recs
        .iter()
        .map(|r| stored(r, ctx))
        .collect::<Result<Vec<_>>>()
        .and_then(|rules| compile(&rules));
    let (script, compilation) = match compiled {
        Ok(s) => (Value::String(s), json!({ "status": "ready" })),
        Err(_) => (
            Value::Null,
            json!({ "status": "blocked", "reason": "invalid_saved_filter_or_preview_limit" }),
        ),
    };
    json!({
        "filters": recs.iter().map(|r| project(r, ctx)).collect::<Vec<_>>(),
        "context": ctx.to_json(),
        "revision": scope_revision(ctx, &recs),
        "compilation": compilation,
        "compiledSieve": script,
    })
}

fn expect_revision(body: &Map<String, Value>, actual: &str, required: bool) -> Result<()> {
    match body.get("expectedRevision") {
        None if !required => Ok(()),
        None => Err(err(
            ErrorCode::PreconditionFailed,
            "expectedRevision is required",
        )),
        Some(Value::String(s)) if is_revision(&s.to_ascii_lowercase()) => {
            if s.to_ascii_lowercase() == actual {
                Ok(())
            } else {
                Err(err(
                    ErrorCode::Conflict,
                    "filter configuration changed; refresh before another change",
                ))
            }
        }
        Some(_) => Err(invalid("expectedRevision must be a SHA-256 revision")),
    }
}

/// A mailbox runs the account-wide rules and its own in one script of at most `MAX_FILTERS` rules.
fn check_limit(filters: &[Value], ctx: &Context) -> Result<()> {
    let mut global = 0;
    let mut own: BTreeMap<String, usize> = BTreeMap::new();
    for c in filters.iter().filter_map(Context::of) {
        if c.account_id != ctx.account_id {
            continue;
        }
        match c.mailbox {
            None => global += 1,
            Some(m) => *own.entry(m).or_default() += 1,
        }
    }
    let largest = match &ctx.mailbox {
        Some(m) => own.get(m).copied().unwrap_or(0),
        None => own.values().copied().max().unwrap_or(0),
    };
    if global + largest >= MAX_FILTERS {
        return Err(err(
            ErrorCode::LimitExceeded,
            format!(
                "a mailbox runs at most {MAX_FILTERS} filter rules, account-wide rules included"
            ),
        ));
    }
    Ok(())
}

fn as_map(v: &Value) -> Result<&Map<String, Value>> {
    object(v, "request body")
}

// ---- reads ----------------------------------------------------------------------------------

/// One scope when the request selects one (a mailbox login always does), otherwise every rule
/// the caller may see, with a script only when they all belong to one scope.
pub fn list(
    store: &StateStore,
    caller: &CallerContext,
    query: &Map<String, Value>,
) -> Result<Value> {
    let routing = store.get_mail_routing()?.unwrap_or_default();
    let h = hints(query, &Map::new())?;
    if caller.is_mailbox || h.scope.is_some() || h.mailbox.is_some() {
        return Ok(view(&routing.filters, &authorize(store, caller, &h)?));
    }
    let allowed = match &h.account_id {
        Some(a) => Some(BTreeSet::from([account_of(store, caller, Some(a))?])),
        None => scope(store, caller)?,
    };
    let owners = context(store)?.mailbox_owner;
    let permitted: Vec<(&Value, Context)> = routing
        .filters
        .iter()
        .filter_map(|r| Context::of(r).map(|c| (r, c)))
        .filter(|(_, c)| {
            in_scope(&allowed, &c.account_id)
                && c.mailbox
                    .as_ref()
                    .is_none_or(|m| owners.get(m) == Some(&c.account_id))
        })
        .collect();
    let contexts: BTreeSet<&Context> = permitted.iter().map(|(_, c)| c).collect();
    if let [only] = contexts.into_iter().collect::<Vec<_>>().as_slice() {
        return Ok(view(&routing.filters, only));
    }
    let filters: Vec<Value> = permitted
        .iter()
        .map(|(r, c)| {
            let mut p = project(r, c);
            p["compiledSieve"] = Value::Null;
            p
        })
        .collect();
    Ok(json!({
        "filters": filters,
        "context": null,
        "revision": null,
        "compilation": { "status": "selection_required", "reason": "select_one_account_filter_scope" },
        "compiledSieve": null,
    }))
}

fn sample_message(v: Option<&Value>) -> Result<SampleMessage> {
    let m = object(v.unwrap_or(&Value::Null), "message")?;
    known_keys(
        m,
        &["from", "to", "subject", "headers", "body", "size"],
        "message",
    )?;
    let mut headers = Vec::new();
    for (name, key) in [("From", "from"), ("To", "to"), ("Subject", "subject")] {
        match m.get(key) {
            None | Some(Value::Null) => {}
            Some(v) if v == "" => {}
            Some(v) => headers.push(SampleHeader {
                name: name.to_owned(),
                value: printable(Some(v), name, 998, 0)?,
            }),
        }
    }
    if let Some(extra) = m.get("headers") {
        let list = extra
            .as_array()
            .filter(|a| a.len() <= 50)
            .ok_or_else(|| invalid("headers must contain at most 50 entries"))?;
        for h in list {
            let h = object(h, "header")?;
            known_keys(h, &["name", "value"], "header")?;
            let name = printable(h.get("name"), "header name", 78, 1)?;
            if !is_header_token(&name) {
                return Err(invalid("invalid header name"));
            }
            let value = printable(
                Some(h.get("value").unwrap_or(&json!(""))),
                "header value",
                998,
                0,
            )?;
            headers.push(SampleHeader { name, value });
        }
    }
    let body = match m.get("body") {
        None => String::new(),
        Some(Value::String(s))
            if s.chars().count() <= 65_536 && !s.contains(['\0', '\u{2028}', '\u{2029}']) =>
        {
            s.clone()
        }
        Some(_) => return Err(invalid("body must be at most 65536 characters of text")),
    };
    let size = match m.get("size") {
        None => None,
        Some(v) => Some(
            v.as_u64()
                .filter(|s| *s <= 2_147_483_647)
                .ok_or_else(|| invalid("size must be a whole number of bytes"))?,
        ),
    };
    Ok(SampleMessage {
        headers,
        body,
        size,
    })
}

/// Runs a sample message through the rules the host runs for the scope: a mailbox gets the
/// account-wide rules first, then its own. A mailbox login sees of account-wide rules only
/// whether they matched and the kinds of action they ran.
pub fn test(
    store: &StateStore,
    caller: &CallerContext,
    query: &Map<String, Value>,
    body: &Value,
) -> Result<Value> {
    let body = as_map(body)?;
    known_keys(
        body,
        &["accountId", "scope", "mailbox", "message"],
        "filter test",
    )?;
    let ctx = authorize(store, caller, &hints(query, body)?)?;
    let message = sample_message(body.get("message"))?;
    let routing = store.get_mail_routing()?.unwrap_or_default();
    let blocked = |_| {
        err(
            ErrorCode::Conflict,
            "a saved filter is blocked; repair it before a test",
        )
    };
    let mut rules: Vec<(Value, bool)> = Vec::new();
    if ctx.mailbox.is_some() {
        let account_wide = ctx.account_wide();
        for r in selected(&routing.filters, &account_wide) {
            rules.push((
                stored(r, &account_wide).map_err(blocked)?,
                caller.is_mailbox,
            ));
        }
    }
    for r in selected(&routing.filters, &ctx) {
        rules.push((stored(r, &ctx).map_err(blocked)?, false));
    }
    rules.retain(|(r, _)| r["enabled"] == true);
    let filters = rules
        .iter()
        .map(|(r, _)| mail_filter_of(r))
        .collect::<Result<Vec<_>>>()?;
    let trace = trace_mail_filters(&filters, &message)?;
    let mut redirects = Vec::new();
    let steps: Vec<Value> = trace
        .rules
        .iter()
        .map(|step| {
            let (rule, hidden) = &rules[step.index];
            let ran: Vec<Value> = rule["actions"]
                .as_array()
                .map(|a| a.iter().take(step.ran.len()).cloned().collect())
                .unwrap_or_default();
            for a in ran.iter().filter(|a| a["type"] == "redirect") {
                redirects.push(if *hidden {
                    Value::Null
                } else {
                    a["target"].clone()
                });
            }
            if *hidden {
                return json!({
                    "id": null, "name": null, "scope": rule["scope"], "hidden": true,
                    "matched": step.matched, "stopped": step.stopped, "tests": [],
                    "actions": ran.iter().map(|a| json!({ "type": a["type"] })).collect::<Vec<_>>(),
                });
            }
            let tests: Vec<Value> = step
                .tests
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let mut c = rule["conditions"][i].clone();
                    c["actual"] = match &t.actual {
                        TraceActual::Values(v) => json!(v),
                        TraceActual::Size(n) => json!(n),
                    };
                    c["matched"] = json!(t.matched);
                    c
                })
                .collect();
            json!({
                "id": rule["id"], "name": rule["name"], "scope": rule["scope"], "hidden": false,
                "matched": step.matched, "stopped": step.stopped, "tests": tests, "actions": ran,
            })
        })
        .collect();
    let o = &trace.outcome;
    Ok(json!({
        "context": ctx.to_json(),
        "notRun": rules.len() - steps.len(),
        "rules": steps,
        "outcome": {
            "folders": o.folders,
            "discarded": o.discarded,
            "rejected": o.rejected,
            "markedRead": o.marked_read,
            "stopped": o.stopped_at.is_some(),
            "redirects": redirects,
        },
    }))
}

// ---- changes --------------------------------------------------------------------------------

/// Saves the changed rules when the routing plan the host compiles from accepts them.
fn change(store: &StateStore, f: impl FnOnce(&mut Vec<Value>) -> Result<Value>) -> Result<Value> {
    let plan = context(store)?;
    store.update_mail_routing(&MutationOptions::default(), |routing| {
        let before = routing.clone();
        let out = f(&mut routing.filters)?;
        check_change(&plan, &records(&before), &records(routing))?;
        Ok(out)
    })
}

pub fn create(store: &StateStore, caller: &CallerContext, body: &Value) -> Result<Value> {
    let body = as_map(body)?;
    let ctx = authorize(store, caller, &hints(&Map::new(), body)?)?;
    change(store, |filters| {
        let recs = selected(filters, &ctx);
        expect_revision(body, &scope_revision(&ctx, &recs), false)?;
        check_limit(filters, &ctx)?;
        let next = recs
            .iter()
            .filter_map(|r| r["priority"].as_i64())
            .max()
            .unwrap_or(0)
            + 1;
        let mut rule = draft(body, next)?;
        rule["id"] = json!(uuid::Uuid::new_v4().to_string());
        rule["accountId"] = json!(ctx.account_id);
        rule["scope"] = json!(ctx.scope());
        rule["mailbox"] = json!(ctx.mailbox);
        rule["createdAt"] = json!(now_iso_utc());
        filters.push(rule.clone());
        let mut out = view(filters, &ctx);
        out["filter"] = project(&rule, &ctx);
        Ok(out)
    })
}

/// Saves the rules an import read for account `account_id`: each with the mailbox it runs for
/// (None for every mailbox of the account) and its content in the form `create` takes, after
/// the rules its scope holds. Returns for each rule whether it was saved, or why not.
pub(crate) fn import(
    store: &StateStore,
    account_id: &str,
    rules: &[(Option<String>, Map<String, Value>)],
) -> Result<Vec<std::result::Result<(), String>>> {
    if rules.is_empty() {
        return Ok(Vec::new());
    }
    let plan = context(store)?;
    store.update_mail_routing(&MutationOptions::default(), |routing| {
        let mut out = Vec::with_capacity(rules.len());
        for (mailbox, body) in rules {
            let ctx = Context {
                account_id: account_id.to_owned(),
                mailbox: mailbox.as_ref().map(|m| m.to_ascii_lowercase()),
            };
            let before = routing.clone();
            let saved = (|| {
                if let Some(m) = &ctx.mailbox
                    && plan.mailbox_owner.get(m).map(String::as_str) != Some(account_id)
                {
                    return Err(invalid(format!("{m} is not a mailbox of the account")));
                }
                check_limit(&routing.filters, &ctx)?;
                let next = selected(&routing.filters, &ctx)
                    .iter()
                    .filter_map(|r| r["priority"].as_i64())
                    .max()
                    .unwrap_or(0)
                    + 1;
                let mut rule = draft(body, next)?;
                rule["id"] = json!(uuid::Uuid::new_v4().to_string());
                rule["accountId"] = json!(ctx.account_id);
                rule["scope"] = json!(ctx.scope());
                rule["mailbox"] = json!(ctx.mailbox);
                rule["createdAt"] = json!(now_iso_utc());
                routing.filters.push(rule);
                check_change(&plan, &records(&before), &records(routing))
            })();
            if saved.is_err() {
                *routing = before;
            }
            out.push(saved.map_err(|e| e.message));
        }
        Ok(out)
    })
}

pub fn reorder(store: &StateStore, caller: &CallerContext, body: &Value) -> Result<Value> {
    let body = as_map(body)?;
    known_keys(
        body,
        &[
            "accountId",
            "scope",
            "mailbox",
            "orderedIds",
            "expectedRevision",
        ],
        "reorder",
    )?;
    let ctx = authorize(store, caller, &hints(&Map::new(), body)?)?;
    change(store, |filters| {
        let ids: Vec<String> = {
            let recs = selected(filters, &ctx);
            expect_revision(body, &scope_revision(&ctx, &recs), true)?;
            let saved: BTreeSet<&str> = recs.iter().filter_map(|r| r["id"].as_str()).collect();
            if saved.len() != recs.len() {
                return Err(err(
                    ErrorCode::Conflict,
                    "saved filter identities are ambiguous",
                ));
            }
            let ids: Vec<String> = body
                .get("orderedIds")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            let given: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
            let count = body
                .get("orderedIds")
                .and_then(Value::as_array)
                .map(Vec::len);
            if count != Some(ids.len()) || given.len() != ids.len() || given != saved {
                return Err(invalid(
                    "orderedIds must contain the exact set of the scope's filter ids",
                ));
            }
            ids
        };
        for (index, id) in ids.iter().enumerate() {
            let pos = filters
                .iter()
                .position(|r| ctx.holds(r) && r["id"] == **id)
                .ok_or_else(|| err(ErrorCode::NotFound, "filter not found"))?;
            let mut rule = stored(&filters[pos], &ctx)?;
            rule["priority"] = json!(index + 1);
            filters[pos] = rule;
        }
        let mut out = view(filters, &ctx);
        out["ok"] = json!(true);
        Ok(out)
    })
}

/// The scope of the saved rule `id`, if the caller may change it.
fn target(store: &StateStore, caller: &CallerContext, id: &str) -> Result<Context> {
    let routing = store.get_mail_routing()?.unwrap_or_default();
    let matches: Vec<&Value> = routing.filters.iter().filter(|r| r["id"] == id).collect();
    let not_found = || err(ErrorCode::NotFound, "filter not found");
    if matches.is_empty() {
        return Err(not_found());
    }
    if caller.is_mailbox {
        let ctx = authorize(store, caller, &Hints::default())?;
        if !matches.iter().any(|r| ctx.holds(r)) {
            if matches.iter().any(|r| ctx.account_wide().holds(r)) {
                return Err(err(
                    ErrorCode::Forbidden,
                    "mailbox principals cannot manage account-wide filters",
                ));
            }
            return Err(not_found());
        }
        return Ok(ctx);
    }
    let allowed = scope(store, caller)?;
    let visible: Vec<&&Value> = matches
        .iter()
        .filter(|r| in_scope(&allowed, r["accountId"].as_str().unwrap_or("")))
        .collect();
    let [found] = visible.as_slice() else {
        return Err(if visible.is_empty() {
            not_found()
        } else {
            err(ErrorCode::Conflict, "saved filter identity is ambiguous")
        });
    };
    let named = Context::of(found).ok_or_else(|| {
        err(
            ErrorCode::PreconditionFailed,
            "the saved filter names no valid scope; review it",
        )
    })?;
    authorize(
        store,
        caller,
        &Hints {
            account_id: Some(named.account_id.clone()),
            scope: Some(named.scope().to_owned()),
            mailbox: Some(named.mailbox.clone()),
        },
    )
}

/// Position of the one rule `id` of `ctx`.
fn position(filters: &[Value], ctx: &Context, id: &str) -> Result<usize> {
    let mut found = filters
        .iter()
        .enumerate()
        .filter(|(_, r)| ctx.holds(r) && r["id"] == id)
        .map(|(i, _)| i);
    match (found.next(), found.next()) {
        (Some(pos), None) => Ok(pos),
        (None, _) => Err(err(ErrorCode::NotFound, "filter not found")),
        _ => Err(err(
            ErrorCode::Conflict,
            "saved filter identity is ambiguous",
        )),
    }
}

pub fn update(store: &StateStore, caller: &CallerContext, id: &str, body: &Value) -> Result<Value> {
    let body = as_map(body)?;
    let fields = patch(body)?;
    let ctx = target(store, caller, id)?;
    change(store, |filters| {
        expect_revision(body, &scope_revision(&ctx, &selected(filters, &ctx)), true)?;
        let pos = position(filters, &ctx, id)?;
        let mut rule = stored(&filters[pos], &ctx)?;
        for (key, v) in fields {
            rule[key] = v;
        }
        renderable(&rule)?;
        filters[pos] = rule.clone();
        let mut out = view(filters, &ctx);
        out["filter"] = project(&rule, &ctx);
        out["ok"] = json!(true);
        Ok(out)
    })
}

pub fn delete(store: &StateStore, caller: &CallerContext, id: &str, body: &Value) -> Result<Value> {
    let body = as_map(body)?;
    known_keys(body, &["id", "expectedRevision"], "removal")?;
    if body.get("id").is_some_and(|v| v != id) {
        return Err(invalid("conflicting filter id selectors"));
    }
    let ctx = target(store, caller, id)?;
    change(store, |filters| {
        expect_revision(body, &scope_revision(&ctx, &selected(filters, &ctx)), true)?;
        filters.remove(position(filters, &ctx, id)?);
        let mut out = view(filters, &ctx);
        out["ok"] = json!(true);
        out["deletedId"] = json!(id);
        Ok(out)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revision_ignores_key_order() {
        let a = json!({ "b": 1, "a": [ { "y": true, "x": null } ] });
        let b = json!({ "a": [ { "x": null, "y": true } ], "b": 1 });
        assert_eq!(revision_of(&a), revision_of(&b));
        assert!(is_revision(&revision_of(&a)));
    }

    #[test]
    fn conditions_and_actions_are_checked() {
        assert_eq!(
            condition(&json!({ "field": "size", "comparator": "over", "value": " 2k " })).unwrap()
                ["value"],
            "2048"
        );
        assert!(condition(&json!({ "field": "size", "comparator": "is", "value": "1" })).is_err());
        assert!(
            condition(&json!({ "field": "size", "comparator": "over", "value": "3G" })).is_err()
        );
        assert!(
            condition(&json!({ "field": "header", "headerName": "X Bad", "comparator": "is", "value": "a" }))
                .is_err()
        );
        assert!(
            condition(
                &json!({ "field": "from", "headerName": "X", "comparator": "is", "value": "a" })
            )
            .is_err()
        );
        assert!(action(&json!({ "type": "keep", "target": "x" })).is_err());
        assert_eq!(
            action(&json!({ "type": "redirect", "target": "A@Example.TEST" })).unwrap()["target"],
            "a@example.test"
        );
        assert!(action(&json!({ "type": "fileinto", "target": "" })).is_err());
    }
}
