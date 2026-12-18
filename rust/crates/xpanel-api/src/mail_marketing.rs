//! WHM mail campaigns: subscriber groups, suppressed addresses, templates, campaigns and flows,
//! saved in `server/mail/marketing.json` (`xpanel_state::mail_marketing`). Root only; every
//! change names the revision it read. The agent's minute tick sends what is started, at each
//! campaign's rate, and keeps the counters and flow positions in `marketing-run.json`.

use std::collections::{BTreeSet, HashMap};

use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::mail_marketing::{
    Campaign, Flow, Group, MarketingFile, Step, Subscriber, Suppressed, Template, read, read_run,
    render,
};
use xpanel_state::{MutationOptions, StateStore, format_iso_utc, now_iso_utc};

const FILE: &str = xpanel_state::mail_marketing::FILE;
const MAX_GROUPS: usize = 100;
const MAX_SUBSCRIBERS: usize = 20_000;
const MAX_SUPPRESSED: usize = xpanel_state::mail_marketing::MAX_SUPPRESSED;
const MAX_TEMPLATES: usize = 100;
const MAX_CAMPAIGNS: usize = 200;
const MAX_FLOWS: usize = 50;
const MAX_STEPS: usize = 20;
const MAX_VIEW: usize = 500;
const MAX_SUBJECT: usize = 200;
const MAX_BODY: usize = 200_000;
/// Distinct subscriber domains one scan asks DNS about.
pub const MAX_SCAN: usize = 200;
const RATE_DEFAULT: u64 = 60;
const RATE_MAX: u64 = 600;
const UNSUBSCRIBE_PREVIEW: &str = "https://server.example.com/mail/unsubscribe";

fn err(code: ErrorCode, message: impl Into<String>) -> XpanelError {
    XpanelError::new(code, message)
}

fn invalid(message: impl Into<String>) -> XpanelError {
    err(ErrorCode::Validation, message)
}

fn not_found(what: &str) -> XpanelError {
    err(ErrorCode::NotFound, format!("{what} not found"))
}

fn is_address(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    let Some((host, tld)) = domain.rsplit_once('.') else {
        return false;
    };
    (1..=64).contains(&local.len())
        && local
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._+-".contains(&b))
        && !host.is_empty()
        && host.len() <= 252
        && !host.starts_with(['-', '.'])
        && !host.ends_with(['-', '.'])
        && host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        && (2..=63).contains(&tld.len())
        && tld.bytes().all(|b| b.is_ascii_lowercase())
}

fn address(v: &Value, what: &str) -> Result<String> {
    let a = v.as_str().unwrap_or("").trim().to_ascii_lowercase();
    if is_address(&a) {
        Ok(a)
    } else {
        Err(invalid(format!("{what} is not a valid address")))
    }
}

fn named(v: &Value, what: &str) -> Result<String> {
    let n = v.as_str().unwrap_or("").trim();
    let ok = (1..=64).contains(&n.chars().count())
        && n.chars()
            .all(|c| c.is_alphanumeric() || " ._&'()-".contains(c));
    if ok {
        Ok(n.to_owned())
    } else {
        Err(invalid(format!(
            "{what} must be 1 to 64 letters, digits or simple punctuation"
        )))
    }
}

fn text(v: &Value, max: usize, what: &str) -> Result<String> {
    v.as_str()
        .filter(|s| s.chars().count() <= max)
        .map(str::to_owned)
        .ok_or_else(|| invalid(format!("{what} must be text of at most {max} characters")))
}

/// Template text and subject take `{address}` and `{unsubscribeUrl}`; anything else in braces is
/// refused.
fn assert_vars(text: &str, field: &str) -> Result<()> {
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        let Some(close) = after.find(['{', '}']) else {
            break;
        };
        if after.as_bytes()[close] == b'}' {
            let name = &after[..close];
            if name != "address" && name != "unsubscribeUrl" {
                let shown: String = name.chars().take(40).collect();
                return Err(XpanelError::with_detail(
                    ErrorCode::Validation,
                    format!("unknown variable {{{shown}}} in {field}"),
                    [
                        ("reason".to_string(), json!("unknown_variable")),
                        ("variable".to_string(), json!(shown)),
                    ]
                    .into(),
                ));
            }
        }
        rest = &after[close..];
    }
    Ok(())
}

/// Newline, comma or JSON list of addresses; the first bad one is named.
fn parse_import(input: &str) -> Result<Vec<String>> {
    let trimmed = input.trim();
    let items: Vec<Value> = if trimmed.starts_with('[') {
        serde_json::from_str::<Vec<Value>>(trimmed)
            .map_err(|_| invalid("the JSON list could not be read"))?
    } else {
        trimmed
            .split(['\r', '\n', ',', ';'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| json!(s))
            .collect()
    };
    if items.is_empty() || items.len() > MAX_SUBSCRIBERS {
        return Err(invalid(format!("import 1 to {MAX_SUBSCRIBERS} addresses")));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in &items {
        let a = address(item.get("address").unwrap_or(item), "each line")?;
        if seen.insert(a.clone()) {
            out.push(a);
        }
    }
    Ok(out)
}

fn domain_of(address: &str) -> &str {
    address.rsplit_once('@').map_or("", |(_, d)| d)
}

fn copy_name(file_names: &[&str], name: &str) -> String {
    let base: String = name.chars().take(57).collect();
    let mut candidate = format!("{base} copy");
    let mut index = 2;
    while file_names.contains(&candidate.as_str()) {
        let base: String = name.chars().take(55).collect();
        candidate = format!("{base} copy {index}");
        index += 1;
    }
    candidate
}

/// `GET /api/server/mail/marketing`, with the counters and flow positions of the agent's run file.
pub fn view(store: &StateStore) -> Result<Value> {
    let (file, revision) = read(store)?;
    let run = read_run(store);
    let groups: HashMap<&str, &str> = file
        .groups
        .iter()
        .map(|g| (g.id.as_str(), g.name.as_str()))
        .collect();
    let templates: HashMap<&str, &str> = file
        .templates
        .iter()
        .map(|t| (t.id.as_str(), t.name.as_str()))
        .collect();
    let merge = |mut row: Value, extra: Value| {
        for (k, v) in extra.as_object().into_iter().flatten() {
            row[k] = v.clone();
        }
        row
    };
    Ok(json!({
        "revision": revision,
        "groups": file.groups.iter().map(|g| json!({
            "id": g.id,
            "name": g.name,
            "count": file.subscribers.iter().filter(|s| s.groups.contains(&g.id)).count(),
        })).collect::<Vec<_>>(),
        "subscribersTotal": file.subscribers.len(),
        "subscribers": file.subscribers.iter().take(MAX_VIEW).map(|s| json!({
            "address": s.address,
            "groups": s.groups.iter().map(|id| groups.get(id.as_str()).copied().unwrap_or(id)).collect::<Vec<_>>().join(", "),
            "status": s.status,
            "addedAt": s.added_at,
        })).collect::<Vec<_>>(),
        "suppressedTotal": file.suppressed.len(),
        "suppressed": file.suppressed.iter().take(MAX_VIEW).collect::<Vec<_>>(),
        "templates": file.templates.iter().map(|t| json!({
            "id": t.id,
            "name": t.name,
            "subject": t.subject,
            "format": if t.html.is_empty() { "text" } else { "html" },
        })).collect::<Vec<_>>(),
        "campaigns": file.campaigns.iter().map(|c| {
            let r = run.campaigns.get(&c.id).cloned().unwrap_or_default();
            merge(
                merge(serde_json::to_value(c).unwrap_or_default(), json!(r.counters)),
                json!({
                    "group": groups.get(c.group_id.as_str()),
                    "template": templates.get(c.template_id.as_str()),
                    "lastError": r.last_error,
                }),
            )
        }).collect::<Vec<_>>(),
        "flows": file.flows.iter().map(|f| {
            let r = run.flows.get(&f.id).cloned().unwrap_or_default();
            merge(json!({
                "id": f.id,
                "name": f.name,
                "group": groups.get(f.group_id.as_str()),
                "enabled": f.enabled,
                "steps": f.steps.len(),
                "waiting": run.runs.iter().filter(|e| e.flow_id == f.id).count(),
                "webhooks": r.webhooks,
            }), json!(r.counters))
        }).collect::<Vec<_>>(),
    }))
}

/// Whether `op` starts sending: a campaign start, or a flow being turned on. These need the
/// panel's public address for the unsubscribe link and a host that can send.
pub fn starts_sending(store: &StateStore, op: &str, body: &Value) -> Result<bool> {
    Ok(match op {
        "campaigns/start" => true,
        "flows/toggle" => read(store)?
            .0
            .flows
            .iter()
            .any(|f| Some(f.id.as_str()) == body["id"].as_str() && !f.enabled),
        _ => false,
    })
}

fn group_id(file: &MarketingFile, name: &Value) -> Result<String> {
    file.groups
        .iter()
        .find(|g| Some(g.name.as_str()) == name.as_str())
        .map(|g| g.id.clone())
        .ok_or_else(|| err(ErrorCode::NotFound, "no group has this name"))
}

fn template_id(file: &MarketingFile, name: &str) -> Result<String> {
    file.templates
        .iter()
        .find(|t| t.name == name)
        .map(|t| t.id.clone())
        .ok_or_else(|| err(ErrorCode::NotFound, "no template has this name"))
}

/// Only hosted domains sign with this server's DKIM keys; any other sender would fail DMARC.
fn hosted_sender(store: &StateStore, v: &Value) -> Result<String> {
    let from = address(v, "the sender")?;
    if !store
        .list_domains(None)?
        .iter()
        .any(|d| d.name.eq_ignore_ascii_case(domain_of(&from)))
    {
        return Err(XpanelError::with_detail(
            ErrorCode::PreconditionFailed,
            "the sender must be at a domain hosted on this server",
            [("reason".to_string(), json!("sender_not_hosted"))].into(),
        ));
    }
    Ok(from)
}

fn step_of(line: &Value, file: &MarketingFile) -> Result<Step> {
    let line = line.as_str().unwrap_or("").trim();
    let (kind, value) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let value = value.trim();
    match kind {
        "send" => Ok(Step::Send {
            template_id: template_id(file, value)?,
        }),
        "delay" => value
            .parse::<u64>()
            .ok()
            .filter(|m| *m <= 525_600)
            .map(|minutes| Step::Delay { minutes })
            .ok_or_else(|| invalid("a delay is a number of minutes")),
        "webhook" if xpanel_state::integrations::is_webhook_url(value) => Ok(Step::Webhook {
            url: value.to_owned(),
        }),
        "webhook" => Err(invalid("a webhook is a public https address")),
        _ => Err(invalid(
            "each step is one line: send <template>, delay <minutes> or webhook <https address>",
        )),
    }
}

/// The panel address the caller reached, which unsubscribe links point at.
fn origin(params: &Value) -> Result<String> {
    params["origin"]
        .as_str()
        .filter(|o| o.starts_with("https://") && !o.contains(['?', '#', ' ']))
        .map(|o| o.trim_end_matches('/').to_owned())
        .ok_or_else(|| {
            XpanelError::with_detail(
                ErrorCode::PreconditionFailed,
                "campaigns need the public HTTPS address of the panel for their unsubscribe link",
                [("reason".to_string(), json!("public_origin_required"))].into(),
            )
        })
}

fn expected(body: &Value) -> Result<&str> {
    body["expectedRevision"]
        .as_str()
        .ok_or_else(|| invalid("the exact observed revision is required"))
}

/// The distinct domains of subscribers not yet suppressed, for `suppressed/scan`.
pub fn scan_domains(store: &StateStore) -> Result<Vec<String>> {
    let (file, _) = read(store)?;
    let suppressed: BTreeSet<&str> = file.suppressed.iter().map(|s| s.address.as_str()).collect();
    let mut seen = BTreeSet::new();
    Ok(file
        .subscribers
        .iter()
        .filter(|s| !suppressed.contains(s.address.as_str()))
        .map(|s| domain_of(&s.address).to_owned())
        .filter(|d| seen.insert(d.clone()))
        .take(MAX_SCAN)
        .collect())
}

/// `templates/preview` and `campaigns/test`: the message one recipient would get.
pub fn message(store: &StateStore, op: &str, body: &Value) -> Result<Value> {
    let (file, _) = read(store)?;
    let id = body["id"].as_str().unwrap_or("");
    if op == "templates/preview" {
        let t = file
            .templates
            .iter()
            .find(|t| t.id == id)
            .ok_or_else(|| not_found("template"))?;
        return Ok(render(
            t,
            &t.subject,
            "subscriber@example.com",
            UNSUBSCRIBE_PREVIEW,
        ));
    }
    let to = address(&body["to"], "the test address")?;
    let c = file
        .campaigns
        .iter()
        .find(|c| c.id == id)
        .ok_or_else(|| not_found("campaign"))?;
    let t = file
        .templates
        .iter()
        .find(|t| t.id == c.template_id)
        .ok_or_else(|| not_found("template"))?;
    let subject = format!(
        "[Test] {}",
        if c.subject.is_empty() {
            &t.subject
        } else {
            &c.subject
        }
    );
    let mut m = render(t, &subject, &to, UNSUBSCRIBE_PREVIEW);
    m["to"] = json!(to);
    m["fromAddress"] = json!(c.from_address);
    m["fromName"] = json!(c.from_name);
    Ok(m)
}

/// One saved change, `op` as `group/verb`. `params.dead` carries the domains a scan found.
pub fn mutate(
    store: &StateStore,
    op: &str,
    params: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let body = &params["body"];
    let expected = expected(body)?;
    let (mut f, revision) = read(store)?;
    if revision != expected {
        return Err(err(
            ErrorCode::Conflict,
            "saved campaign data changed; reload before saving",
        ));
    }
    let now = now_iso_utc();
    let id = body["id"].as_str().unwrap_or("");
    match op {
        "groups/add" => {
            let name = named(&body["name"], "the group name")?;
            if f.groups.len() >= MAX_GROUPS {
                return Err(invalid(format!("at most {MAX_GROUPS} groups")));
            }
            if f.groups.iter().any(|g| g.name == name) {
                return Err(err(ErrorCode::Conflict, "this group already exists"));
            }
            f.groups.push(Group {
                id: uuid::Uuid::new_v4().to_string(),
                name,
            });
        }
        "groups/remove" => {
            if f.campaigns
                .iter()
                .any(|c| c.group_id == id && matches!(c.status.as_str(), "scheduled" | "sending"))
                || f.flows.iter().any(|fl| fl.group_id == id)
            {
                return Err(err(
                    ErrorCode::Conflict,
                    "a campaign or flow uses this group",
                ));
            }
            f.groups.retain(|g| g.id != id);
            for s in &mut f.subscribers {
                s.groups.retain(|g| g != id);
            }
        }
        "subscribers/import" => {
            let list = parse_import(&text(&body["addresses"], 2_000_000, "the address list")?)?;
            let gid = group_id(&f, &body["group"])?;
            for a in list {
                match f.subscribers.iter_mut().find(|s| s.address == a) {
                    Some(s) if !s.groups.contains(&gid) => {
                        s.groups.push(gid.clone());
                    }
                    Some(_) => {}
                    None => {
                        if f.subscribers.len() >= MAX_SUBSCRIBERS {
                            return Err(invalid(format!("at most {MAX_SUBSCRIBERS} subscribers")));
                        }
                        f.subscribers.push(Subscriber {
                            address: a,
                            groups: vec![gid.clone()],
                            status: "subscribed".into(),
                            added_at: now.clone(),
                        });
                    }
                }
            }
        }
        "subscribers/remove" => {
            let a = address(&body["address"], "the address")?;
            f.subscribers.retain(|s| s.address != a);
        }
        "subscribers/move" | "subscribers/status" => {
            let a = address(&body["address"], "the address")?;
            let status = body["status"].as_str().unwrap_or("");
            if op == "subscribers/status" && !matches!(status, "subscribed" | "unsubscribed") {
                return Err(invalid("the status must be subscribed or unsubscribed"));
            }
            let gid = (op == "subscribers/move")
                .then(|| group_id(&f, &body["group"]))
                .transpose()?;
            let s = f
                .subscribers
                .iter_mut()
                .find(|s| s.address == a)
                .ok_or_else(|| not_found("subscriber"))?;
            match gid {
                Some(gid) => s.groups = vec![gid],
                None => s.status = status.to_owned(),
            }
        }
        "suppressed/add" => {
            let a = address(&body["address"], "the address")?;
            if f.suppressed.len() >= MAX_SUPPRESSED {
                return Err(invalid(format!(
                    "at most {MAX_SUPPRESSED} suppressed addresses"
                )));
            }
            if !f.suppressed.iter().any(|s| s.address == a) {
                f.suppressed.push(Suppressed {
                    address: a,
                    reason: "manual".into(),
                    at: now.clone(),
                });
            }
        }
        "suppressed/remove" => {
            let a = address(&body["address"], "the address")?;
            f.suppressed.retain(|s| s.address != a);
        }
        "suppressed/scan" => {
            let dead: BTreeSet<&str> = params["dead"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let rows: Vec<String> = f
                .subscribers
                .iter()
                .filter(|s| dead.contains(domain_of(&s.address)))
                .filter(|s| !f.suppressed.iter().any(|x| x.address == s.address))
                .map(|s| s.address.clone())
                .collect();
            let room = MAX_SUPPRESSED.saturating_sub(f.suppressed.len());
            for a in rows.iter().take(room) {
                f.suppressed.push(Suppressed {
                    address: a.clone(),
                    reason: "invalid_domain".into(),
                    at: now.clone(),
                });
            }
        }
        "templates/save" => {
            let name = named(&body["name"], "the template name")?;
            let subject = text(&body["subject"], MAX_SUBJECT, "the subject")?
                .trim()
                .to_owned();
            let text_body = text(&body["text"], MAX_BODY, "the text")?;
            let html = text(
                body.get("html")
                    .filter(|h| !h.is_null())
                    .unwrap_or(&json!("")),
                MAX_BODY,
                "the HTML",
            )?;
            if subject.is_empty() || subject.contains(['\r', '\n']) || text_body.trim().is_empty() {
                return Err(invalid("a template needs a subject and a text body"));
            }
            assert_vars(&subject, "subject")?;
            assert_vars(&text_body, "text")?;
            assert_vars(&html, "html")?;
            if let Some(t) = f.templates.iter_mut().find(|t| t.name == name) {
                (t.subject, t.text, t.html) = (subject, text_body, html);
            } else {
                if f.templates.len() >= MAX_TEMPLATES {
                    return Err(invalid(format!("at most {MAX_TEMPLATES} templates")));
                }
                f.templates.push(Template {
                    id: uuid::Uuid::new_v4().to_string(),
                    name,
                    subject,
                    text: text_body,
                    html,
                });
            }
        }
        "templates/duplicate" => {
            if f.templates.len() >= MAX_TEMPLATES {
                return Err(invalid(format!("at most {MAX_TEMPLATES} templates")));
            }
            let mut t = f
                .templates
                .iter()
                .find(|t| t.id == id)
                .cloned()
                .ok_or_else(|| not_found("template"))?;
            let names: Vec<&str> = f.templates.iter().map(|t| t.name.as_str()).collect();
            t.name = copy_name(&names, &t.name);
            t.id = uuid::Uuid::new_v4().to_string();
            f.templates.push(t);
        }
        "templates/remove" => {
            if f.campaigns.iter().any(|c| {
                c.template_id == id
                    && matches!(c.status.as_str(), "scheduled" | "sending" | "paused")
            }) || f.flows.iter().any(|fl| {
                fl.steps
                    .iter()
                    .any(|s| matches!(s, Step::Send { template_id } if template_id == id))
            }) {
                return Err(err(
                    ErrorCode::Conflict,
                    "a campaign or flow uses this template",
                ));
            }
            f.templates.retain(|t| t.id != id);
        }
        "campaigns/save" => {
            let name = named(&body["name"], "the campaign name")?;
            let from_name = named(&body["fromName"], "the sender name")?;
            let from_address = hosted_sender(store, &body["fromAddress"])?;
            let subject = text(
                body.get("subject")
                    .filter(|s| !s.is_null())
                    .unwrap_or(&json!("")),
                MAX_SUBJECT,
                "the subject",
            )?
            .trim()
            .to_owned();
            let rate = match &body["ratePerMinute"] {
                Value::Null => Some(RATE_DEFAULT),
                v => v.as_u64().filter(|r| (1..=RATE_MAX).contains(r)),
            };
            let Some(rate) = rate.filter(|_| !subject.contains(['\r', '\n'])) else {
                return Err(invalid(format!(
                    "the rate must be 1 to {RATE_MAX} messages each minute"
                )));
            };
            let scheduled_at = match body["scheduledAt"].as_str().map(str::trim) {
                None | Some("") => None,
                Some(when) => Some(format_iso_utc(
                    OffsetDateTime::parse(when, &Rfc3339)
                        .map_err(|_| invalid("the schedule must be a date and time"))?,
                )),
            };
            assert_vars(&subject, "subject")?;
            if f.campaigns.len() >= MAX_CAMPAIGNS {
                return Err(invalid(format!("at most {MAX_CAMPAIGNS} campaigns")));
            }
            let group_id = group_id(&f, &body["group"])?;
            let template_id = template_id(&f, body["template"].as_str().unwrap_or(""))?;
            f.campaigns.push(Campaign {
                id: uuid::Uuid::new_v4().to_string(),
                name,
                from_address,
                from_name,
                subject,
                group_id,
                template_id,
                rate_per_minute: rate,
                scheduled_at,
                status: "draft".into(),
                created_at: now.clone(),
            });
        }
        "campaigns/start" => {
            let c = f
                .campaigns
                .iter_mut()
                .find(|c| c.id == id)
                .ok_or_else(|| not_found("campaign"))?;
            if c.status == "finished" {
                return Err(err(ErrorCode::Conflict, "this campaign already finished"));
            }
            let later = c
                .scheduled_at
                .as_deref()
                .and_then(|at| OffsetDateTime::parse(at, &Rfc3339).ok())
                .is_some_and(|at| at > OffsetDateTime::now_utc());
            c.status = if later { "scheduled" } else { "sending" }.into();
            f.origin = Some(origin(params)?);
        }
        "campaigns/pause" => {
            f.campaigns
                .iter_mut()
                .find(|c| c.id == id)
                .ok_or_else(|| not_found("campaign"))?
                .status = "paused".into();
        }
        "campaigns/remove" => {
            let c = f
                .campaigns
                .iter()
                .find(|c| c.id == id)
                .ok_or_else(|| not_found("campaign"))?;
            if matches!(c.status.as_str(), "scheduled" | "sending") {
                return Err(err(ErrorCode::Conflict, "pause the campaign first"));
            }
            f.campaigns.retain(|c| c.id != id);
        }
        "flows/save" => {
            let name = named(&body["name"], "the flow name")?;
            let from_name = named(&body["fromName"], "the sender name")?;
            let from_address = hosted_sender(store, &body["fromAddress"])?;
            let lines = body["steps"]
                .as_array()
                .filter(|s| (1..=MAX_STEPS).contains(&s.len()))
                .ok_or_else(|| invalid(format!("a flow has 1 to {MAX_STEPS} steps")))?;
            let steps = lines
                .iter()
                .map(|l| step_of(l, &f))
                .collect::<Result<Vec<_>>>()?;
            let group_id = group_id(&f, &body["group"])?;
            if let Some(fl) = f.flows.iter_mut().find(|fl| fl.name == name) {
                (fl.steps, fl.group_id, fl.from_address, fl.from_name) =
                    (steps, group_id, from_address, from_name);
            } else {
                if f.flows.len() >= MAX_FLOWS {
                    return Err(invalid(format!("at most {MAX_FLOWS} flows")));
                }
                f.flows.push(Flow {
                    id: uuid::Uuid::new_v4().to_string(),
                    name,
                    group_id,
                    from_address,
                    from_name,
                    steps,
                    enabled: false,
                });
            }
        }
        "flows/toggle" => {
            let fl = f
                .flows
                .iter_mut()
                .find(|fl| fl.id == id)
                .ok_or_else(|| not_found("flow"))?;
            fl.enabled = !fl.enabled;
            if fl.enabled {
                f.origin = Some(origin(params)?);
            }
        }
        "flows/duplicate" => {
            if f.flows.len() >= MAX_FLOWS {
                return Err(invalid(format!("at most {MAX_FLOWS} flows")));
            }
            let mut fl = f
                .flows
                .iter()
                .find(|fl| fl.id == id)
                .cloned()
                .ok_or_else(|| not_found("flow"))?;
            let names: Vec<&str> = f.flows.iter().map(|fl| fl.name.as_str()).collect();
            fl.name = copy_name(&names, &fl.name);
            fl.id = uuid::Uuid::new_v4().to_string();
            fl.enabled = false;
            f.flows.push(fl);
        }
        "flows/remove" => {
            if !f.flows.iter().any(|fl| fl.id == id) {
                return Err(not_found("flow"));
            }
            f.flows.retain(|fl| fl.id != id);
        }
        _ => return Err(err(ErrorCode::NotFound, "unknown campaign operation")),
    }
    store.write_json(&format!("server/{FILE}"), &f, 0o640, opts)?;
    view(store)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_variables_and_plain_addresses_pass() {
        assert!(assert_vars("{address} {unsubscribeUrl} {", "text").is_ok());
        let e = assert_vars("x {name}", "subject").unwrap_err();
        assert_eq!(e.detail["variable"], "name");
        assert_eq!(
            parse_import("A@Shop.test\nb@shop.test, a@shop.test").unwrap(),
            ["a@shop.test", "b@shop.test"]
        );
        assert_eq!(
            parse_import(r#"[{"address":"c@d.test"},"e@f.test"]"#).unwrap(),
            ["c@d.test", "e@f.test"]
        );
        for bad in ["x", "a@b", "a b@c.test", "a@-b.test", "a@b.t3st"] {
            assert!(parse_import(bad).is_err(), "{bad}");
        }
        assert_eq!(copy_name(&["N copy"], "N"), "N copy 2");
    }
}
