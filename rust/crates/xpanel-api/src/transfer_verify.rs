//! Checks of one moved account before it counts as moved: its files, the tables and rows of its
//! databases, its mailboxes with their messages and its zones are here as the source sent them, and
//! its site answers here as it does at the source.
//! A live cutover needs complete, matching evidence from the initial and final copies.

use std::collections::{BTreeMap, BTreeSet};

use axum::http::Method;
use serde_json::{Value, json};
use xpanel_state::{DnsZoneState, StoredAccount};

use crate::AppState;
use crate::routes::CallerContext;

fn check(name: &str, state: &str, detail: String) -> Value {
    json!({ "name": name, "state": state, "detail": detail })
}

/// Limit the saved report, never the number of domains required to pass. Keep the
/// sequential probe budget of ten source/destination pairs at 15 seconds per read.
const WEB_DETAILS: usize = 10;
const WEB_BUDGET: std::time::Duration = std::time::Duration::from_secs(300);

fn report(mut checks: Vec<Value>, mut web: Vec<Value>, total: usize) -> Value {
    let probed = web.len();
    let passed = web.iter().filter(|c| c["state"] == "passed").count();
    if probed < total {
        checks.push(check(
            "web",
            "unverified",
            "the time limit expired before every domain was checked".to_owned(),
        ));
    }
    let states = ["failed", "unverified", "differs", "passed"];
    if web.len() > WEB_DETAILS {
        // Keep problems visible even when the first ten sites answered correctly.
        web.sort_by_key(|c| states.iter().position(|&s| c["state"] == s));
        web.truncate(WEB_DETAILS);
    }
    checks.extend(web);
    let worst = states
        .into_iter()
        .find(|s| checks.iter().any(|c| c["state"] == *s))
        .unwrap_or("unverified");
    json!({ "state": worst, "checks": checks, "checkedAt": crate::session::now_iso_utc(),
        "webCoverage": { "total": total, "probed": probed, "passed": passed } })
}

/// The site check: the page here against the page at the source.
pub(crate) fn judge_web(domain: &str, here: &Value, there: &Value) -> Value {
    let status = |v: &Value| v["status"].as_u64().filter(|n| (100..600).contains(n));
    let Some(h) = status(here) else {
        return check(
            "web",
            "failed",
            format!("{domain} does not answer on this server"),
        );
    };
    // A name that answers visitors with 403 or 404 at the source, such as one used only for
    // mail, is moved well when it does so here too. An error of the server never is.
    if h >= 500 || (h >= 400 && h != 401 && status(there) != Some(h)) {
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
    // The source refuses to list a folder without an index; this server shows its page for one.
    if (h, t) == (200, 403) && here["title"] == xpanel_os::web::DEFAULT_PAGE_TITLE {
        return check(
            "web",
            "passed",
            format!("{domain} has no page of its own in either place"),
        );
    }
    if h != t {
        return check(
            "web",
            "differs",
            format!("{domain} answers HTTP {h} here and HTTP {t} at the source"),
        );
    }
    if [here, there].iter().any(|page| {
        page["finalUrl"].as_str().is_none_or(str::is_empty)
            || page["bytes"].as_u64().is_none()
            || !page
                .get("title")
                .is_some_and(|t| t.is_null() || t.is_string())
    }) {
        return unknown("web");
    }
    if here["finalUrl"] != there["finalUrl"] {
        let bare = |page: &Value, scheme: &str| {
            page["finalUrl"]
                .as_str()?
                .strip_prefix(scheme)
                .map(str::to_owned)
        };
        let secure = bare(there, "https://");
        // Redirect locations can include private query parameters.
        let detail = if secure.is_some() && secure == bare(here, "http://") {
            format!(
                "{domain} opens over HTTP here and over HTTPS at the source; it goes to HTTPS here once it has a certificate"
            )
        } else {
            format!("{domain} ends at a different address here")
        };
        return check("web", "differs", detail);
    }
    // A refusal is the web server's own page, which each server words differently.
    if h >= 400 {
        return check(
            "web",
            "passed",
            format!("{domain} answers HTTP {h} in both places"),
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
    let page = if here["title"].is_null() {
        format!(
            "{domain} answers HTTP {h} in both places with a page of similar size that has no title"
        )
    } else {
        format!("{domain} answers HTTP {h} with the same page title in both places")
    };
    check("web", "passed", page)
}

#[derive(Default)]
struct Destination {
    databases: Option<BTreeSet<String>>,
    mailboxes: Option<BTreeSet<String>>,
    zones: Option<Vec<DnsZoneState>>,
    cron_jobs: Option<u64>,
    mail_rules: Option<u64>,
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn unknown(name: &str) -> Value {
    check(
        name,
        "unverified",
        format!("the {name} check has incomplete evidence"),
    )
}

/// Match the addresses and MX records that were in the source zone. The importer changes
/// the source's A address to the new account's address and preserves external destinations.
fn zones_match(
    zones: &[DnsZoneState],
    names: &[String],
    bundle: &Value,
    ipv4: &str,
) -> Option<bool> {
    let source = bundle["zones"].as_array()?;
    for name in names {
        let old = source.iter().find(|z| z["name"] == *name)?;
        let Some(new) = zones.iter().find(|z| z.name == *name) else {
            return Some(false);
        };
        for rec in old["records"].as_array()? {
            let kind = rec["type"].as_str()?;
            if !matches!(kind, "A" | "AAAA" | "MX") {
                continue;
            }
            let mut value = rec["content"].as_str()?;
            if kind == "A" && bundle["account"]["ipv4"] == value {
                value = ipv4;
            }
            if !new.records.iter().any(|r| {
                rec["name"] == r.name
                    && rec["type"] == json!(r.r#type)
                    && r.content == value
                    && (kind != "MX" || rec["priority"] == json!(r.priority))
            }) {
                return Some(false);
            }
        }
    }
    Some(true)
}

/// The rows the host counted after the load, one for each of `names`: a database against its dump,
/// a mailbox against the messages it holds. None when one is missing or was not counted; else the
/// rows that do not match.
fn counted<'a>(rows: &'a Value, names: &BTreeSet<String>) -> Option<Vec<&'a Value>> {
    let rows = rows.as_array()?;
    let mut short = Vec::new();
    for name in names {
        let row = rows.iter().find(|r| r["subject"] == **name)?;
        match row["state"].as_str()? {
            "passed" => {}
            "failed" => short.push(row),
            _ => return None,
        }
    }
    Some(short)
}

fn judge_records(
    imported: &Value,
    restored: &Value,
    bundle: &Value,
    ipv4: &str,
    here: &Destination,
    incremental: bool,
) -> Vec<Value> {
    let files = match (
        restored["home"]["compared"].as_bool(),
        restored["home"]["bytes"].as_u64(),
    ) {
        (Some(true), Some(bytes)) if bytes > 0 => check(
            "files",
            "passed",
            if incremental {
                format!("the changed files match the final archive ({bytes} bytes)")
            } else {
                format!("the home matches the source archive ({bytes} bytes)")
            },
        ),
        _ => unknown("files"),
    };
    let expected = serde_json::from_value::<BTreeSet<String>>(imported["databases"].clone()).ok();
    let loaded = restored["databases"].as_array().and_then(|dbs| {
        dbs.iter()
            .map(|db| db["name"].as_str().map(str::to_owned))
            .collect::<Option<BTreeSet<_>>>()
    });
    let databases = match (expected, loaded, &here.databases) {
        (Some(expected), Some(loaded), Some(saved)) => {
            if expected != loaded || expected != *saved {
                check(
                    "databases",
                    "failed",
                    "the restored database names do not match the import".to_owned(),
                )
            } else {
                match counted(&restored["databaseChecks"], &expected).as_deref() {
                    None => unknown("databases"),
                    Some([]) => {
                        let n = expected.len();
                        check(
                            "databases",
                            "passed",
                            format!("{n} databases hold the tables and rows of their dumps"),
                        )
                    }
                    Some([row, ..]) => check(
                        "databases",
                        "failed",
                        row["detail"].as_str().map_or_else(
                            || {
                                format!(
                                    "{} holds {} tables of {}",
                                    text(&row["subject"]),
                                    row["here"],
                                    row["source"]
                                )
                            },
                            |said| format!("{}: {said}", text(&row["subject"])),
                        ),
                    ),
                }
            }
        }
        _ => unknown("databases"),
    };
    let domains = imported["domains"].as_array();
    let expected = bundle["mailboxes"]
        .as_array()
        .zip(domains)
        .and_then(|(users, domains)| {
            let mut names = BTreeSet::new();
            for user in users {
                if user["services"]["email"].as_bool()? {
                    let address = user["login"].as_str()?;
                    let (_, domain) = address.split_once('@')?;
                    if domains.iter().any(|d| d == domain) {
                        names.insert(address.to_owned());
                    }
                }
            }
            Some(names)
        });
    let mail = match (expected, imported["mailboxes"].as_u64(), &here.mailboxes) {
        (Some(expected), Some(n), Some(saved)) => {
            if n != expected.len() as u64 || expected != *saved {
                check(
                    "mail",
                    "failed",
                    "the destination mailboxes do not match the import".to_owned(),
                )
            } else {
                match counted(&restored["mailboxChecks"], &expected).as_deref() {
                    None => unknown("mail"),
                    Some([]) => check(
                        "mail",
                        "passed",
                        format!("{n} mailboxes open here with every message"),
                    ),
                    Some([row, ..]) => check(
                        "mail",
                        "failed",
                        format!(
                            "{} shows {} messages of {}",
                            text(&row["subject"]),
                            row["here"],
                            row["source"]
                        ),
                    ),
                }
            }
        }
        _ => unknown("mail"),
    };
    let names = serde_json::from_value::<Vec<String>>(imported["zones"].clone()).ok();
    let dns = match names.zip(here.zones.as_ref()).and_then(|(names, zones)| {
        zones_match(zones, &names, bundle, ipv4).map(|ok| (ok, names.len()))
    }) {
        Some((true, total)) => check(
            "dns",
            "passed",
            format!("{total} imported zones match the expected address and mail records"),
        ),
        Some((false, _)) => check(
            "dns",
            "failed",
            "the destination DNS zones do not match the import".to_owned(),
        ),
        _ => unknown("dns"),
    };
    // The source's lists cannot have changed since the import: a changed source stops the move.
    let kept = |name, what, imported: &Value, here: Option<u64>| {
        let Some((wanted, here)) = imported.as_u64().zip(here) else {
            return unknown(name);
        };
        if here < wanted {
            let detail = format!("only {here} of {wanted} {what} of the source are here");
            return check(name, "failed", detail);
        }
        check(
            name,
            "passed",
            format!("{wanted} {what} of the source are here"),
        )
    };
    let cron = kept(
        "cron",
        "scheduled tasks",
        &imported["cronJobs"],
        here.cron_jobs,
    );
    let rules = kept(
        "mailRules",
        "mail rules",
        &imported["mailRules"],
        here.mail_rules,
    );
    vec![files, databases, mail, dns, cron, rules]
}

/// A live transfer suspends the source before the final sync. Compare both destination
/// reads against the same source pages, retained only for this account in this run.
#[derive(Default)]
pub(crate) struct SourcePages(BTreeMap<String, Value>);

impl SourcePages {
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn verify(
        &mut self,
        state: &AppState,
        caller: &CallerContext,
        account: &StoredAccount,
        imported: &Value,
        restored: &Value,
        bundle: &Value,
        source_host: Option<&str>,
    ) -> Value {
        let store = &state.store;
        let id = Some(account.id.as_str());
        let here = Destination {
            databases: store
                .list_databases(id)
                .and_then(|dbs| Ok((dbs, store.list_postgresql_databases(id)?)))
                .ok()
                .map(|(dbs, postgresql)| {
                    dbs.into_iter()
                        .chain(postgresql)
                        .filter(|db| db.trashed_at.is_none())
                        .map(|db| db.name)
                        .collect()
                }),
            mailboxes: store.list_service_users(id).ok().map(|users| {
                users
                    .into_iter()
                    .filter(|u| u.services.email)
                    .map(|u| u.login)
                    .collect()
            }),
            zones: store.list_zones(id).ok(),
            cron_jobs: store.list_cron_jobs(id).ok().map(|jobs| jobs.len() as u64),
            mail_rules: xpanel_state::account_mail::read_of(
                store.root(),
                std::slice::from_ref(&account.username),
            )
            .ok()
            .map(|mail| mail.map_or(0, |mut mail| mail.lists_mut().flatten().count() as u64)),
        };
        let mut checks = judge_records(
            imported,
            restored,
            bundle,
            &account.ipv4,
            &here,
            source_host.is_none(),
        );
        let mut sites = vec![account.primary_domain.clone()];
        let expected = serde_json::from_value::<BTreeSet<String>>(imported["domains"].clone()).ok();
        let actual = store
            .list_domains(id)
            .ok()
            .map(|domains| domains.into_iter().map(|d| d.name).collect::<BTreeSet<_>>());
        match expected.zip(actual) {
            Some((expected, actual))
                if expected == actual
                    && actual.contains(&account.primary_domain)
                    && actual.len() <= crate::transfer_sessions::MAX_DOMAINS =>
            {
                sites.extend(
                    actual
                        .into_iter()
                        .filter(|site| site != &account.primary_domain),
                );
            }
            Some(_) => {
                checks.push(check(
                    "web",
                    "failed",
                    "the destination domains do not match the import".to_owned(),
                ));
                sites.clear();
            }
            None => {
                checks.push(unknown("web"));
                sites.clear();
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
        let mut web = Vec::new();
        let _ = tokio::time::timeout(WEB_BUDGET, async {
            for site in &sites {
                if let Some(host) = source_host
                    && let Ok(page) = probe(site, host).await
                    // Bound retained redirect data, even for thousands of domains.
                    && page["finalUrl"].as_str().is_some_and(|url| url.len() <= 4096)
                {
                    self.0.insert(site.clone(), page);
                }
                web.push(match (probe(site, "here").await, self.0.get(site)) {
                    (Ok(page), Some(reference)) => judge_web(site, &page, reference),
                    _ => check(
                        "web",
                        "unverified",
                        format!("{site} could not be probed from this server"),
                    ),
                });
            }
        })
        .await;
        report(checks, web, sites.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_includes_late_failures_and_incomplete_sites_beyond_the_display_limit() {
        let mut web = vec![check("web", "passed", "matched".into()); WEB_DETAILS];
        let total = web.len() + 1;
        let partial = report(vec![], web.clone(), total);
        assert_eq!(partial["state"], "unverified");
        assert_eq!(
            partial["webCoverage"],
            json!({"total":11,"probed":10,"passed":10})
        );
        web.push(check("web", "failed", "last.example.test".into()));
        let failed = report(vec![], web.clone(), total);
        assert_eq!(failed["checks"][0]["detail"], "last.example.test");
        assert_eq!(failed["state"], "failed");
        assert_eq!(
            failed["webCoverage"],
            json!({"total":11,"probed":11,"passed":10})
        );
        web[WEB_DETAILS] = check("web", "passed", "matched".into());
        let complete = report(vec![], web, total);
        assert_eq!(complete["checks"].as_array().unwrap().len(), WEB_DETAILS);
        assert_eq!(complete["state"], "passed");
        assert_eq!(
            complete["webCoverage"],
            json!({"total":11,"probed":11,"passed":11})
        );
    }

    #[test]
    fn a_site_passes_only_when_it_answers_here_as_at_the_source() {
        let page = |s: u64, t: &str| json!({ "status": s, "title": t, "bytes": 1000, "finalUrl": "https://a.test/" });
        let none = json!({ "status": null, "title": null });
        let state = |h: &Value, t: &Value| judge_web("a.test", h, t)["state"].clone();
        assert_eq!(state(&page(200, "Shop"), &page(200, "Shop")), "passed");
        assert_eq!(
            state(
                &page(401, "Unauthorized"),
                &page(401, "Authorization Required")
            ),
            "passed"
        );
        assert_eq!(state(&page(200, "Shop"), &page(200, "Old")), "differs");
        assert_eq!(state(&page(301, "Shop"), &page(200, "Shop")), "differs");
        assert_eq!(state(&page(200, "Shop"), &none), "unverified");
        assert_eq!(
            state(&json!({"status":200}), &json!({"status":200})),
            "unverified"
        );
        assert_eq!(state(&page(500, "Error"), &page(200, "Shop")), "failed");
        assert_eq!(state(&page(500, "Error"), &page(500, "Error")), "failed");
        assert_eq!(state(&page(403, ""), &page(403, "")), "passed");
        let empty = page(200, "Default web site page");
        assert_eq!(state(&empty, &page(403, "")), "passed");
        assert_eq!(state(&empty, &page(200, "Shop")), "differs");
        assert_eq!(state(&page(200, "Shop"), &page(403, "")), "differs");
        assert_eq!(state(&page(403, ""), &page(200, "Shop")), "failed");
        assert_eq!(state(&page(404, ""), &none), "failed");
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
        let row = judge_web(
            "a.test",
            &full(200, "http://a.test/", 9000),
            &full(200, at, 9000),
        );
        assert_eq!(row["state"], "differs");
        assert!(row["detail"].as_str().unwrap().contains("a certificate"));
    }

    #[test]
    fn records_need_matching_names_and_readable_destination_evidence() {
        let imported = json!({"domains":["example.test"],"databases":["account_shop"],"mailboxes":1,"zones":["example.test"],"cronJobs":2,"mailRules":3});
        let restored = json!({"home":{"bytes":10,"compared":true},"databases":[{"name":"account_shop"}],
            "databaseChecks":[{"kind":"database","subject":"account_shop","state":"passed","source":2,"here":2}],
            "mailboxChecks":[{"kind":"mailbox","subject":"help@example.test","state":"passed","source":3,"here":3}]});
        let bundle = json!({"account":{"ipv4":"192.0.2.1"},"mailboxes":[
            {"login":"help@example.test","services":{"email":true}},
            {"login":"files@example.test","services":{"email":false}},
            {"login":"help@dropped.test","services":{"email":true}}
        ],"zones":[{"name":"example.test","records":[
            {"name":"@","type":"A","content":"192.0.2.1"},
            {"name":"@","type":"MX","content":"mail.example.test.","priority":10},
            {"name":"@","type":"AAAA","content":"2001:db8::1"}
        ]}]});
        let zone: DnsZoneState = serde_json::from_value(json!({
            "name":"example.test","id":"z","serial":1,"records":[
                {"id":"a","name":"@","type":"A","ttl":300,"content":"192.0.2.2"},
                {"id":"m","name":"@","type":"MX","ttl":300,"content":"mail.example.test.","priority":10},
                {"id":"v","name":"@","type":"AAAA","ttl":300,"content":"2001:db8::1"}
            ]
        })).unwrap();
        let mut here = Destination {
            databases: Some(["account_shop".to_owned()].into()),
            mailboxes: Some(["help@example.test".to_owned()].into()),
            zones: Some(vec![zone]),
            cron_jobs: Some(2),
            mail_rules: Some(4),
        };
        let states = |here: &Destination, restored: &Value| {
            judge_records(&imported, restored, &bundle, "192.0.2.2", here, true)
                .into_iter()
                .map(|c| c["state"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(states(&here, &restored), ["passed"; 6]);
        assert_eq!(
            states(&Destination::default(), &json!({})),
            ["unverified"; 6]
        );
        // A task or a rule that did not arrive is named; one made here since is no fault.
        (here.cron_jobs, here.mail_rules) = (Some(1), Some(0));
        assert_eq!(states(&here, &restored)[4..], ["failed"; 2]);
        let rows = judge_records(&imported, &restored, &bundle, "192.0.2.2", &here, true);
        assert_eq!(
            rows[4]["detail"],
            "only 1 of 2 scheduled tasks of the source are here"
        );
        (here.cron_jobs, here.mail_rules) = (Some(2), Some(3));
        let judged = |restored: &Value| {
            let rows = judge_records(&imported, restored, &bundle, "192.0.2.2", &here, true);
            [1, 2].map(|i| {
                let text = |key: &str| rows[i][key].as_str().unwrap().to_owned();
                (text("state"), text("detail"))
            })
        };
        // The right names with a table, rows or messages missing are no moved account.
        let mut short = restored.clone();
        short["databaseChecks"][0]["state"] = json!("failed");
        short["databaseChecks"][0]["here"] = json!(1);
        short["mailboxChecks"][0]["state"] = json!("failed");
        short["mailboxChecks"][0]["here"] = json!(0);
        assert_eq!(
            judged(&short),
            [
                ("failed", "account_shop holds 1 tables of 2"),
                ("failed", "help@example.test shows 0 messages of 3")
            ]
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
        );
        short["databaseChecks"][0]["detail"] = json!("orders holds 4 rows of 5");
        assert_eq!(
            judged(&short)[0].1,
            "account_shop: orders holds 4 rows of 5"
        );
        // Names alone, as before anything was counted, prove nothing.
        let named =
            json!({"home":{"bytes":10,"compared":true},"databases":[{"name":"account_shop"}]});
        assert_eq!(judged(&named).map(|(state, _)| state), ["unverified"; 2]);
        here.databases = Some(["wrong_name".to_owned()].into());
        here.mailboxes = Some(["files@example.test".to_owned()].into());
        here.zones.as_mut().unwrap()[0].records[1].priority = Some(20);
        assert_eq!(
            states(&here, &restored),
            ["passed", "failed", "failed", "failed", "passed", "passed"]
        );
        let empty = judge_records(
            &json!({"databases":[],"mailboxes":0,"zones":[],"domains":[]}),
            &json!({"databases":[]}),
            &json!({"mailboxes":[],"zones":[]}),
            "",
            &Destination::default(),
            false,
        );
        assert!(empty.iter().all(|c| c["state"] == "unverified"));
    }
}
