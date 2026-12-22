//! Root account templates (`/api/server/account-templates`): per-plan DNS zone lines and the
//! text of the default and suspended pages. Saved in `server/account-templates.json`;
//! every change is checked against the read revision, and the zone lines must form a valid zone
//! with the default records of a sample account, with and without IPv6.

use serde_json::{Map, Value, json};
use uuid::Uuid;
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::dns::{DefaultZoneOptions, MAX_TTL, default_zone_records, validate_zone};
use xpanel_os::types::{RecordInput, ZoneRecord};
use xpanel_state::validate::panel_config_revision;
use xpanel_state::{StateStore, now_iso_utc};

const REL: &str = "account-templates.json";
const PLACEHOLDERS: [&str; 4] = ["%domain%", "%ipv4%", "%ipv6%", "%mailhost%"];
const RECORD_TYPES: [&str; 7] = ["A", "AAAA", "CNAME", "MX", "TXT", "SRV", "CAA"];
const TEMPLATES_MAX: usize = 20;
const RECORDS_MAX: usize = 50;
const LINE_BYTES_MAX: usize = 1024;
const NAME_MAX: usize = 64;
const TITLE_MAX: usize = 140;
const BODY_MAX: usize = 2000;
const INPUT_KEYS: [&str; 6] = [
    "defaultPage",
    "expectedRevision",
    "name",
    "planIds",
    "suspendedPage",
    "zone",
];

/// RFC 5737 and RFC 3849 documentation addresses: a preview never shows a real host.
#[derive(Clone, Copy)]
struct Sample<'a> {
    domain: &'a str,
    ipv4: &'a str,
    ipv6: Option<&'a str>,
    mail_host: &'a str,
}

const SAMPLE: Sample<'static> = Sample {
    domain: "example.com",
    ipv4: "192.0.2.10",
    ipv6: Some("2001:db8::10"),
    mail_host: "mail.example.com",
};

/// One change of the templates list.
#[derive(Clone, Copy)]
pub enum Change<'a> {
    Create,
    Update(&'a str),
    Delete(&'a str),
}

fn refused(code: ErrorCode, message: impl Into<String>) -> XpanelError {
    let mut e = XpanelError::new(code, message);
    e.detail.insert("stateChanged".into(), json!(false));
    e
}

fn invalid(message: impl Into<String>) -> XpanelError {
    refused(ErrorCode::Validation, message)
}

fn line_error(line: usize, message: String) -> XpanelError {
    let mut e = invalid(message).on_field("zone");
    e.detail.insert("line".into(), json!(line));
    e
}

fn exact_keys(obj: &Map<String, Value>, keys: &[&str]) -> bool {
    obj.len() == keys.len() && keys.iter().all(|k| obj.contains_key(*k))
}

fn is_uuid(s: &str) -> bool {
    Uuid::parse_str(s).is_ok_and(|u| u.hyphenated().to_string() == s)
}

/// `@`, `*`, or relative labels such as `www`, `_dmarc`, `_sip._tcp`, `*.dev`.
fn is_owner(name: &str) -> bool {
    if name == "@" || name == "*" {
        return true;
    }
    let labels = name.strip_prefix("*.").unwrap_or(name);
    !labels.is_empty()
        && labels.split('.').all(|l| {
            let b = l.as_bytes();
            (1..=63).contains(&b.len())
                && b.iter().all(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'-'
                })
                && b[0] != b'-'
                && b[b.len() - 1] != b'-'
        })
}

/// The first `%name%` token that is not a known placeholder.
fn unknown_placeholder(content: &str) -> Option<String> {
    let mut rest = content;
    while let Some(start) = rest.find('%') {
        let after = &rest[start + 1..];
        let end = after.find('%')?;
        let inner = &after[..end];
        if inner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            let token = format!("%{inner}%");
            if !PLACEHOLDERS.contains(&token.as_str()) {
                return Some(token);
            }
            rest = &after[end + 1..];
        } else {
            rest = after;
        }
    }
    None
}

/// One record per line, BIND order without class: `name ttl type [priority] content`. Blank
/// lines and `;` comments are skipped.
pub(crate) fn parse_zone(text: &str) -> Result<Vec<Value>> {
    let mut records = Vec::new();
    for (index, raw) in text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .enumerate()
    {
        let n = index + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if line.len() > LINE_BYTES_MAX || line.chars().any(char::is_control) {
            return Err(line_error(
                n,
                format!("line {n} is too long or has control characters"),
            ));
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        let name = parts[0];
        if !is_owner(name) {
            return Err(line_error(
                n,
                format!("line {n}: the name must be @, * or relative labels such as www"),
            ));
        }
        let ttl = parts
            .get(1)
            .filter(|t| (1..=10).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|t| t.parse::<u64>().ok())
            .filter(|t| *t <= u64::from(MAX_TTL))
            .ok_or_else(|| {
                line_error(n, format!("line {n}: the TTL must be a number of seconds"))
            })?;
        let rtype = parts
            .get(2)
            .map(|t| t.to_ascii_uppercase())
            .unwrap_or_default();
        if !RECORD_TYPES.contains(&rtype.as_str()) {
            return Err(line_error(
                n,
                format!(
                    "line {n}: the type must be one of {}",
                    RECORD_TYPES.join(", ")
                ),
            ));
        }
        let prioritized = rtype == "MX" || rtype == "SRV";
        let priority = if prioritized {
            let p = parts
                .get(3)
                .filter(|p| (1..=5).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|p| p.parse::<u16>().ok())
                .ok_or_else(|| {
                    line_error(
                        n,
                        format!("line {n}: {rtype} needs a priority before its content"),
                    )
                })?;
            Some(p)
        } else {
            None
        };
        let content = parts[if prioritized { 4 } else { 3 }.min(parts.len())..].join(" ");
        if content.is_empty() {
            return Err(line_error(
                n,
                format!("line {n}: the record content is missing"),
            ));
        }
        if let Some(token) = unknown_placeholder(&content) {
            return Err(line_error(
                n,
                format!("line {n}: unknown placeholder {token}"),
            ));
        }
        records.push(json!({ "name": name, "ttl": ttl, "type": rtype, "priority": priority, "content": content }));
        if records.len() > RECORDS_MAX {
            return Err(invalid(format!(
                "a template holds at most {RECORDS_MAX} records"
            )));
        }
    }
    Ok(records)
}

/// Canonical text for editing: `parse_zone(&format_zone(r)) == r`.
pub(crate) fn format_zone(records: &[Value]) -> String {
    records
        .iter()
        .map(|r| {
            let mut parts = vec![
                r["name"].as_str().unwrap_or_default().to_owned(),
                r["ttl"].to_string(),
                r["type"].as_str().unwrap_or_default().to_owned(),
            ];
            if let Some(p) = r["priority"].as_u64() {
                parts.push(p.to_string());
            }
            parts.push(r["content"].as_str().unwrap_or_default().to_owned());
            parts.join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The default zone plus the template records of one account, validated as one zone. A record
/// using `%ipv6%` is left out when the account has no IPv6 address.
fn preview(records: &[Value], sample: &Sample) -> Result<Vec<ZoneRecord>> {
    let defaults = default_zone_records(&DefaultZoneOptions {
        zone: sample.domain.to_owned(),
        ipv4: sample.ipv4.to_owned(),
        ipv6: sample.ipv6.map(str::to_owned),
        nameservers: vec![
            format!("ns1.{}", sample.domain),
            format!("ns2.{}", sample.domain),
        ],
        hostmaster: format!("hostmaster@{}", sample.domain),
        serial: Some(2_026_010_101),
        mx_host: Some(sample.mail_host.to_owned()),
        with_mail: true,
        spf_extra: None,
    })?;
    let mut inputs: Vec<RecordInput> = defaults
        .into_iter()
        .map(|r| RecordInput {
            zone: r.zone,
            name: r.name,
            record_type: r.record_type.as_str().to_owned(),
            ttl: r.ttl,
            content: r.content,
            priority: r.priority,
        })
        .collect();
    inputs.extend(expand(records, sample));
    validate_zone(&inputs)
}

/// The template records with the account's values in place of the placeholders. A record using
/// `%ipv6%` is left out when the account has no IPv6 address.
fn expand(records: &[Value], account: &Sample) -> Vec<RecordInput> {
    records
        .iter()
        .filter_map(|r| {
            let content = r["content"].as_str().unwrap_or_default();
            if account.ipv6.is_none() && content.contains("%ipv6%") {
                return None;
            }
            Some(RecordInput {
                zone: account.domain.to_owned(),
                name: r["name"].as_str().unwrap_or_default().to_owned(),
                record_type: r["type"].as_str().unwrap_or_default().to_owned(),
                ttl: r["ttl"]
                    .as_u64()
                    .and_then(|t| u32::try_from(t).ok())
                    .unwrap_or(0),
                content: content
                    .replace("%domain%", account.domain)
                    .replace("%ipv4%", account.ipv4)
                    .replace("%ipv6%", account.ipv6.unwrap_or_default())
                    .replace("%mailhost%", account.mail_host),
                priority: r["priority"].as_u64().and_then(|p| u16::try_from(p).ok()),
            })
        })
        .collect()
}

fn check_zone(records: &[Value]) -> Result<()> {
    let no_v6 = Sample {
        ipv6: None,
        ..SAMPLE
    };
    preview(records, &SAMPLE)
        .and_then(|_| preview(records, &no_v6))
        .map(|_| ())
        .map_err(|e| {
            invalid(format!(
                "the template records do not form a valid zone with the default records: {}",
                e.message
            ))
            .on_field("zone")
        })
}

fn text_of(v: Option<&Value>, what: &str, max: usize, multiline: bool) -> Result<String> {
    let bad = || {
        invalid(format!(
            "{what} must be at most {max} characters of plain text without HTML"
        ))
    };
    let raw = v.and_then(Value::as_str).ok_or_else(bad)?;
    let text = raw.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.trim();
    let forbidden = |c: char| {
        (c.is_control() && c != '\n')
            || c == '<'
            || c == '>'
            || matches!(c, '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}')
    };
    if text.chars().count() > max
        || text.chars().any(forbidden)
        || (!multiline && text.contains('\n'))
    {
        return Err(bad());
    }
    Ok(text.to_owned())
}

fn page_of(v: Option<&Value>, what: &str) -> Result<Value> {
    let obj = v
        .and_then(Value::as_object)
        .filter(|o| exact_keys(o, &["body", "title"]))
        .ok_or_else(|| invalid(format!("the {what} needs exactly a title and a body")))?;
    Ok(json!({
        "title": text_of(obj.get("title"), &format!("the {what} title"), TITLE_MAX, false)?,
        "body": text_of(obj.get("body"), &format!("the {what} body"), BODY_MAX, true)?,
    }))
}

fn plan_ids_of(v: Option<&Value>) -> Result<Vec<String>> {
    let bad = || invalid("planIds must be distinct plan identities");
    let mut ids: Vec<String> = v
        .and_then(Value::as_array)
        .filter(|a| a.len() <= 1000)
        .ok_or_else(bad)?
        .iter()
        .map(|id| {
            id.as_str()
                .filter(|s| is_uuid(s))
                .map(str::to_owned)
                .ok_or_else(bad)
        })
        .collect::<Result<_>>()?;
    let count = ids.len();
    ids.sort();
    ids.dedup();
    if ids.len() != count {
        return Err(bad());
    }
    Ok(ids)
}

/// The template fields a root writes, from the form or from a saved record.
fn fields_of(obj: &Map<String, Value>, records: Vec<Value>) -> Result<Map<String, Value>> {
    let name = text_of(obj.get("name"), "the template name", NAME_MAX, false)
        .map_err(|e| e.on_field("name"))?;
    if name.is_empty() {
        return Err(invalid("the template name is required").on_field("name"));
    }
    let mut out = Map::new();
    out.insert("name".into(), json!(name));
    out.insert("records".into(), json!(records));
    out.insert(
        "defaultPage".into(),
        page_of(obj.get("defaultPage"), "default page")?,
    );
    out.insert(
        "suspendedPage".into(),
        page_of(obj.get("suspendedPage"), "suspended page")?,
    );
    out.insert("planIds".into(), json!(plan_ids_of(obj.get("planIds"))?));
    Ok(out)
}

fn record_of(raw: &Value) -> Option<Map<String, Value>> {
    let obj = raw.as_object()?;
    let id = obj.get("id")?.as_str().filter(|s| is_uuid(s))?;
    let saved = obj.get("records")?.as_array()?;
    let records = parse_zone(&format_zone(saved)).ok()?;
    if &records != saved || check_zone(&records).is_err() {
        return None;
    }
    let mut out = fields_of(obj, records).ok()?;
    out.insert("id".into(), json!(id));
    out.insert("updatedAt".into(), json!(obj.get("updatedAt")?.as_str()?));
    out.insert("updatedBy".into(), json!(obj.get("updatedBy")?.as_str()?));
    Some(out)
}

/// The saved list; `None` when the file is not one this module wrote.
fn saved_list(raw: Option<&Value>) -> Option<Vec<Map<String, Value>>> {
    let Some(raw) = raw else {
        return Some(Vec::new());
    };
    let items = raw.get("templates")?.as_array()?;
    if items.len() > TEMPLATES_MAX {
        return None;
    }
    let list: Vec<Map<String, Value>> = items.iter().map(record_of).collect::<Option<_>>()?;
    let mut names: Vec<String> = list
        .iter()
        .map(|t| t["name"].as_str().unwrap_or_default().to_lowercase())
        .collect();
    let mut plans: Vec<&Value> = list
        .iter()
        .flat_map(|t| t["planIds"].as_array().into_iter().flatten())
        .collect();
    let (n, p) = (names.len(), plans.len());
    names.sort();
    names.dedup();
    plans.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    plans.dedup();
    (names.len() == n && plans.len() == p).then_some(list)
}

fn revision(raw: Option<&Value>) -> String {
    panel_config_revision("account-templates", raw.unwrap_or(&Value::Null))
}

fn view_of(store: &StateStore, raw: Option<&Value>) -> Result<Value> {
    let list = saved_list(raw);
    let state = match (raw, &list) {
        (None, _) => "default",
        (Some(_), Some(_)) => "saved",
        (Some(_), None) => "invalid",
    };
    let templates: Vec<Value> = list
        .unwrap_or_default()
        .into_iter()
        .map(|mut t| {
            let records = t["records"].as_array().cloned().unwrap_or_default();
            let shown: Vec<Value> = preview(&records, &SAMPLE)
                .unwrap_or_default()
                .into_iter()
                .map(|r| json!({ "name": r.name, "type": r.record_type, "ttl": r.ttl, "priority": r.priority, "content": r.content }))
                .collect();
            t.insert("zone".into(), json!(format_zone(&records)));
            t.insert("preview".into(), json!(shown));
            Value::Object(t)
        })
        .collect();
    let plans: Vec<Value> = store
        .list_plans(None)?
        .into_iter()
        .map(|p| json!({ "id": p.id, "name": p.name }))
        .collect();
    Ok(json!({
        "state": state,
        "revision": revision(raw),
        "templates": templates,
        "plans": plans,
        "placeholders": PLACEHOLDERS,
        "sample": { "domain": SAMPLE.domain, "ipv4": SAMPLE.ipv4, "ipv6": SAMPLE.ipv6, "mailHost": SAMPLE.mail_host },
        // Account creation adds the zone records; the agent publishes the page text for the plan's accounts.
        "application": { "appliedToNewAccounts": true, "defaultPagePublished": true, "suspendedPagePublished": true },
    }))
}

/// Account creation, before anything is saved: the records of the template that names `plan_id`,
/// or `None` when no template does. An unreadable templates file, or records that cannot form a
/// zone for `domain`, refuse the creation.
pub(crate) fn records_for_new_account(
    store: &StateStore,
    plan_id: &str,
    domain: &str,
) -> Result<Option<Vec<Value>>> {
    let list = saved_list(read(store)?.as_ref()).ok_or_else(|| {
        let mut e = refused(
            ErrorCode::PreconditionFailed,
            "the saved account templates require review before accounts can be created",
        );
        e.detail
            .insert("reason".into(), json!("account_templates_invalid"));
        e
    })?;
    let Some(template) = list.into_iter().find(|t| {
        t["planIds"]
            .as_array()
            .is_some_and(|p| p.iter().any(|id| id == plan_id))
    }) else {
        return Ok(None);
    };
    let records = template["records"].as_array().cloned().unwrap_or_default();
    let mail_host = format!("mail.{domain}");
    let sample = Sample {
        domain,
        mail_host: &mail_host,
        ..SAMPLE
    };
    let no_v6 = Sample {
        ipv6: None,
        ..sample
    };
    if preview(&records, &sample)
        .and_then(|_| preview(&records, &no_v6))
        .is_err()
    {
        let mut e = refused(
            ErrorCode::PreconditionFailed,
            "the plan template records do not form a valid zone for this domain",
        );
        e.detail
            .insert("reason".into(), json!("account_template_zone_invalid"));
        e.detail.insert("templateId".into(), template["id"].clone());
        return Err(e);
    }
    Ok(Some(records))
}

/// The template records of a new account's zone, with its own domain and addresses.
pub(crate) fn account_records(
    records: &[Value],
    domain: &str,
    ipv4: &str,
    ipv6: Option<&str>,
) -> Vec<RecordInput> {
    let mail_host = format!("mail.{domain}");
    expand(
        records,
        &Sample {
            domain,
            ipv4,
            ipv6,
            mail_host: &mail_host,
        },
    )
}

fn read(store: &StateStore) -> Result<Option<Value>> {
    store.server_settings().read_value_if_exists(REL)
}

/// `GET /api/server/account-templates`.
pub fn view(store: &StateStore) -> Result<Value> {
    view_of(store, read(store)?.as_ref())
}

/// One create, update or delete against the read revision. Answers the new view and the id it
/// changed.
pub fn change(store: &StateStore, actor: &str, change: Change<'_>, body: &Value) -> Result<Value> {
    let obj = body
        .as_object()
        .ok_or_else(|| invalid("a JSON object is required"))?;
    let fields = match change {
        Change::Delete(_) => {
            if !exact_keys(obj, &["expectedRevision"]) {
                return Err(invalid("only the observed templates revision is accepted"));
            }
            None
        }
        Change::Create | Change::Update(_) => {
            if !exact_keys(obj, &INPUT_KEYS) {
                return Err(invalid(
                    "exactly name, zone, defaultPage, suspendedPage, planIds and expectedRevision are required",
                ));
            }
            let zone = obj
                .get("zone")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("the zone template must be text"))?;
            let records = parse_zone(zone)?;
            check_zone(&records)?;
            Some(fields_of(obj, records)?)
        }
    };
    let expected = obj
        .get("expectedRevision")
        .and_then(Value::as_str)
        .filter(|r| r.len() == 64 && r.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| invalid("the observed templates revision is required"))?;

    let raw = read(store)?;
    if revision(raw.as_ref()) != expected {
        return Err(refused(
            ErrorCode::Conflict,
            "templates changed since they were read; reload before saving",
        ));
    }
    let mut list = saved_list(raw.as_ref()).ok_or_else(|| {
        refused(
            ErrorCode::PreconditionFailed,
            "the saved templates file requires review before it can be changed",
        )
    })?;
    let index = match change {
        Change::Create => None,
        Change::Update(id) | Change::Delete(id) => Some(
            list.iter()
                .position(|t| t["id"] == id)
                .ok_or_else(|| refused(ErrorCode::NotFound, "template not found"))?,
        ),
    };
    if let Some(f) = &fields {
        let known: Vec<String> = store.list_plans(None)?.into_iter().map(|p| p.id).collect();
        let wanted: Vec<&str> = f["planIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let missing: Vec<&str> = wanted
            .iter()
            .copied()
            .filter(|id| !known.iter().any(|k| k == id))
            .take(10)
            .collect();
        if !missing.is_empty() {
            let mut e = invalid("these plans do not exist");
            e.detail.insert("missing".into(), json!(missing));
            return Err(e);
        }
        let others = list
            .iter()
            .enumerate()
            .filter(|(at, _)| Some(*at) != index)
            .map(|(_, t)| t);
        let name = f["name"].as_str().unwrap_or_default().to_lowercase();
        let mut taken: Vec<&str> = Vec::new();
        for t in others {
            if t["name"].as_str().unwrap_or_default().to_lowercase() == name {
                return Err(refused(
                    ErrorCode::Conflict,
                    "a template with this name already exists",
                )
                .on_field("name"));
            }
            taken.extend(wanted.iter().copied().filter(|id| {
                t["planIds"]
                    .as_array()
                    .is_some_and(|p| p.iter().any(|x| x == *id))
            }));
        }
        if !taken.is_empty() {
            let mut e = refused(
                ErrorCode::Conflict,
                "a plan can use only one template; remove it from the other template first",
            );
            e.detail.insert(
                "plans".into(),
                json!(taken.into_iter().take(10).collect::<Vec<_>>()),
            );
            return Err(e);
        }
        if index.is_none() && list.len() >= TEMPLATES_MAX {
            return Err(refused(
                ErrorCode::LimitExceeded,
                format!("at most {TEMPLATES_MAX} templates can be saved"),
            ));
        }
    }
    let changed = if let Some(mut f) = fields {
        let id = match change {
            Change::Update(id) => id.to_owned(),
            _ => Uuid::new_v4().to_string(),
        };
        f.insert("id".into(), json!(id));
        f.insert("updatedAt".into(), json!(now_iso_utc()));
        f.insert("updatedBy".into(), json!(actor));
        match index {
            Some(at) => list[at] = f,
            None => list.push(f),
        }
        id
    } else {
        let removed = list.remove(index.unwrap_or_default());
        removed["id"].as_str().unwrap_or_default().to_owned()
    };
    let next = json!({ "templates": list });
    store.server_settings().write_json(REL, &next)?;
    let mut out = view_of(store, Some(&next))?;
    out["changed"] = json!(changed);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zone_lines_round_trip_and_bad_lines_name_their_line() {
        let text = "; mail\nblog 3600 CNAME %domain%.\n@ 3600 mx 10 mx1.%domain%.\n\n_dmarc 3600 TXT v=DMARC1; p=reject\nv6 3600 AAAA %ipv6%";
        let records = parse_zone(text).unwrap();
        assert_eq!(records.len(), 4);
        assert_eq!(records[1]["type"], "MX");
        assert_eq!(records[1]["priority"], 10);
        assert_eq!(records[2]["content"], "v=DMARC1; p=reject");
        assert_eq!(parse_zone(&format_zone(&records)).unwrap(), records);
        check_zone(&records).unwrap();
        for (line, bad) in [
            "ftp.example.com. 3600 A %ipv4%",
            "www 99999999 A %ipv4%",
            "www 3600 NS ns1.example.com.",
            "@ 3600 MX mx1.%domain%.",
            "www 3600 A",
            "www 3600 A %username%",
        ]
        .iter()
        .enumerate()
        {
            let err = parse_zone(&format!("; head\n{bad}")).unwrap_err();
            assert_eq!(
                err.detail["line"],
                json!(2),
                "{line} {bad}: {}",
                err.message
            );
        }
        // An address at www conflicts with the default www CNAME.
        let clash = parse_zone("www 3600 A %ipv4%").unwrap();
        assert!(check_zone(&clash).is_err());
    }
}
