//! What a move leaves for a person: for each imported account, what was counted at the source and
//! here, and every item that did not arrive as it was. The page makes the downloadable report of it.

use std::collections::BTreeSet;

use axum::http::Method;
use futures::{StreamExt, stream};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, XpanelError};
use xpanel_state::StateStore;

use crate::AppState;
use crate::routes::CallerContext;

/// Notices of files, databases or mail that did not arrive. Everything else is a setting or a
/// service a person can set up again.
const MISSING: &[&str] = &[
    "home-missing",
    "database-skipped",
    "postgresql-unsupported",
    "mailbox-skipped",
    "not-in-backup",
    "hardlink-skipped",
    "unsupported-type",
    "control-chars",
];

/// How long the sites of one account may take together.
const SITES_BUDGET: std::time::Duration = std::time::Duration::from_secs(600);

/// How many sites are open at one time, each here and at the source together.
const SITES_AT_ONCE: usize = 4;

/// The addresses the source answers this account's sites at: the account's own when it is public,
/// then the host the archive came from. An uploaded archive has none to ask.
pub(super) fn source_addresses(rec: &Value) -> Vec<String> {
    let host = rec["ssh"]["host"].as_str();
    let Some(host) = host.or(rec["account"]["host"].as_str()) else {
        return Vec::new();
    };
    let own = rec["plan"]["account"]["sourceIps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|ip| ip.as_str()?.parse::<std::net::Ipv4Addr>().ok())
        .find(|ip| !ip.is_private() && !ip.is_loopback() && !ip.is_link_local());
    let own = own.map(|ip| ip.to_string()).filter(|ip| ip != host);
    own.into_iter().chain([host.to_owned()]).collect()
}

/// Opens each site of the account here and at the source, and compares the two pages.
pub(super) async fn sites(state: &AppState, caller: &CallerContext, rec: &Value) -> Vec<Value> {
    if rec["plan"]["account"]["suspended"] == true {
        return Vec::new();
    }
    let source = source_addresses(rec);
    let probe = |domain: &str, via: &str| {
        state.forward_agent_json(
            Some(caller),
            Method::POST,
            "/transfers/site-probe",
            Some(json!({ "domain": domain, "via": via })),
        )
    };
    let started = tokio::time::Instant::now();
    let names: Vec<String> = rec["plan"]["domains"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["suspended"] != true && d["withoutSite"] != true)
        .filter_map(|d| d["name"].as_str())
        .filter(|name| !name.starts_with('*'))
        .map(str::to_owned)
        .collect();
    let (probe, source) = (&probe, source.as_slice());
    stream::iter(names)
        .map(|domain| async move {
            let (state, detail) = if started.elapsed() > SITES_BUDGET {
                (
                    "unverified".to_owned(),
                    "not opened: the account has too many sites to open in one import".to_owned(),
                )
            } else {
                let there = async {
                    for host in source {
                        let page = probe(&domain, host).await.unwrap_or(Value::Null);
                        if !page["status"].is_null() {
                            return page;
                        }
                    }
                    Value::Null
                };
                let (there, here) = tokio::join!(there, probe(&domain, "here"));
                match here {
                    Ok(here) => {
                        let row = crate::transfer_verify::judge_web(&domain, &here, &there);
                        (
                            row["state"].as_str().unwrap_or("unverified").to_owned(),
                            row["detail"].as_str().unwrap_or_default().to_owned(),
                        )
                    }
                    Err(_) => (
                        "unverified".to_owned(),
                        format!("{domain} could not be probed from this server"),
                    ),
                }
            };
            json!({ "kind": "site", "subject": domain, "state": state, "detail": detail })
        })
        .buffered(SITES_AT_ONCE)
        .collect()
        .await
}

/// A mapping note is `<code>: <text>`.
fn split_note(note: &str) -> (&str, &str) {
    note.split_once(": ")
        .filter(|(code, _)| {
            !code.is_empty()
                && code
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        .unwrap_or(("", note))
}

fn missing(notice: &Value) -> bool {
    notice["code"]
        .as_str()
        .is_some_and(|c| MISSING.contains(&c))
}

/// Marks the notices of data that does not come, for the review and for the report.
pub(super) fn name_missing<'a>(notices: impl Iterator<Item = &'a mut Value>) {
    for notice in notices.filter(|n| missing(n)) {
        notice["missing"] = json!(true);
    }
}

/// The notices of the archive's review, then the mapping rows that are not here or changed form.
/// A change named in both is listed once.
fn notices(rec: &Value) -> Vec<Value> {
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let mut out: Vec<Value> = list(&rec["unmapped"])
        .iter()
        .map(|n| {
            let mut row = json!({ "code": n["code"], "message": n["message"], "path": n["path"] });
            if n["snippet"].is_string() {
                row["snippet"] = n["snippet"].clone();
            }
            row
        })
        .collect();
    let mut seen: BTreeSet<(String, String, String)> = BTreeSet::new();
    for row in list(&rec["result"]["mapping"]) {
        if row["state"] == "same" {
            continue;
        }
        let (code, text) = split_note(row["note"].as_str().unwrap_or_default());
        let subject = row["subject"].as_str().unwrap_or_default();
        if seen.insert((code.to_owned(), text.to_owned(), subject.to_owned())) {
            out.push(json!({ "code": code, "message": text, "path": subject }));
        }
    }
    name_missing(out.iter_mut());
    out
}

/// The account's applications, each with what ran it at the source and here.
fn applications(rec: &Value) -> Vec<Value> {
    let rows = rec["result"]["mapping"].as_array().into_iter().flatten();
    rows.filter(|row| row["kind"] == "app")
        .map(|row| {
            json!({
                "site": row["subject"], "source": row["source"], "here": row["xpanel"],
                "state": row["state"],
            })
        })
        .collect()
}

/// What the last run of an import checked: its last sync, else the import itself.
pub(super) fn checks(rec: &Value) -> &[Value] {
    let of = |run: &'static str| rec[run]["checks"].as_array();
    of("lastSync").or(of("result")).map_or(&[], Vec::as_slice)
}

/// How many files, databases, mailboxes and sites did not arrive as they should.
pub(super) fn failed(rec: &Value) -> usize {
    let left = rec["unmapped"].as_array().into_iter().flatten();
    left.filter(|n| missing(n)).count()
        + checks(rec)
            .iter()
            .filter(|row| row["state"] == "failed")
            .count()
}

/// Whether all of an archive is here: nothing of it was left out, and the last run read its files,
/// databases and mail back whole. How a site answers says nothing of the archive.
pub(super) fn arrived(rec: &Value) -> bool {
    let left_out = rec["unmapped"]
        .as_array()
        .into_iter()
        .flatten()
        .any(missing);
    let mut read = checks(rec).iter().filter(|row| row["kind"] != "site");
    !left_out
        && checks(rec).iter().any(|row| row["kind"] == "files")
        && read.all(|row| matches!(row["state"].as_str(), Some("passed" | "differs")))
}

/// One record, or every one that ran: newest first.
pub(crate) fn report(store: &StateStore, params: &Value) -> xpanel_core::Result<Value> {
    let id = params["id"].as_str();
    let rows: Vec<Value> = super::read_all(store)?
        .iter()
        .rev()
        .filter(|r| {
            id.map_or_else(
                || {
                    r["origin"] != super::inplace::ORIGIN
                        && matches!(r["state"].as_str(), Some("imported" | "syncing" | "failed"))
                },
                |id| r["id"] == id,
            )
        })
        .map(|r| {
            json!({
                "id": r["id"],
                "filename": r["filename"],
                "username": r["targetUsername"].as_str().or(r["plan"]["account"]["username"].as_str()),
                "state": r["state"],
                "error": r["syncError"].as_str().or(r["error"].as_str()),
                "updatedAt": r["updatedAt"],
                "checks": checks(r),
                "notices": notices(r),
                "services": r["plan"]["services"],
                "applications": applications(r),
                "mailboxes": r["plan"]["mailboxes"].as_array().map_or(0, Vec::len),
            })
        })
        .collect();
    if id.is_some() && rows.is_empty() {
        return Err(XpanelError::new(
            ErrorCode::NotFound,
            "cPanel import not found",
        ));
    }
    Ok(json!({ "imports": rows }))
}

/// Whether an account of `report` has a mailbox: only then does it matter that mail programs
/// outside cannot send.
pub(crate) fn has_mailboxes(report: &Value) -> bool {
    let mut imports = report["imports"].as_array().into_iter().flatten();
    imports.any(|i| i["mailboxes"].as_u64() > Some(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_is_compared_at_its_own_address_and_an_upload_has_none() {
        let rec = |ips: Value, ssh: Value| json!({ "ssh": ssh, "plan": { "account": { "sourceIps": ips } } });
        let ssh = json!({ "host": "old.example.com" });
        let own = ["203.0.113.9", "old.example.com"];
        assert_eq!(
            source_addresses(&rec(json!(["203.0.113.9"]), ssh.clone())),
            own
        );
        // Behind an address mapping the first address is the private one.
        assert_eq!(
            source_addresses(&rec(json!(["10.0.0.5", "203.0.113.9"]), ssh.clone())),
            own
        );
        assert_eq!(
            source_addresses(&rec(json!(["10.0.0.5"]), ssh)),
            ["old.example.com"]
        );
        let ssh = json!({ "host": "203.0.113.9" });
        assert_eq!(
            source_addresses(&rec(json!(["203.0.113.9"]), ssh)),
            ["203.0.113.9"]
        );
        assert!(source_addresses(&rec(json!(["203.0.113.9"]), Value::Null)).is_empty());
    }

    #[test]
    fn a_report_names_what_is_not_here_once_and_leaves_out_what_arrived_as_it_was() {
        let rec = json!({
            "unmapped": [
                { "tag": "skipped", "code": "database-skipped", "message": "a_old: no dump" },
                { "tag": "skipped", "code": "duplicate-entry", "message": "twice", "path": "a/homedir/x" },
                { "tag": "partial", "code": "no-limits", "message": "run:", "snippet": "xwhmapi x" },
            ],
            "result": { "mapping": [
                { "subject": "a@a.test", "state": "same" },
                { "subject": "a_shop", "state": "converted", "note": "grant-converted: ALL" },
                { "subject": "a_shop", "state": "converted", "note": "grant-converted: ALL" },
                { "subject": "Ruby app", "state": "not-carried", "note": "app-not-carried: set it up again" },
                { "subject": "old", "state": "not-carried", "note": "a note: without a code" },
            ] },
        });
        assert_eq!(
            notices(&rec),
            vec![
                json!({ "code": "database-skipped", "message": "a_old: no dump", "path": null, "missing": true }),
                json!({ "code": "duplicate-entry", "message": "twice", "path": "a/homedir/x" }),
                json!({ "code": "no-limits", "message": "run:", "path": null, "snippet": "xwhmapi x" }),
                json!({ "code": "grant-converted", "message": "ALL", "path": "a_shop" }),
                json!({ "code": "app-not-carried", "message": "set it up again", "path": "Ruby app" }),
                json!({ "code": "", "message": "a note: without a code", "path": "old" }),
            ]
        );
    }

    #[test]
    fn a_report_speaks_of_mail_programs_only_when_an_account_in_it_has_a_mailbox() {
        let of = |counts: &[u64]| {
            let imports: Vec<Value> = (counts.iter()).map(|n| json!({ "mailboxes": n })).collect();
            has_mailboxes(&json!({ "imports": imports }))
        };
        assert!(!of(&[]));
        assert!(!of(&[0, 0]));
        assert!(of(&[0, 2]));
    }
}
