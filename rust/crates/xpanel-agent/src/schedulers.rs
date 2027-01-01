//! The agent's background schedulers: their run ledger, the read view the panel shows, and the
//! local-MTA alert mail they send.
//!
//! Every tick records when it ran, when it runs next, its outcome and its last error in one small
//! file, so the panel reports real runs instead of assumed ones.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::{ErrorCode, Result};

use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;
use crate::state_store::{atomic_write_json, read_json_if_exists};

pub const SCHEDULER_STATUS_PATH: &str = "/var/lib/xpanel/schedulers.json";
pub const SENDMAIL: &str = "/usr/sbin/sendmail";
const ERROR_MAX_CHARS: usize = 300;

/// Every scheduler the agent runs, with its tick spacing in seconds.
pub const SCHEDULERS: &[(&str, u64)] = &[
    ("bandwidth", crate::bandwidth::BANDWIDTH_INTERVAL_SECS),
    ("web-stats", crate::web_stats::TICK_SECS),
    ("protection", crate::protection::INTERVAL_SECS),
    ("bad-addresses", crate::bad_addresses::INTERVAL_SECS),
    ("site-expiry", crate::site_expiry::SITE_EXPIRY_INTERVAL_SECS),
    ("mail-certificate", crate::mail_certificate::INTERVAL_SECS),
    ("mta-sts", crate::mta_sts::INTERVAL_SECS),
    ("db-quota", crate::db_quota::DB_QUOTA_INTERVAL_SECS),
    ("db-use", crate::db_use::INTERVAL_SECS),
    (
        "database-snapshots",
        crate::database_snapshots::INTERVAL_SECS,
    ),
    ("host-watch", crate::host_watch::HOST_WATCH_INTERVAL_SECS),
    ("updater", crate::updater::UPDATER_INTERVAL_SECS),
    ("alerts", crate::alerts::ALERTS_INTERVAL_SECS),
    ("server-events", crate::server_events::INTERVAL_SECS),
    (
        "leech-protection",
        crate::leech_protection::LEECH_INTERVAL_SECS,
    ),
    ("ddns", crate::ddns::DDNS_INTERVAL_SECS),
    ("mail-log", crate::outbound_usage::INTERVAL_SECS),
    ("mail-marketing", crate::mail_marketing::INTERVAL_SECS),
    ("process-log", crate::process_log::INTERVAL_SECS),
    ("nightly", crate::nightly::INTERVAL_SECS),
    ("release-packages", crate::release_packages::INTERVAL_SECS),
    ("php-refresh", crate::php_refresh::INTERVAL_SECS),
    ("security-updates", crate::security_updates::INTERVAL_SECS),
];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedulerRun {
    pub last_run_at: Option<String>,
    pub last_success_at: Option<String>,
    pub next_run_at: Option<String>,
    pub outcome: Option<String>,
    pub error: Option<String>,
}

static STATUS_LOCK: Mutex<()> = Mutex::new(());

pub fn iso(at: OffsetDateTime) -> String {
    at.to_offset(time::UtcOffset::UTC)
        .replace_nanosecond(0)
        .unwrap_or(at)
        .format(&Rfc3339)
        .unwrap_or_default()
}

/// Records one finished run of `id` in the ledger at `path`.
pub fn record_run(
    path: &Path,
    id: &str,
    every_secs: u64,
    at: OffsetDateTime,
    result: &Result<String>,
) -> Result<()> {
    let _guard = STATUS_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut all: BTreeMap<String, SchedulerRun> =
        read_json_if_exists(path).ok().flatten().unwrap_or_default();
    let run = all.entry(id.to_owned()).or_default();
    run.last_run_at = Some(iso(at));
    run.next_run_at = Some(iso(at + time::Duration::seconds(every_secs as i64)));
    match result {
        Ok(outcome) => {
            run.last_success_at = run.last_run_at.clone();
            run.outcome = Some(outcome.clone());
            run.error = None;
        }
        Err(err) => {
            run.outcome = Some("failed".to_owned());
            run.error = Some(err.message.chars().take(ERROR_MAX_CHARS).collect());
        }
    }
    atomic_write_json(path, &all, 0o600)
}

/// `GET /host/schedulers`: every scheduler, with `null` run fields until it has run once.
pub fn schedulers_view(path: &Path) -> Value {
    let all: BTreeMap<String, SchedulerRun> =
        read_json_if_exists(path).ok().flatten().unwrap_or_default();
    let rows: Vec<Value> = SCHEDULERS
        .iter()
        .map(|(id, every)| {
            let run = all.get(*id).cloned().unwrap_or_default();
            json!({
                "id": id,
                "everySeconds": every,
                "lastRunAt": run.last_run_at,
                "lastSuccessAt": run.last_success_at,
                "nextRunAt": run.next_run_at,
                "outcome": run.outcome,
                "error": run.error,
            })
        })
        .collect();
    json!({ "schedulers": rows })
}

fn plain_address(addr: &str) -> bool {
    let Some((local, domain)) = addr.rsplit_once('@') else {
        return false;
    };
    addr.len() <= 254
        && !local.is_empty()
        && domain.contains('.')
        && addr
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@._+-".contains(&b))
}

/// A header value as it is, or as one RFC 2047 encoded word when it is not plain ASCII.
fn header_text(text: &str) -> String {
    if text.bytes().all(|b| (0x20..0x7f).contains(&b)) {
        text.to_owned()
    } else {
        format!(
            "=?UTF-8?B?{}?=",
            crate::crypto_util::base64_encode(text.as_bytes())
        )
    }
}

/// The message and the fixed sendmail argv for one plain-text mail, or a validation error.
pub fn mail_message(
    from_name: &str,
    sender: &str,
    to: &str,
    subject: &str,
    text: &str,
) -> Result<(Vec<String>, String)> {
    compose(from_name, sender, to, subject, text, None, &[])
}

/// The message and the fixed sendmail argv for one mail, with extra one-line ASCII headers and an
/// optional HTML alternative. Addresses are plain ASCII, the sender name and subject are one line,
/// and the name is never written bare, so nothing a caller passes can add a header.
pub fn compose(
    from_name: &str,
    sender: &str,
    to: &str,
    subject: &str,
    text: &str,
    html: Option<&str>,
    headers: &[(&str, &str)],
) -> Result<(Vec<String>, String)> {
    if !plain_address(sender)
        || !plain_address(to)
        || subject.contains(['\r', '\n'])
        || subject.chars().count() > 200
        || from_name.is_empty()
        || from_name.chars().count() > 80
        || from_name
            .chars()
            .any(|c| c.is_control() || matches!(c, '"' | '\\' | '<' | '>'))
        || headers
            .iter()
            .any(|(_, v)| v.bytes().any(|b| !(0x20..0x7f).contains(&b)))
    {
        return Err(xpanel_err(ErrorCode::Validation, "invalid mail message"));
    }
    let argv = vec![
        SENDMAIL.to_owned(),
        "-i".to_owned(),
        "-f".to_owned(),
        sender.to_owned(),
        "--".to_owned(),
        to.to_owned(),
    ];
    let name = header_text(from_name);
    let name = if name.starts_with("=?") {
        name
    } else {
        format!("\"{name}\"").replace("\"xPanel\"", "xPanel")
    };
    let extra: String = headers.iter().map(|(k, v)| format!("{k}: {v}\n")).collect();
    let plain = "Content-Type: text/plain; charset=utf-8\nContent-Transfer-Encoding: 8bit\n";
    let body = match html {
        None => format!("{plain}\n{text}"),
        Some(html) => {
            let b = format!("xpanel-{}", uuid::Uuid::new_v4().simple());
            format!(
                "Content-Type: multipart/alternative; boundary=\"{b}\"\n\n--{b}\n{plain}\n{text}\n--{b}\nContent-Type: text/html; charset=utf-8\nContent-Transfer-Encoding: 8bit\n\n{html}\n--{b}--\n"
            )
        }
    };
    let message = format!(
        "From: {name} <{sender}>\nTo: <{to}>\nSubject: {}\nAuto-Submitted: auto-generated\n{extra}MIME-Version: 1.0\n{body}",
        header_text(subject)
    );
    Ok((argv, message))
}

/// Hands one composed message to the local MTA. A failed hand-off is an error, so the caller
/// retries later.
pub async fn deliver(
    executor: &LinuxHostExecutor,
    (argv, message): (Vec<String>, String),
) -> Result<()> {
    let res = executor
        .run_command_input(&argv, None, Some(message.as_bytes()))
        .await?;
    if !res.ok {
        return Err(xpanel_err(
            ErrorCode::EngineUnavailable,
            "the local mail server did not accept the message",
        ));
    }
    Ok(())
}

/// Hands one plain-text message to the local MTA.
pub async fn send_mail(
    executor: &LinuxHostExecutor,
    from_name: &str,
    sender: &str,
    to: &str,
    subject: &str,
    text: &str,
) -> Result<()> {
    deliver(
        executor,
        mail_message(from_name, sender, to, subject, text)?,
    )
    .await
}

/// Hands one alert, from xPanel, to the local MTA.
pub async fn send_alert(
    executor: &LinuxHostExecutor,
    sender: &str,
    to: &str,
    subject: &str,
    text: &str,
) -> Result<()> {
    send_mail(executor, "xPanel", sender, to, subject, text).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn alert_message_uses_a_fixed_argv_and_refuses_header_injection() {
        let (argv, msg) = mail_message(
            "xPanel",
            "xpanel@host.test",
            "ops@example.com",
            "Site a.test stops",
            "Body\n",
        )
        .unwrap();
        assert_eq!(
            argv,
            [
                "/usr/sbin/sendmail",
                "-i",
                "-f",
                "xpanel@host.test",
                "--",
                "ops@example.com"
            ]
        );
        assert!(msg.starts_with(
            "From: xPanel <xpanel@host.test>\nTo: <ops@example.com>\nSubject: Site a.test stops\n"
        ));
        assert!(mail_message("x", "x@h.test", "a@b.test", "a\r\nBcc: x@y.z", "").is_err());
        assert!(mail_message("x", "x@h.test", "a@b.test\nBcc: c@d.e", "s", "").is_err());
        assert!(mail_message("x", "x@h.test", "-oQ@x.y", "s", "").is_ok_and(|(a, _)| a[4] == "--"));
        assert!(mail_message("A\nBcc: c@d.e", "x@h.test", "a@b.test", "s", "").is_err());
        assert!(mail_message("A\" <x@y.z>", "x@h.test", "a@b.test", "s", "").is_err());
        let (_, msg) = mail_message("فريق الدعم", "x@h.test", "a@b.test", "صيانة", "نص").unwrap();
        assert!(msg.starts_with("From: =?UTF-8?B?"), "{msg}");
        assert!(msg.contains("\nSubject: =?UTF-8?B?"), "{msg}");
        let (_, msg) = mail_message("Support Team", "x@h.test", "a@b.test", "s", "").unwrap();
        assert!(
            msg.starts_with("From: \"Support Team\" <x@h.test>"),
            "{msg}"
        );
    }

    #[test]
    fn runs_are_recorded_with_next_run_and_errors() {
        let dir = crate::test_dir::TestDir::new("xpanel-sched");
        let path = dir.join("schedulers.json");
        let at = datetime!(2026-12-16 04:00 UTC);
        record_run(&path, "bandwidth", 300, at, &Ok("collected".to_owned())).unwrap();
        record_run(
            &path,
            "db-quota",
            300,
            at,
            &Err(xpanel_err(
                ErrorCode::EngineUnavailable,
                "MariaDB is not reachable",
            )),
        )
        .unwrap();
        let view = schedulers_view(&path);
        let rows = view["schedulers"].as_array().unwrap();
        let bw = rows.iter().find(|r| r["id"] == "bandwidth").unwrap();
        assert_eq!(bw["lastRunAt"], "2026-12-16T04:00:00Z");
        assert_eq!(bw["nextRunAt"], "2026-12-16T04:05:00Z");
        assert_eq!(bw["outcome"], "collected");
        let dq = rows.iter().find(|r| r["id"] == "db-quota").unwrap();
        assert_eq!(dq["outcome"], "failed");
        assert_eq!(dq["error"], "MariaDB is not reachable");
        assert!(dq["lastSuccessAt"].is_null());
        let se = rows.iter().find(|r| r["id"] == "site-expiry").unwrap();
        assert!(se["lastRunAt"].is_null());
    }
}
