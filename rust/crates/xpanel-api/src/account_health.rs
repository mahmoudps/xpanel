//! Account health (`GET /api/accounts/health`): one bounded batch of saved accounts, each with
//! the checks saved state answers (status, plan, certificates, DNS zones) graded here and the
//! host checks (disk, system user, home, mailboxes, PHP) the agent reads for the same batch.
//! Without a `username` filter the report holds the first batch and names the remaining
//! accounts in `pending`, which the page asks for in further batches. A check nobody could read
//! is `unavailable`, never `ok`.

use std::collections::{BTreeSet, HashSet};

use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::{AccountStatus, DomainKind, ErrorCode, XpanelError};
use xpanel_state::{AccountFilter, StateStore, StoredAccount, StoredCertificate};

/// Accounts per report; the agent reads at most this many per request.
pub const BATCH: usize = 50;
/// Names listed in `pending`; more accounts set `truncated`.
const MAX_PENDING: usize = 5000;
const MAX_ITEMS: usize = 25;
/// A saved certificate closer than this to notAfter has missed its renewal.
const CERTIFICATE_EXPIRY_DAYS: i64 = 14;
/// The checks the agent answers, in the page's order among the others.
const HOST_CHECKS: [&str; 6] = [
    "disk",
    "system-user",
    "home",
    "mailboxes",
    "php",
    "services",
];

fn check(id: &str, state: &str, reason: &str, evidence: &str) -> Value {
    json!({ "id": id, "state": state, "reason": reason, "evidence": evidence })
}

fn item(name: &str, state: &str, reason: &str, evidence: &str) -> Value {
    json!({ "name": name, "state": state, "reason": reason, "evidence": evidence })
}

fn rank(v: &Value) -> u8 {
    match v["state"].as_str() {
        Some("problem") => 0,
        Some("unavailable") => 1,
        _ => 2,
    }
}

/// The worst item decides the check; reasons are `<id>_ok`, `<id>_problem` or `<id>_unread`.
fn listed(id: &str, mut items: Vec<Value>, evidence: &str) -> Value {
    items.sort_by(|a, b| {
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a["name"].as_str().cmp(&b["name"].as_str()))
    });
    let state = items
        .first()
        .and_then(|i| i["state"].as_str())
        .unwrap_or("ok")
        .to_owned();
    let word = if state == "unavailable" {
        "unread"
    } else {
        &state
    };
    let omitted = items.len().saturating_sub(MAX_ITEMS);
    items.truncate(MAX_ITEMS);
    let mut c = check(id, &state, &format!("{id}_{word}"), evidence);
    c["items"] = Value::Array(items);
    c["omitted"] = json!(omitted);
    c
}

/// The distinct `username` values of the query, or `None` for the whole list; any other key is
/// refused.
pub fn requested_usernames(query: &str) -> Result<Option<Vec<String>>, XpanelError> {
    let mut names = BTreeSet::new();
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        if k != "username" {
            return Err(XpanelError::new(
                ErrorCode::Validation,
                "the only query parameter is username",
            ));
        }
        names.insert(v.into_owned());
    }
    if names.is_empty() {
        return Ok(None);
    }
    if names.len() > BATCH {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            format!("name 1 to {BATCH} accounts"),
        ));
    }
    Ok(Some(names.into_iter().collect()))
}

fn status_check(a: &StoredAccount) -> Value {
    match a.status {
        AccountStatus::Active => check("status", "ok", "active", "status=active"),
        AccountStatus::Suspended => check(
            "status",
            "problem",
            "suspended",
            &format!(
                "status=suspended since={}",
                a.suspended_at.as_deref().unwrap_or("-")
            ),
        ),
        AccountStatus::Terminating => {
            check("status", "problem", "terminating", "status=terminating")
        }
    }
}

fn plan_check(store: &StateStore, a: &StoredAccount) -> xpanel_core::Result<Value> {
    let Some(plan) = store.get_plan(&a.plan_id)? else {
        return Ok(check(
            "plan",
            "problem",
            "plan_missing",
            &format!("planId={} is not saved", a.plan_id),
        ));
    };
    Ok(
        if store.get_feature_list(&plan.feature_list_id)?.is_none() {
            check(
                "plan",
                "problem",
                "feature_list_missing",
                &format!(
                    "plan={}; featureListId={} is not saved",
                    plan.name, plan.feature_list_id
                ),
            )
        } else {
            check("plan", "ok", "plan_ok", &format!("plan={}", plan.name))
        },
    )
}

fn certificate_item(c: &StoredCertificate, now: OffsetDateTime) -> Value {
    let name = c.names.first().map_or("-", String::as_str);
    let evidence = format!("notAfter={} autoRenew={}", c.not_after, c.auto_renew);
    let Ok(not_after) = OffsetDateTime::parse(&c.not_after, &Rfc3339) else {
        return item(name, "unavailable", "cert_unread", &evidence);
    };
    let left = not_after - now;
    if left.is_negative() || left.is_zero() {
        item(name, "problem", "cert_expired", &evidence)
    } else if left.whole_days() < CERTIFICATE_EXPIRY_DAYS {
        item(name, "problem", "cert_expiring", &evidence)
    } else {
        item(name, "ok", "cert_valid", &evidence)
    }
}

fn certificates_check(
    certs: &[StoredCertificate],
    domains: &[xpanel_state::Domain],
    now: OffsetDateTime,
) -> Value {
    let mut items: Vec<Value> = certs.iter().map(|c| certificate_item(c, now)).collect();
    let saved: HashSet<&str> = certs.iter().map(|c| c.id.as_str()).collect();
    items.extend(
        domains
            .iter()
            .filter(|d| {
                d.certificate_id
                    .as_deref()
                    .is_some_and(|id| !saved.contains(id))
            })
            .map(|d| {
                item(
                    &d.name,
                    "problem",
                    "certificate_missing",
                    "the domain names a certificate that is not saved",
                )
            }),
    );
    if items.is_empty() {
        return check(
            "certificates",
            "ok",
            "certificates_none",
            "0 saved certificates",
        );
    }
    let evidence = format!("{} saved certificates", certs.len());
    listed("certificates", items, &evidence)
}

/// Every domain a visitor resolves on its own name has a saved zone; subdomains live in their
/// parent's zone.
fn dns_check(domains: &[xpanel_state::Domain], zones: &HashSet<String>) -> Value {
    let items: Vec<Value> = domains
        .iter()
        .filter(|d| d.kind != DomainKind::Subdomain)
        .map(|d| {
            if zones.contains(&d.name) {
                item(&d.name, "ok", "zone_saved", "")
            } else {
                item(&d.name, "problem", "zone_missing", "no saved zone")
            }
        })
        .collect();
    if items.is_empty() {
        return check("dns", "ok", "dns_none", "0 domains with their own zone");
    }
    let evidence = format!("{} domains with their own zone", items.len());
    listed("dns", items, &evidence)
}

fn host_unread(id: &str) -> Value {
    check(
        id,
        "unavailable",
        "host_unread",
        "the host agent did not answer",
    )
}

/// The saved-state part of the report: the batch's rows (host checks not read yet), `pending`
/// and `truncated`. `reseller_id` keeps a reseller to the accounts it owns.
pub fn state_report(
    store: &StateStore,
    reseller_id: Option<&str>,
    usernames: Option<&[String]>,
    now: OffsetDateTime,
) -> xpanel_core::Result<Value> {
    let filter = reseller_id.map(|rid| AccountFilter {
        owner_id: Some(Some(rid.to_owned())),
        ..Default::default()
    });
    let mut accounts = store.list_stored_accounts(filter.as_ref())?;
    accounts.sort_by(|a, b| a.username.cmp(&b.username));
    if let Some(names) = usernames {
        accounts.retain(|a| names.contains(&a.username));
    }
    let rest: Vec<String> = accounts
        .iter()
        .skip(BATCH)
        .map(|a| a.username.clone())
        .collect();
    accounts.truncate(BATCH);
    let truncated = rest.len() > MAX_PENDING;
    let pending: Vec<String> = rest.into_iter().take(MAX_PENDING).collect();
    let zones: HashSet<String> = store
        .list_zones(None)?
        .into_iter()
        .map(|z| z.name)
        .collect();
    let mut rows = Vec::with_capacity(accounts.len());
    for a in &accounts {
        let domains = store.list_domains(Some(&a.id))?;
        let certs = store.list_certificates(Some(&a.id))?;
        rows.push(json!({
            "username": a.username,
            "primaryDomain": a.primary_domain,
            "status": a.status,
            "checks": [
                status_check(a),
                plan_check(store, a)?,
                host_unread("disk"),
                host_unread("system-user"),
                host_unread("home"),
                host_unread("mailboxes"),
                certificates_check(&certs, &domains, now),
                dns_check(&domains, &zones),
                host_unread("php"),
                host_unread("services"),
            ],
        }));
    }
    Ok(json!({ "accounts": rows, "pending": pending, "truncated": truncated }))
}

/// The batch's usernames, for the agent.
pub fn batch_usernames(report: &Value) -> Vec<Value> {
    report["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| r["username"].clone())
        .collect()
}

/// Puts the agent's host checks (`None` when it did not answer) into the rows, then counts each
/// row's problems and unverified checks.
pub fn complete(report: &mut Value, host: Option<&Value>, observed_at: String) {
    let host_rows = host.and_then(|h| h["accounts"].as_array());
    report["host"] = json!(if host.is_some() {
        "read"
    } else {
        "unavailable"
    });
    report["observedAt"] = json!(observed_at);
    let Some(rows) = report["accounts"].as_array_mut() else {
        return;
    };
    for row in rows {
        let answered = host_rows.and_then(|h| h.iter().find(|r| r["username"] == row["username"]));
        let Some(checks) = row["checks"].as_array_mut() else {
            continue;
        };
        for c in checks.iter_mut() {
            let Some(id) = c["id"].as_str().filter(|id| HOST_CHECKS.contains(id)) else {
                continue;
            };
            let read = answered
                .and_then(|r| r["checks"].as_array())
                .and_then(|hc| hc.iter().find(|h| h["id"] == id));
            if let Some(read) = read {
                *c = read.clone();
            }
        }
        let count = |s: &str| checks.iter().filter(|c| c["state"] == s).count();
        let (problems, unavailable) = (count("problem"), count("unavailable"));
        row["problems"] = json!(problems);
        row["unavailable"] = json!(unavailable);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_certificate_past_its_end_is_reported_expired() {
        let now = OffsetDateTime::parse("2026-12-23T00:00:00Z", &Rfc3339).unwrap();
        for (end, state, reason) in [
            ("2025-12-01T00:00:00.000Z", "problem", "cert_expired"),
            ("2026-12-23T00:00:00.000Z", "problem", "cert_expired"),
            ("2027-06-01T00:00:00.000Z", "ok", "cert_valid"),
        ] {
            let cert: StoredCertificate = serde_json::from_value(json!({
                "id": "c1", "accountId": "a1", "names": ["blog.example.test"], "source": "upload",
                "notAfter": end, "autoRenew": false, "certPath": "/x", "keyPath": "/y",
            }))
            .unwrap();
            let row = certificate_item(&cert, now);
            assert_eq!(
                (row["state"].as_str(), row["reason"].as_str()),
                (Some(state), Some(reason))
            );
        }
    }

    #[test]
    fn usernames_are_distinct_and_bounded() {
        assert_eq!(requested_usernames("").unwrap(), None);
        assert_eq!(
            requested_usernames("username=b&username=a&username=b").unwrap(),
            Some(vec!["a".to_owned(), "b".to_owned()])
        );
        let many: Vec<String> = (0..=BATCH).map(|i| format!("username=u{i}")).collect();
        assert!(requested_usernames(&many.join("&")).is_err());
        assert!(requested_usernames("username=a&limit=1").is_err());
    }

    #[test]
    fn host_checks_replace_their_placeholders_and_rows_are_counted() {
        let mut report = json!({ "accounts": [{
            "username": "alice",
            "checks": [check("status", "ok", "active", ""), host_unread("disk"), host_unread("home")],
        }]});
        let host = json!({ "accounts": [{
            "username": "alice",
            "checks": [check("disk", "problem", "over_quota", ""), check("status", "ok", "x", "")],
        }]});
        complete(&mut report, Some(&host), "t".into());
        let row = &report["accounts"][0];
        assert_eq!(report["host"], "read");
        assert_eq!(row["checks"][0]["reason"], "active");
        assert_eq!(row["checks"][1]["reason"], "over_quota");
        assert_eq!(row["checks"][2]["reason"], "host_unread");
        assert_eq!(
            (row["problems"].as_u64(), row["unavailable"].as_u64()),
            (Some(1), Some(1))
        );

        complete(&mut report, None, "t".into());
        assert_eq!(report["host"], "unavailable");
    }
}
