//! What an account settles for the mail of each of its domains (`/api/account/mailx/domains`):
//! the MTA-STS policy for mail that comes in, the reports of other mail servers, and the text
//! under outgoing messages. One file per account; the generation applies it.

use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, Method};
use axum::response::Response;
use axum::{Extension, body::Bytes};
use serde::Deserialize;
use serde_json::{Value, json};
use xpanel_core::{Account, ErrorCode, XpanelError};
use xpanel_os::mail_domains::{
    self as set, Footer, MailDomain, MailDomains, TlsPolicy, dmarc_record, mail_servers,
    policy_host, policy_record, report_address, tls_report_record,
};
use xpanel_os::mta_sts::{MAX_AGE, Mode};
use xpanel_state::paths::AccountSetting;
use xpanel_state::{DnsRecordType, DnsZoneState, MutationOptions, StateStore};

use crate::AppState;
use crate::account_mailx::{bare, own_domains, own_mailboxes, relative_to, username};
use crate::mail_policy::{check_revision, field_err, revision, stored};
use crate::routes::ApiError;
use crate::routes::CallerContext;
use crate::routes::xpanel::{
    DELIVERABILITY_TOOLS, account_audit, mailx_owner, mailx_read, mailx_saved,
};
use crate::routes::{json_response, parse_json_object};
use crate::session::RequestMeta;

const PATH: &str = "/api/account/mailx/domains";
/// What a new policy starts with: a week, as long as RFC 8461 names for one that is enforced.
const HOLD: u32 = 604_800;

/// The change of one domain; a part that is absent stays as it is.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Change {
    domain: String,
    #[serde(default)]
    tls: Option<TlsChange>,
    #[serde(default)]
    reports: Option<bool>,
    #[serde(default)]
    footer: Option<FooterChange>,
    expected_revision: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TlsChange {
    mode: Mode,
    #[serde(default)]
    max_age: Option<u32>,
    /// The mail servers of a domain whose zone is elsewhere.
    #[serde(default)]
    mx: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FooterChange {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    text: Option<String>,
}

fn saved(store: &StateStore, aid: &str) -> xpanel_core::Result<(MailDomains, String)> {
    let raw = store.read_account_setting::<Value>(aid, AccountSetting::MailDomains)?;
    let revision = revision("mail-domains", raw.as_ref());
    let parsed = raw.map(serde_json::from_value).transpose().map_err(|_| {
        XpanelError::with_detail(
            ErrorCode::PreconditionFailed,
            "the saved settings of the mail domains require review",
            [("reason".to_owned(), json!("saved_policy_review"))].into(),
        )
    })?;
    Ok((parsed.unwrap_or_default(), revision))
}

fn now() -> u64 {
    u64::try_from(xpanel_os::time_util::now_epoch_millis() / 1000).unwrap_or_default()
}

/// The zone here that holds the records of `domain`.
fn zone_of<'z>(zones: &'z [DnsZoneState], domain: &str) -> Option<&'z DnsZoneState> {
    let holding = zones
        .iter()
        .filter(|z| relative_to(domain, &z.name).is_some());
    holding.max_by_key(|z| z.name.len())
}

fn servers_in(zone: Option<&DnsZoneState>, domain: &str) -> Vec<String> {
    let Some(zone) = zone else {
        return Vec::new();
    };
    let mx = zone.records.iter();
    let mx = mx.filter(|r| r.r#type == DnsRecordType::Mx);
    let mx = mx.map(|r| (r.name.as_str(), r.content.as_str(), r.priority));
    mail_servers(domain, &bare(&zone.name), mx)
}

/// `GET /api/account/mailx/domains` without what the host says.
pub fn view(store: &StateStore, aid: &str) -> xpanel_core::Result<Value> {
    let (saved, revision) = saved(store, aid)?;
    let snapshot = store.read_snapshot()?;
    let boxes = own_mailboxes(store, aid)?;
    let routing = stored(store, "routing")?.unwrap_or_default();
    let elsewhere = |domain: &str| {
        let rows = routing["policy"]["domains"]
            .as_array()
            .into_iter()
            .flatten();
        let mut own = rows.filter(|r| r["domain"] == domain);
        own.any(|r| r["mode"] != "local")
    };
    let mut domains = Vec::new();
    for domain in own_domains(store, aid)? {
        let set = saved.domains.get(&domain).cloned().unwrap_or_default();
        let zone = zone_of(&snapshot.zones, &domain);
        let suffix = format!("@{domain}");
        let mailboxes = boxes.iter().filter(|b| b.ends_with(&suffix)).count();
        let in_zone = servers_in(zone, &domain);
        let policy = set.policy(in_zone.clone(), now());
        // A zone kept elsewhere gets these by hand; one that is here says them by itself.
        let mut records = Vec::new();
        if zone.is_none() {
            let mut add = |name: String, kind: &str, value: String| {
                records.push(json!({ "name": name, "type": kind, "value": value }));
            };
            if let Some(policy) = &policy {
                add(policy_host(&domain), "CNAME", format!("{domain}."));
                add(format!("_mta-sts.{domain}"), "TXT", policy_record(policy));
            }
            if set.reports {
                add(
                    format!("_smtp._tls.{domain}"),
                    "TXT",
                    tls_report_record(None, &domain),
                );
                add(
                    format!("_dmarc.{domain}"),
                    "TXT",
                    dmarc_record(None, &domain),
                );
            }
        }
        let tls = set.tls.as_ref();
        domains.push(json!({
            "domain": domain,
            "mailboxes": mailboxes,
            "mail": if elsewhere(&domain) { "elsewhere" } else if mailboxes == 0 { "none" } else { "here" },
            "zone": zone.map(|z| bare(&z.name)),
            "servers": if in_zone.is_empty() { tls.map(|t| t.mx.clone()).unwrap_or_default() } else { in_zone },
            "mode": policy.map_or(Mode::None, |p| p.mode),
            "maxAge": tls.filter(|t| t.mode != Mode::None).map_or(HOLD, |t| t.max_age),
            "ends": tls.and_then(|t| t.ends).filter(|ends| *ends > now()),
            "reports": set.reports,
            "reportAddress": report_address(&domain),
            "footer": set.footer.unwrap_or(Footer { enabled: false, text: String::new() }),
            "records": records,
        }));
    }
    Ok(json!({
        "context": { "account": username(store, aid)? },
        "revision": revision,
        "domains": domains,
        "limits": { "minAge": set::MIN_HOLD, "maxAge": MAX_AGE, "footer": set::FOOTER_MAX },
    }))
}

fn wrong(reason: &str, message: &str) -> XpanelError {
    XpanelError::with_detail(
        ErrorCode::PreconditionFailed,
        message,
        [("reason".to_owned(), json!(reason))].into(),
    )
}

/// The policy after a change. One that was published is not just dropped: other servers keep it as
/// long as it said, so for that time a policy that asks for nothing takes its place (RFC 8461 8.3).
fn next_policy(before: Option<&TlsPolicy>, change: TlsChange, now: u64) -> Option<TlsPolicy> {
    let kept = before.filter(|b| b.mode != Mode::None);
    // The longest time counts: a policy of a year is not forgotten because a day follows it.
    let held = match kept {
        Some(b) => b.held.max(Some(now + u64::from(b.max_age))),
        None => before.and_then(|b| b.ends),
    };
    if change.mode == Mode::None {
        let before = before?;
        if kept.is_none() {
            return Some(before.clone()).filter(|b| b.ends.is_some_and(|ends| ends > now));
        }
        return Some(TlsPolicy {
            mode: Mode::None,
            mx: before.mx.clone(),
            max_age: set::MIN_HOLD,
            ends: held,
            held: None,
        });
    }
    let mx = change
        .mx
        .map(|names| names.iter().map(|n| bare(n)).collect());
    let mx = mx.or_else(|| before.map(|b| b.mx.clone()));
    let max_age = change.max_age.or_else(|| kept.map(|b| b.max_age));
    let next = TlsPolicy {
        mode: change.mode,
        mx: mx.unwrap_or_default(),
        max_age: max_age.unwrap_or(HOLD),
        ends: None,
        held: held.filter(|held| *held > now),
    };
    let same = |b: &&TlsPolicy| (b.mode, &b.mx, b.max_age) == (next.mode, &next.mx, next.max_age);
    Some(kept.filter(same).cloned().unwrap_or(next))
}

/// `PUT /api/account/mailx/domains`. `sound` tells that the look from outside found nothing that
/// would keep mail away.
pub fn put(
    store: &StateStore,
    aid: &str,
    body: &Value,
    sound: bool,
    opts: &MutationOptions,
) -> xpanel_core::Result<Value> {
    let change: Change = serde_json::from_value(body.clone())
        .map_err(|e| XpanelError::new(ErrorCode::Validation, e.to_string()))?;
    let own = own_domains(store, aid)?;
    if !own.contains(&change.domain) {
        return Err(XpanelError::new(ErrorCode::NotFound, "domain not found"));
    }
    let (mut all, current) = saved(store, aid)?;
    check_revision(
        &json!({ "expectedRevision": change.expected_revision }),
        &current,
    )?;
    let before = all.domains.remove(&change.domain).unwrap_or_default();
    let mut next = before.clone();
    if let Some(tls) = change.tls {
        if tls.mode != Mode::None {
            let host = policy_host(&change.domain);
            let taken = |d: &xpanel_state::Domain| d.name.eq_ignore_ascii_case(&host);
            if store.list_domains(None)?.iter().any(taken) {
                return Err(wrong(
                    "policy_name_taken",
                    "the name mta-sts under this domain is a domain of its own here, so the policy cannot be served",
                ));
            }
        }
        if tls.mode == Mode::Enforce && !sound {
            return Err(wrong(
                "policy_not_sound",
                "the policy can be enforced once the check finds every part in order",
            ));
        }
        let snapshot = store.read_snapshot()?;
        let in_zone = servers_in(zone_of(&snapshot.zones, &change.domain), &change.domain);
        let enforces = tls.mode == Mode::Enforce;
        next.tls = next_policy(before.tls.as_ref(), tls, now());
        // The check looked at the servers that are published now, not at the ones given here.
        let servers = |t: Option<&TlsPolicy>| t.map(|t| t.mx.clone()).unwrap_or_default();
        if enforces
            && in_zone.is_empty()
            && servers(next.tls.as_ref()) != servers(before.tls.as_ref())
        {
            return Err(field_err(
                "mx",
                "other mail servers are saved in the test mode first and checked there, before the policy is enforced",
            ));
        }
        let named =
            |t: &TlsPolicy| t.mode == Mode::None || !(in_zone.is_empty() && t.mx.is_empty());
        if !next.tls.as_ref().is_none_or(named) {
            return Err(field_err(
                "mx",
                "the domain has no MX record in a zone on this server, so its mail servers must be named",
            ));
        }
    }
    if let Some(on) = change.reports {
        let suffix = format!("@{}", change.domain);
        let has_box = own_mailboxes(store, aid)?
            .iter()
            .any(|b| b.ends_with(&suffix));
        let routing = stored(store, "routing")?.unwrap_or_default();
        let mut rows = routing["policy"]["domains"]
            .as_array()
            .into_iter()
            .flatten();
        let elsewhere = rows.any(|r| r["domain"] == change.domain && r["mode"] != "local");
        if on && (!has_box || elsewhere) {
            return Err(wrong(
                "no_mail_here",
                "reports arrive by mail, so they need a domain with mailboxes on this server",
            ));
        }
        next.reports = on;
    }
    if let Some(footer) = change.footer {
        let was = before.footer.clone();
        let (on, words) = was.map_or_else(Default::default, |f| (f.enabled, f.text));
        let enabled = footer.enabled.unwrap_or(on);
        let text = footer.text.map_or(words, |t| t.replace("\r\n", "\n"));
        let kept = enabled || !text.trim().is_empty();
        next.footer = kept.then_some(Footer { enabled, text });
    }
    next.check()
        .map_err(|field| field_err(field, "the value is out of its range"))?;
    let changed = next != before;
    if changed {
        if next != MailDomain::default() {
            all.domains.insert(change.domain, next);
        }
        all.domains.retain(|domain, _| own.contains(domain));
        let rel = store
            .account_setting_path(aid, AccountSetting::MailDomains)?
            .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
        store.write_json(&rel, &all, 0o600, opts)?;
    }
    let mut out = view(store, aid)?;
    out["stateChanged"] = json!(changed);
    Ok(out)
}

// ---- Routes ---------------------------------------------------------------------------------------

async fn owner(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    method: Method,
    path: &str,
    query: Option<String>,
) -> Result<(CallerContext, Account), ApiError> {
    mailx_owner(
        state,
        headers,
        meta,
        method,
        path,
        DELIVERABILITY_TOOLS,
        query,
    )
    .await
}

/// Asks the agent about the mail domains of an account.
async fn agent(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    op: &str,
    body: Value,
) -> Result<Value, ApiError> {
    let path = format!(
        "/host/mailx/accounts/{}/mail-domains/{op}",
        account.username
    );
    state
        .forward_agent_json(Some(caller), Method::POST, &path, Some(body))
        .await
}

/// The saved settings with what the host serves and found at the last look.
async fn with_host(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    mut view: Value,
) -> Value {
    let said = agent(state, caller, account, "status", json!({})).await;
    let said = said.unwrap_or_default();
    for row in view["domains"].as_array_mut().into_iter().flatten() {
        let domain = row["domain"].as_str().unwrap_or_default().to_owned();
        row["certificate"] = said["certificates"][&domain].clone();
        row["check"] = said["checks"][&domain].clone();
    }
    view
}

pub async fn read(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = owner(&state, &headers, meta.as_deref(), Method::GET, PATH, q).await?;
    let op = "account.mailx.domains.get";
    let view = mailx_read(&state, &caller, &account, op, json!({})).await?;
    let view = with_host(&state, &caller, &account, view).await;
    Ok(json_response(view))
}

pub async fn change(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = owner(&state, &headers, meta.as_deref(), Method::PUT, PATH, q).await?;
    let parsed = Value::Object(parse_json_object(&body)?);
    // Enforcing a policy that does not hold keeps mail away, so the server looks for itself.
    let sound = parsed["tls"]["mode"] == "enforce" && {
        let asked = json!({ "domain": parsed["domain"] });
        let said = agent(&state, &caller, &account, "check", asked).await?;
        said["ok"] == true
    };
    let op = "account.mailx.domains.put";
    let body = json!({ "change": parsed, "sound": sound });
    let view = mailx_saved(&state, &caller, &account, op, body).await?;
    let view = with_host(&state, &caller, &account, view).await;
    Ok(json_response(view))
}

pub async fn check(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = "/api/account/mailx/domains/check";
    let (caller, account) = owner(&state, &headers, meta.as_deref(), Method::POST, path, q).await?;
    let parsed = Value::Object(parse_json_object(&body)?);
    let asked = json!({ "domain": parsed["domain"] });
    let said = agent(&state, &caller, &account, "check", asked).await?;
    Ok(json_response(said))
}

/// `{ domain, days, read }`: the numbers of a domain; `read` first takes in what waits.
pub async fn reports(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = "/api/account/mailx/domains/reports";
    let (caller, account) = owner(&state, &headers, meta.as_deref(), Method::POST, path, q).await?;
    let parsed = Value::Object(parse_json_object(&body)?);
    let reads = parsed["read"] == true;
    if reads {
        // Reading in takes the messages out of the mailbox and rewrites the numbers.
        state
            .assert_may_also(&caller, "/api/account/mailx/domains", "PUT")
            .await?;
    }
    let op = if reads { "read-reports" } else { "reports" };
    let asked = json!({ "domain": parsed["domain"], "days": parsed["days"] });
    let said = agent(&state, &caller, &account, op, asked).await;
    if reads {
        let mut detail = [("domain".to_owned(), parsed["domain"].clone())].into();
        let outcome = crate::audit_outcome(&said, &mut detail);
        let action = "mail.reports.read";
        account_audit(&state, &caller, &account, action, detail, outcome).await;
    }
    Ok(json_response(said?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to(mode: Mode) -> TlsChange {
        TlsChange {
            mode,
            max_age: None,
            mx: None,
        }
    }

    #[test]
    fn a_policy_that_was_published_is_taken_back_first() {
        assert_eq!(next_policy(None, to(Mode::None), 5), None);
        let on = next_policy(None, to(Mode::Testing), 5).unwrap();
        assert_eq!((on.mode, on.max_age, on.ends), (Mode::Testing, HOLD, None));
        let off = next_policy(Some(&on), to(Mode::None), 5).unwrap();
        assert_eq!(off.ends, Some(5 + u64::from(HOLD)));
        assert_eq!(
            next_policy(Some(&off), to(Mode::None), 6),
            Some(off.clone())
        );
        // A year that a day followed is still a year.
        let aged = |max_age| TlsChange {
            max_age: Some(max_age),
            ..to(Mode::Enforce)
        };
        let year = next_policy(None, aged(MAX_AGE), 5).unwrap();
        let day = next_policy(Some(&year), aged(set::MIN_HOLD), 10).unwrap();
        assert_eq!(
            next_policy(Some(&day), aged(set::MIN_HOLD), 20),
            Some(day.clone())
        );
        let gone = next_policy(Some(&day), to(Mode::None), 30).unwrap();
        assert_eq!(gone.ends, Some(10 + u64::from(MAX_AGE)));
        let later = off.ends.unwrap();
        assert_eq!(next_policy(Some(&off), to(Mode::None), later), None);
        // Switched on again it starts with the usual time, not with the short one of the end.
        let again = next_policy(Some(&off), to(Mode::Testing), 6).unwrap();
        assert_eq!((again.max_age, again.ends), (HOLD, None));
    }
}
