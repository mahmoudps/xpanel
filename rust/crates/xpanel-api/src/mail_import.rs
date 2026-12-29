//! Address Importer: mailboxes and forwarders of one hosting account from a CSV table. Each row
//! reports its own outcome with a stable code. A preview (`dryRun`) runs every check against the
//! saved state and changes nothing; an import saves the accepted rows, then one host apply follows.
//! Passwords stay in the route: only their hashes reach the store dispatch, so no password is
//! logged, audited or echoed.

use std::collections::BTreeSet;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Limit, Result, XpanelError};
use xpanel_os::mail_routing::check_change;
use xpanel_os::validate::{normalize_email, normalize_hosted_email};
use xpanel_state::{
    MailRoutingState, MutationOptions, NewServiceUser, ServiceUserServices, StateStore, now_iso_utc,
};

use crate::mail_routing::{context, records};

pub(crate) const ROWS_MAX: usize = 5000;
const COLUMN_MAX: usize = 1024;
const PASSWORD_MIN: usize = 8;
const QUOTA_DEFAULT_MB: u64 = 1024;

fn invalid(msg: &str) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, msg)
}

/// One row after the checks that need no saved state. The password never leaves the route.
pub(crate) enum Planned {
    Mailbox {
        row: usize,
        address: String,
        password: String,
        quota_mb: u64,
    },
    Forwarder {
        row: usize,
        source: String,
        destination: String,
    },
    Refused {
        row: usize,
        code: &'static str,
        error: &'static str,
    },
}

impl Planned {
    /// The row as the store dispatch reads it, with `password_hash` in place of the password.
    pub(crate) fn to_value(&self, password_hash: Option<&str>) -> Value {
        match self {
            Planned::Mailbox {
                row,
                address,
                quota_mb,
                ..
            } => {
                json!({ "row": row, "kind": "mailbox", "address": address, "quotaMb": quota_mb, "passwordHash": password_hash })
            }
            Planned::Forwarder {
                row,
                source,
                destination,
            } => {
                json!({ "row": row, "kind": "forwarder", "address": source, "destination": destination })
            }
            Planned::Refused { row, code, error } => {
                json!({ "row": row, "kind": "refused", "code": code, "error": error })
            }
        }
    }
}

/// Reads `csv` (comma lines, `#` comments, an optional header) or `rows` (a mapped table with a
/// chosen `kind`) and classifies every row. `kind` is `mailboxes`, `forwarders` or `auto`.
pub(crate) fn plan(body: &serde_json::Map<String, Value>) -> Result<Vec<Planned>> {
    if let Some(k) = body
        .keys()
        .find(|k| !["csv", "rows", "kind", "accountId", "dryRun"].contains(&k.as_str()))
    {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            format!("unknown field {k}"),
        ));
    }
    let kind = match body.get("kind") {
        None => "auto",
        Some(Value::String(k)) if ["mailboxes", "forwarders", "auto"].contains(&k.as_str()) => {
            k.as_str()
        }
        Some(_) => return Err(invalid("kind must be mailboxes, forwarders or auto")),
    };
    let table: Vec<(usize, Vec<String>)> = match (body.get("rows"), body.get("csv")) {
        (Some(rows), None) if kind != "auto" => {
            let rows = rows
                .as_array()
                .filter(|r| r.len() <= ROWS_MAX)
                .ok_or_else(|| invalid("rows must be a table of at most 5000 rows"))?;
            let mut out = Vec::with_capacity(rows.len());
            for (i, r) in rows.iter().enumerate() {
                let cols: Option<Vec<String>> = r
                    .as_array()
                    .filter(|c| (1..=3).contains(&c.len()))
                    .and_then(|c| {
                        c.iter()
                            .map(|v| {
                                v.as_str()
                                    .filter(|s| s.len() <= COLUMN_MAX)
                                    .map(|s| s.trim().to_owned())
                            })
                            .collect()
                    });
                out.push((
                    i + 1,
                    cols.ok_or_else(|| invalid("each row holds 1-3 text columns"))?,
                ));
            }
            out
        }
        (None, Some(Value::String(csv))) => {
            let lines: Vec<&str> = csv
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .collect();
            if lines.len() > ROWS_MAX + 1 {
                return Err(invalid("csv holds at most 5000 rows"));
            }
            lines
                .into_iter()
                .enumerate()
                .map(|(i, l)| (i + 1, l.split(',').map(|c| c.trim().to_owned()).collect()))
                .filter(|(row, cols): &(usize, Vec<String>)| {
                    let first = cols[0].to_ascii_lowercase();
                    !(*row == 1
                        && ["email", "address", "username", "source"]
                            .iter()
                            .any(|h| first.starts_with(h) && !first.contains('@')))
                })
                .collect()
        }
        _ => {
            return Err(invalid(
                "csv must be a string, or rows a table with a chosen import type",
            ));
        }
    };
    if table.is_empty() {
        return Err(invalid("csv content is required"));
    }
    Ok(table
        .into_iter()
        .map(|(row, cols)| classify(kind, row, &cols))
        .collect())
}

fn classify(kind: &str, row: usize, cols: &[String]) -> Planned {
    let col = |i: usize| cols.get(i).map(String::as_str).unwrap_or("");
    let address = col(0).to_ascii_lowercase();
    let forwarder =
        kind == "forwarders" || (kind != "mailboxes" && col(1).contains('@') && col(2).is_empty());
    if forwarder {
        return match (
            normalize_hosted_email(&address, "source address"),
            normalize_email(col(1), "destination"),
        ) {
            (Ok(src), Ok(dest)) => Planned::Forwarder {
                row,
                source: src.address,
                destination: dest.address,
            },
            _ => Planned::Refused {
                row,
                code: "INVALID_ADDRESS",
                error: "Invalid forwarder source or destination address",
            },
        };
    }
    let Ok(mailbox) = normalize_hosted_email(&address, "address") else {
        return Planned::Refused {
            row,
            code: "INVALID_ADDRESS",
            error: "Invalid email address in column 1",
        };
    };
    // shortcut: length is the only strength rule here, as for every service password today; score it once the panel has a strength meter.
    if col(1).chars().count() < PASSWORD_MIN || col(1).contains(['\r', '\n', '\0']) {
        return Planned::Refused {
            row,
            code: "WEAK_PASSWORD",
            error: "The password does not meet the mail password strength rule",
        };
    }
    Planned::Mailbox {
        row,
        address: mailbox.address,
        password: col(1).to_owned(),
        quota_mb: col(2)
            .parse::<u64>()
            .ok()
            .filter(|q| *q > 0)
            .unwrap_or(QUOTA_DEFAULT_MB),
    }
}

fn under(cap: Limit, used: usize) -> bool {
    match cap {
        Limit::Unlimited => true,
        Limit::Bounded(n) => (used as u64) < n,
    }
}

/// Checks every planned row of `account_id` against the saved state and, unless `dry_run`,
/// saves the accepted ones: mailboxes one by one, forwarders in one routing change that the
/// routing plan accepts row by row.
pub(crate) fn run(
    store: &StateStore,
    account_id: &str,
    rows: &[Value],
    dry_run: bool,
    opts: &MutationOptions,
) -> Result<Value> {
    let acc = store
        .get_account_by_id(account_id)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let plan = store
        .get_plan(&acc.plan_id)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "plan not found"))?;
    let caps = xpanel_state::validate::effective_plan(&plan, &acc).caps;
    let domains: BTreeSet<String> = store
        .list_domains(Some(account_id))?
        .into_iter()
        .map(|d| d.name.to_ascii_lowercase())
        .collect();
    let users = store.list_stored_service_users(None)?;
    let mut logins: BTreeSet<String> = users.iter().map(|u| u.login.to_ascii_lowercase()).collect();
    let mut mailbox_count = users
        .iter()
        .filter(|u| u.account_id == account_id && u.services.email)
        .count();

    let mut errors = Vec::new();
    let mut mailboxes = Vec::new();
    let mut forwarders = Vec::new();
    let mut refuse = |row: &Value, code: &str, error: &str| {
        errors.push(json!({ "row": row["row"], "code": code, "error": error }));
    };
    for r in rows {
        let address = r["address"].as_str().unwrap_or_default();
        match r["kind"].as_str() {
            Some("refused") => {
                refuse(
                    r,
                    r["code"].as_str().unwrap_or("FAILED"),
                    r["error"].as_str().unwrap_or(""),
                );
                continue;
            }
            Some("mailbox" | "forwarder") => {}
            _ => return Err(invalid("unsupported import row")),
        }
        let domain = address.rsplit_once('@').map_or("", |(_, d)| d);
        if !domains.contains(domain) {
            refuse(r, "INVALID_ADDRESS", "This domain is not on the account");
            continue;
        }
        if r["kind"] == "forwarder" {
            forwarders.push(r);
            continue;
        }
        if logins.contains(address) {
            refuse(r, "CONFLICT", "A mailbox with this address already exists");
            continue;
        }
        if !under(caps.mailboxes, mailbox_count) {
            refuse(
                r,
                "LIMIT_EXCEEDED",
                "The account mailbox limit has been reached",
            );
            continue;
        }
        let quota = r["quotaMb"].as_u64().unwrap_or(QUOTA_DEFAULT_MB);
        if !dry_run {
            let created = store.create_service_user(
                &NewServiceUser {
                    id: None,
                    account_id: account_id.to_owned(),
                    login: address.to_owned(),
                    password_hash: r["passwordHash"].as_str().unwrap_or_default().to_owned(),
                    services: ServiceUserServices {
                        email: true,
                        ftp: false,
                        webdisk: false,
                    },
                    mailbox_quota_mb: Limit::Bounded(quota),
                    ftp_dir: "public_html".to_owned(),
                    webdisk_read_only: None,
                    ftp_login: None,
                },
                opts,
            );
            if created.is_err() {
                refuse(
                    r,
                    "FAILED",
                    "Mailbox could not be created; check the domain, quota and account limits",
                );
                continue;
            }
        }
        logins.insert(address.to_owned());
        mailbox_count += 1;
        mailboxes.push(json!({ "email": address, "quotaMb": quota }));
    }

    let ctx = context(store)?;
    let add = |routing: &mut MailRoutingState, errors: &mut Vec<Value>| -> Vec<Value> {
        let mut imported = Vec::new();
        for r in &forwarders {
            let source = r["address"].as_str().unwrap_or_default();
            let own: Vec<&Value> = routing
                .forwarders
                .iter()
                .filter(|f| f["accountId"] == account_id)
                .collect();
            let fail =
                |code: &str, error: &str| json!({ "row": r["row"], "code": code, "error": error });
            if own.iter().any(|f| f["sourceAddress"] == source) {
                errors.push(fail(
                    "CONFLICT",
                    "A forwarder for this source already exists",
                ));
                continue;
            }
            if !under(caps.forwarders, own.len()) {
                errors.push(fail(
                    "LIMIT_EXCEEDED",
                    "The account forwarder limit has been reached",
                ));
                continue;
            }
            let before = routing.clone();
            routing.forwarders.push(json!({
                "id": uuid::Uuid::new_v4().to_string(),
                "accountId": account_id,
                "sourceAddress": source,
                "action": "forward",
                "destinations": [r["destination"]],
                "createdAt": now_iso_utc(),
            }));
            if check_change(&ctx, &records(&before), &records(routing)).is_err() {
                *routing = before;
                errors.push(fail(
                    "FAILED",
                    "The mail routing plan refuses this forwarder (a loop or a mailbox conflict)",
                ));
                continue;
            }
            imported.push(json!({ "sourceAddress": source, "destination": r["destination"] }));
        }
        imported
    };
    let imported_forwarders = if forwarders.is_empty() {
        Vec::new()
    } else if dry_run {
        add(
            &mut store.get_mail_routing()?.unwrap_or_default(),
            &mut errors,
        )
    } else {
        store.update_mail_routing(opts, |routing| Ok(add(routing, &mut errors)))?
    };
    errors.sort_by_key(|e| e["row"].as_u64());
    Ok(json!({
        "ok": true,
        "dryRun": dry_run,
        "importedMailboxes": mailboxes,
        "importedForwarders": imported_forwarders,
        "errors": errors,
        "summary": {
            "mailboxesImported": mailboxes.len(),
            "forwardersImported": imported_forwarders.len(),
            "errorCount": errors.len(),
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(v: Value) -> serde_json::Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn csv_rows_are_classified_without_saved_state() {
        let rows = plan(&body(json!({ "csv": "email,password,quota\n# note\nInfo@A.test,longpassword,200\nsales@a.test,x@remote.test\nbad,longpassword\nshort@a.test,abc\n" }))).unwrap();
        assert_eq!(rows.len(), 4, "the header and the comment are skipped");
        assert!(
            matches!(&rows[0], Planned::Mailbox { row: 2, address, quota_mb: 200, .. } if address == "info@a.test")
        );
        assert!(
            matches!(&rows[1], Planned::Forwarder { source, destination, .. } if source == "sales@a.test" && destination == "x@remote.test")
        );
        assert!(matches!(
            rows[2],
            Planned::Refused {
                code: "INVALID_ADDRESS",
                ..
            }
        ));
        assert!(matches!(
            rows[3],
            Planned::Refused {
                code: "WEAK_PASSWORD",
                ..
            }
        ));
        // The serialized row carries the hash only.
        let v = rows[0].to_value(Some("{ARGON2ID}h"));
        assert_eq!(v["passwordHash"], "{ARGON2ID}h");
        assert!(!v.to_string().contains("longpassword"));
    }

    #[test]
    fn mapped_rows_need_a_chosen_kind_and_bounded_columns() {
        assert!(plan(&body(json!({ "rows": [["a@a.test", "p,with,commas"]] }))).is_err());
        let rows = plan(&body(
            json!({ "rows": [["a@a.test", "p,with,commas"]], "kind": "mailboxes" }),
        ))
        .unwrap();
        assert!(
            matches!(&rows[0], Planned::Mailbox { password, .. } if password == "p,with,commas")
        );
        assert!(
            plan(&body(
                json!({ "rows": [["a", "b", "c", "d"]], "kind": "mailboxes" })
            ))
            .is_err()
        );
        assert!(plan(&body(json!({ "csv": "a@a.test,b", "extra": 1 }))).is_err());
        assert!(plan(&body(json!({ "csv": "\n#only\n" }))).is_err());
    }
}
