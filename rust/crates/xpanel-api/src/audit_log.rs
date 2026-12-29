//! The audit log as its reader sees it: one filter for a page, its total and its export.

use std::collections::BTreeMap;

use axum::body::Body;
use axum::http::{HeaderValue, header};
use axum::response::Response;
use bytes::Bytes;
use serde_json::{Value, json};
use xpanel_core::{AuditOutcome, ErrorCode, Locale, XpanelError, audit::audit_action_label};
use xpanel_core::{audit::audit_label_matches, authz::is_mailbox_principal_username};
use xpanel_db::repos::audit::{
    AuditQuery, AuditSearch, DurableAuditEntry, audit_actions, count_audit, list_audit,
};
use xpanel_db::{Db, NewAuditEntry};

use crate::AppState;
use crate::routes::{ApiError, CallerContext, parse_query_pairs};

const EXPORT_BATCH: usize = 500;
const FILTERS: [&str; 7] = ["q", "actor", "action", "target", "outcome", "from", "to"];
const PAGING: [&str; 4] = ["limit", "offset", "before", "cursor"];

fn invalid(message: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

/// The entries `caller` may read that the query string asks for: root the whole log, everyone
/// else what they did and what was done to their account.
fn query(
    db: &Db,
    caller: &CallerContext,
    raw: &str,
    keys: &[&str],
) -> xpanel_core::Result<AuditQuery> {
    if caller.is_mailbox || is_mailbox_principal_username(caller.username()) {
        return Err(XpanelError::new(
            ErrorCode::Forbidden,
            "mailbox accounts cannot view audit logs",
        ));
    }
    let mut asked = BTreeMap::new();
    for (key, value) in parse_query_pairs(Some(raw)) {
        if !FILTERS.contains(&key.as_str()) && !keys.contains(&key.as_str()) {
            return Err(invalid(format!("the audit log has no {key} filter")));
        }
        if !value.trim().is_empty() {
            asked.insert(key, value.trim().to_owned());
        }
    }
    let number = |key: &str| {
        asked
            .get(key)
            .map(|v| {
                v.parse::<usize>()
                    .map_err(|_| invalid(format!("{key} must be a whole number")))
            })
            .transpose()
    };
    let limit = number("limit")?.unwrap_or(100).clamp(1, 500);
    let offset = number("offset")?;
    let before = match number("cursor")? {
        Some(id) => Some(id),
        None => number("before")?,
    };
    let outcome = match asked.get("outcome").map(String::as_str) {
        None => None,
        Some("ok") => Some(AuditOutcome::Ok),
        Some("denied") => Some(AuditOutcome::Denied),
        Some("failed") => Some(AuditOutcome::Failed),
        Some(_) => return Err(invalid("outcome must be ok, denied or failed")),
    };
    let search = match asked.remove("q") {
        Some(text) if text.chars().count() > 200 => {
            return Err(invalid("the search text is at most 200 characters"));
        }
        Some(text) => Some(AuditSearch {
            named_actions: audit_actions(db)?
                .into_iter()
                .filter(|action| audit_label_matches(action, &text))
                .collect(),
            text,
        }),
        None => None,
    };
    Ok(AuditQuery {
        limit: Some(limit),
        offset,
        before_id: before.map(|id| i64::try_from(id).unwrap_or(i64::MAX)),
        search,
        outcome,
        mentions: (!caller.is_root()).then(|| caller.username().to_owned()),
        actor: asked.remove("actor"),
        action: asked.remove("action"),
        target: asked.remove("target"),
        from: asked.remove("from"),
        to: asked.remove("to"),
    })
}

/// One page, with how many entries match and the cursor of the next page.
pub(crate) fn page(db: &Db, caller: &CallerContext, raw: &str) -> xpanel_core::Result<Value> {
    let query = query(db, caller, raw, &PAGING)?;
    let entries = list_audit(db, &query)?;
    let left = count_audit(db, &query)?;
    let read = query.offset.unwrap_or(0) + entries.len();
    let next = entries
        .last()
        .filter(|_| (read as u64) < left)
        .map(|e| e.id.clone());
    // The size of the whole list, on every page of it.
    let total = match query.before_id {
        None => left,
        Some(_) => count_audit(
            db,
            &AuditQuery {
                before_id: None,
                ..query
            },
        )?,
    };
    Ok(json!({ "entries": entries, "total": total, "nextCursor": next }))
}

#[derive(Clone, Copy)]
enum Format {
    Csv,
    Json,
}

/// One CSV cell. A leading `=`, `+`, `-` or `@` would run as a formula in a spreadsheet.
fn cell(text: &str) -> String {
    let guard = if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        "'"
    } else {
        ""
    };
    format!("\"{guard}{}\"", text.replace('"', "\"\""))
}

impl Format {
    fn head(self) -> &'static str {
        match self {
            // The mark makes a spreadsheet read Arabic names as UTF-8.
            Self::Csv => {
                "\u{feff}id,at,actor,principalId,ip,action,label,target,outcome,detail,seq,prevHash,entryHash\r\n"
            }
            Self::Json => "[",
        }
    }

    fn row(self, entry: &DurableAuditEntry, locale: Locale, first: bool) -> String {
        let label = audit_action_label(
            &entry.action,
            locale,
            Some(&entry.actor),
            Some(&entry.detail),
        );
        match self {
            Self::Csv => {
                let detail = json!(entry.detail).to_string();
                let seq = entry.seq.map(|n| n.to_string()).unwrap_or_default();
                let outcome = json!(entry.outcome);
                let cells = [
                    entry.id.as_str(),
                    &entry.at,
                    &entry.actor,
                    entry.principal_id.as_deref().unwrap_or_default(),
                    entry.ip.as_deref().unwrap_or_default(),
                    &entry.action,
                    &label,
                    &entry.target,
                    outcome.as_str().unwrap_or_default(),
                    &detail,
                    &seq,
                    entry.prev_hash.as_deref().unwrap_or_default(),
                    entry.entry_hash.as_deref().unwrap_or_default(),
                ];
                format!("{}\r\n", cells.map(cell).join(","))
            }
            Self::Json => {
                let mut value = json!(entry);
                value["label"] = json!(label);
                format!("{}{value}", if first { "\n" } else { ",\n" })
            }
        }
    }

    fn tail(self) -> &'static str {
        match self {
            Self::Csv => "",
            Self::Json => "\n]\n",
        }
    }
}

/// Every entry the page's filters match, newest first, read and sent in batches: the log is never
/// held in memory. A browser downloads it without the page's `Accept-Language`, so `locale` names
/// the language of the labels.
pub(crate) async fn export(
    state: &AppState,
    caller: &CallerContext,
    raw: &str,
    locale: Locale,
) -> Result<Response, ApiError> {
    let db = state.require_db()?;
    let asked: BTreeMap<String, String> = parse_query_pairs(Some(raw)).into_iter().collect();
    let locale = match asked.get("locale").map(String::as_str) {
        Some("ar") => Locale::Ar,
        Some("en") => Locale::En,
        _ => locale,
    };
    let format = match asked.get("format").map(String::as_str) {
        Some("csv") => Format::Csv,
        Some("json") => Format::Json,
        _ => {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "format must be csv or json",
            ));
        }
    };
    let blocked = || ApiError::unchanged(ErrorCode::ServiceUnavailable, "audit read failed");
    let query = tokio::task::spawn_blocking({
        let (db, caller, raw) = (db.clone(), caller.clone(), raw.to_owned());
        move || query(&db, &caller, &raw, &["format", "locale"])
    })
    .await
    .map_err(|_| blocked())?
    .map_err(ApiError::from_xpanel)?;
    state
        .emit_audit(
            NewAuditEntry {
                actor: caller.token_username().to_owned(),
                action: "audit.exported".to_owned(),
                target: "server:audit".to_owned(),
                detail: BTreeMap::new(),
                outcome: AuditOutcome::Ok,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await?;

    let batch = move |before: Option<i64>| {
        let db = db.clone();
        let query = AuditQuery {
            limit: Some(EXPORT_BATCH),
            before_id: before,
            ..query.clone()
        };
        async move {
            tokio::task::spawn_blocking(move || list_audit(&db, &query))
                .await
                .map_err(std::io::Error::other)?
                .map_err(|e| std::io::Error::other(e.message))
        }
    };
    // `Some(None)` reads from the newest entry, `Some(Some(id))` before `id`, `None` is the end.
    let rows = futures::stream::try_unfold(Some(None), move |at: Option<Option<i64>>| {
        let read = at.map(&batch);
        async move {
            let Some(read) = read else {
                return Ok::<_, std::io::Error>(None);
            };
            let first = at == Some(None);
            let entries = read.await?;
            let mut text = String::from(if first { format.head() } else { "" });
            for (n, entry) in entries.iter().enumerate() {
                text.push_str(&format.row(entry, locale, first && n == 0));
            }
            let next = entries
                .last()
                .filter(|_| entries.len() == EXPORT_BATCH)
                .and_then(|e| e.id.parse::<i64>().ok());
            if next.is_none() {
                text.push_str(format.tail());
            }
            Ok(Some((Bytes::from(text), next.map(Some))))
        }
    });
    let mut reply = Response::new(Body::from_stream(rows));
    let (content_type, file) = match format {
        Format::Csv => (
            "text/csv; charset=utf-8",
            "attachment; filename=\"audit-log.csv\"",
        ),
        Format::Json => (
            "application/json",
            "attachment; filename=\"audit-log.json\"",
        ),
    };
    let headers = reply.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CONTENT_DISPOSITION, HeaderValue::from_static(file));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(reply)
}
