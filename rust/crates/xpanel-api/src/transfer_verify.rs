//! Checks of one moved account before it counts as moved: its files, databases, mailboxes and
//! zones are here as the source sent them, and its site answers here as it does at the source.
//! Each check is `passed`, `differs` (worth a look, does not stop the move), `failed` (stops a
//! live cutover) or `unverified` with the reason it could not run, never a guessed pass.

use axum::http::Method;
use serde_json::{Value, json};

use crate::AppState;
use crate::routes::CallerContext;

fn check(name: &str, state: &str, detail: String) -> Value {
    json!({ "name": name, "state": state, "detail": detail })
}

fn count(v: &Value) -> Option<usize> {
    v.as_array()
        .map(Vec::len)
        .or_else(|| v.as_u64().and_then(|n| usize::try_from(n).ok()))
}

/// Sites of one account compared after a move; the rest are left to the reader.
const MAX_PROBED_SITES: usize = 10;

/// The site check: the page here against the page at the source.
pub(crate) fn judge_web(domain: &str, here: &Value, there: &Value) -> Value {
    let status = |v: &Value| v["status"].as_u64();
    let Some(h) = status(here) else {
        return check(
            "web",
            "failed",
            format!("{domain} does not answer on this server"),
        );
    };
    if h >= 400 && h != 401 {
        return check(
            "web",
            "failed",
            format!("{domain} answers HTTP {h} on this server"),
        );
    }
    let Some(t) = status(there) else {
        return check(
            "web",
            "unverified",
            format!("{domain} answers HTTP {h} here; the source could not be reached to compare"),
        );
    };
    if h != t {
        return check(
            "web",
            "differs",
            format!("{domain} answers HTTP {h} here and HTTP {t} at the source"),
        );
    }
    if here["finalUrl"] != there["finalUrl"] {
        return check(
            "web",
            "differs",
            format!(
                "{domain} ends at {} here and at {} at the source",
                here["finalUrl"].as_str().unwrap_or("?"),
                there["finalUrl"].as_str().unwrap_or("?")
            ),
        );
    }
    if here["title"] != there["title"] {
        return check(
            "web",
            "differs",
            format!("{domain} answers HTTP {h} in both places with a different page title"),
        );
    }
    // A page made per request varies a little; one half or twice the size is another page.
    if let (Some(a), Some(b)) = (here["bytes"].as_u64(), there["bytes"].as_u64())
        && a.max(b) > 2 * a.min(b).max(1)
        && a.max(b) > 512
    {
        return check(
            "web",
            "differs",
            format!("{domain} sends {a} bytes here and {b} bytes at the source"),
        );
    }
    check(
        "web",
        "passed",
        format!("{domain} answers HTTP {h} with the same page in both places"),
    )
}

/// The record checks, against what the import created and the restore reported.
pub(crate) fn judge_records(
    imported: &Value,
    restored: &Value,
    databases_here: usize,
    mailboxes_here: usize,
    zones_here: usize,
    databases_mapped: usize,
) -> Vec<Value> {
    let mut out = Vec::new();
    out.push(if restored["home"]["compared"] == true {
        let bytes = restored["home"]["bytes"].as_u64().unwrap_or(0);
        check(
            "files",
            "passed",
            format!("the home matches the source archive ({bytes} bytes)"),
        )
    } else {
        check(
            "files",
            "unverified",
            "the home was not compared with the archive".to_owned(),
        )
    });
    let loaded = count(&restored["databases"]).unwrap_or(0);
    out.push(
        if loaded == databases_mapped && databases_here >= databases_mapped {
            check(
                "databases",
                "passed",
                format!("{loaded} of {databases_mapped} databases loaded"),
            )
        } else {
            check(
                "databases",
                "failed",
                format!(
                    "{loaded} of {databases_mapped} databases loaded; {databases_here} exist here"
                ),
            )
        },
    );
    let mailboxes = count(&imported["mailboxes"]).unwrap_or(0);
    out.push(if mailboxes_here >= mailboxes {
        check(
            "mail",
            "passed",
            format!("{mailboxes} mailboxes exist here"),
        )
    } else {
        check(
            "mail",
            "failed",
            format!("{mailboxes_here} of {mailboxes} mailboxes exist here"),
        )
    });
    let zones = count(&imported["zones"]).unwrap_or(0);
    out.push(if zones_here >= zones {
        check("dns", "passed", format!("{zones} zones served here"))
    } else {
        check(
            "dns",
            "failed",
            format!("{zones_here} of {zones} zones served here"),
        )
    });
    out
}

/// Runs every check of one account; `{ state, checks }` where `state` is the worst one.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn account(
    state: &AppState,
    caller: &CallerContext,
    account_id: &str,
    primary_domain: &str,
    source_host: &str,
    imported: &Value,
    restored: &Value,
    databases_mapped: usize,
) -> Value {
    let store = &state.store;
    let len = |r: xpanel_core::Result<usize>| r.unwrap_or(0);
    let mut checks = judge_records(
        imported,
        restored,
        len(store.list_databases(Some(account_id)).map(|d| d.len())),
        len(store.list_service_users(Some(account_id)).map(|u| u.len())),
        len(store.list_zones(Some(account_id)).map(|z| z.len())),
        databases_mapped,
    );
    // Each site of the account, the primary first, asked here and at the source server itself.
    let mut sites = vec![primary_domain.to_owned()];
    for d in store.list_domains(Some(account_id)).unwrap_or_default() {
        if !sites.contains(&d.name) && sites.len() < MAX_PROBED_SITES {
            sites.push(d.name);
        }
    }
    let probe = |domain: &str, via: &str| {
        state.forward_agent_json(
            Some(caller),
            Method::POST,
            "/transfers/site-probe",
            Some(json!({ "domain": domain, "via": via })),
        )
    };
    for site in &sites {
        checks.push(
            match (probe(site, "here").await, probe(site, source_host).await) {
                (Ok(here), Ok(there)) => judge_web(site, &here, &there),
                _ => check(
                    "web",
                    "unverified",
                    format!("{site} could not be probed from this server"),
                ),
            },
        );
    }
    let worst = ["failed", "unverified", "differs", "passed"]
        .into_iter()
        .find(|s| checks.iter().any(|c| c["state"] == *s))
        .unwrap_or("passed");
    json!({ "state": worst, "checks": checks, "checkedAt": crate::session::now_iso_utc() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_passes_only_when_it_answers_here_as_at_the_source() {
        let page = |s: u64, t: &str| json!({ "status": s, "title": t });
        let none = json!({ "status": null, "title": null });
        let state = |h: &Value, t: &Value| judge_web("a.test", h, t)["state"].clone();
        assert_eq!(state(&page(200, "Shop"), &page(200, "Shop")), "passed");
        assert_eq!(state(&page(401, ""), &page(401, "")), "passed");
        assert_eq!(state(&page(200, "Shop"), &page(200, "Old")), "differs");
        assert_eq!(state(&page(301, "Shop"), &page(200, "Shop")), "differs");
        assert_eq!(state(&page(200, "Shop"), &none), "unverified");
        assert_eq!(state(&page(500, "Error"), &page(200, "Shop")), "failed");
        assert_eq!(state(&page(404, ""), &page(404, "")), "failed");
        assert_eq!(state(&none, &page(200, "Shop")), "failed");
        let full = |s: u64, url: &str, bytes: u64| json!({ "status": s, "title": "Shop", "finalUrl": url, "bytes": bytes });
        let at = "https://a.test/";
        assert_eq!(
            state(&full(200, at, 9000), &full(200, at, 11000)),
            "passed",
            "a small change is the same page"
        );
        assert_eq!(
            state(&full(200, at, 900), &full(200, at, 12000)),
            "differs",
            "another size is another page"
        );
        assert_eq!(
            state(
                &full(200, at, 9000),
                &full(200, "https://a.test/login", 9000)
            ),
            "differs"
        );
    }

    #[test]
    fn records_pass_when_what_was_sent_is_here() {
        let imported = json!({ "mailboxes": 2, "zones": ["a.test"] });
        let restored =
            json!({ "home": { "bytes": 10, "compared": true }, "databases": [{ "name": "a_db" }] });
        let states = |c: Vec<Value>| {
            c.iter()
                .map(|c| c["state"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            states(judge_records(&imported, &restored, 1, 2, 1, 1)),
            ["passed"; 4]
        );
        assert_eq!(
            states(judge_records(
                &imported,
                &json!({ "home": { "compared": false }, "databases": [] }),
                0,
                1,
                0,
                1
            )),
            ["unverified", "failed", "failed", "failed"]
        );
    }
}
