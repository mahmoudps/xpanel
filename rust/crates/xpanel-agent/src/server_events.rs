//! What happens on this server, told outside it: the webhook events and errors of
//! `integrations`, and the notices root writes in the notification templates. Account events come
//! from the API once the host applied the change; the rest is read here from the records the work
//! leaves behind, each after a saved cursor that starts at the present.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::i18n::{Locale, translator};
use xpanel_core::{ErrorCode, Result, msgid};
use xpanel_state::autossl::{AUTOSSL_POLICY_FILE, AUTOSSL_RUN_FILE, autossl_default_policy};
use xpanel_state::notification_templates::{
    ACCOUNT_EVENTS, CERTIFICATE_REPORT, OUTBOUND_HOLD, TEMPLATES_FILE, WEEKLY_REPORT, is_sent,
    render,
};

use crate::alerts::{AlertTransport, host_transport, panel_locale};
use crate::error::xpanel_err;
use crate::integrations::{deliver_webhooks, queue_webhooks, report_errors};
use crate::ports::{DurableJobRecord, StateSnapshot};
use crate::routes::AgentAppState;
use crate::server_health::iso_millis;
use crate::state_store::{atomic_write_json, read_json_if_exists};

pub const INTERVAL_SECS: u64 = 60;
const CURSORS_FILE: &str = "server-events.json";
const FAILED_JOBS: usize = 50;

/// The audit actions that are errors of the panel itself.
const ERROR_ACTIONS: &[&str] = &[
    "reconcile.failed",
    "upgrade.failed",
    "upgrade.handoff_failed",
    "upgrade.rollback_failed",
];

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Cursors {
    audit_id: Option<i64>,
    jobs_at: Option<String>,
    backups_at: Option<String>,
    autossl_at: Option<String>,
    /// The Monday the last weekly reports were for.
    week: Option<String>,
    /// The trouble of a certificate each reader was last mailed about, as `<reader>:<domain>`.
    told: BTreeMap<String, String>,
}

fn templates(server_dir: &Path) -> Option<Value> {
    read_json_if_exists(&server_dir.join(TEMPLATES_FILE)).unwrap_or_else(|e| {
        tracing::warn!(error = %e.message, "the notification templates are unread");
        None
    })
}

/// Mails one filled notice in the language of the panel.
async fn mail_notice<T: AlertTransport>(
    server_dir: &Path,
    transport: &T,
    event: &str,
    to: &str,
    values: &[(&str, &str)],
) -> bool {
    let values: BTreeMap<&str, &str> = values.iter().copied().collect();
    let saved = templates(server_dir);
    let (subject, text) = render(saved.as_ref(), event, panel_locale(server_dir), &values);
    match transport.email(to, &subject, &text).await {
        Ok(()) => true,
        Err((code, _)) => {
            tracing::warn!(event, code, "a notice was not mailed");
            false
        }
    }
}

/// `POST /host/server-events/account` (`event`, `username`, `domain`, `contact`): the webhooks of
/// an account change, and its notice when there is a `contact` and root switched the notice on.
pub async fn account_changed<T: AlertTransport>(
    server_dir: &Path,
    transport: &T,
    server: &str,
    body: &Value,
    now: OffsetDateTime,
) -> Result<Value> {
    let text = |key: &str| body[key].as_str().unwrap_or_default();
    let (event, notice) = ACCOUNT_EVENTS
        .into_iter()
        .find(|(event, _)| *event == text("event"))
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "unknown account event"))?;
    let (username, domain, contact) = (text("username"), text("domain"), text("contact"));
    let data = json!({ "account": username, "domain": domain });
    let webhooks = queue_webhooks(server_dir, event, data, now).await?;
    let mut mailed = false;
    if !contact.is_empty() && is_sent(templates(server_dir).as_ref(), notice) {
        let values = [
            ("account", username),
            ("domain", domain),
            ("server", server),
        ];
        mailed = mail_notice(server_dir, transport, notice, contact, &values).await;
    }
    Ok(json!({ "webhooks": webhooks, "mailed": mailed }))
}

/// Tells the owner of a held sender that its mail waits for the administrator.
pub async fn mail_held<T: AlertTransport>(
    server_dir: &Path,
    transport: &T,
    server: &str,
    contact: &str,
    hold: &xpanel_state::mail_outbound::Hold,
) -> bool {
    if contact.is_empty() || !is_sent(templates(server_dir).as_ref(), OUTBOUND_HOLD) {
        return false;
    }
    let window = translator(panel_locale(server_dir)).t(match hold.window.as_str() {
        "hourly" => msgid("hour"),
        _ => msgid("day"),
    });
    let (count, limit) = (hold.count.to_string(), hold.limit.to_string());
    let values = [
        ("target", hold.key.as_str()),
        ("count", &count),
        ("limit", &limit),
        ("window", &window),
        ("server", server),
    ];
    mail_notice(server_dir, transport, OUTBOUND_HOLD, contact, &values).await
}

/// The jobs that failed after `after` and up to `now`, and the newest of their times.
fn failed_jobs(
    jobs: Vec<DurableJobRecord>,
    after: &str,
    now: &str,
) -> (Vec<DurableJobRecord>, String) {
    let new: Vec<_> = jobs
        .into_iter()
        .filter(|j| *j.updated_at > *after && *j.updated_at <= *now)
        .collect();
    let newest = new.iter().map(|j| j.updated_at.as_str()).max();
    let newest = newest.unwrap_or(after).to_owned();
    (new, newest)
}

/// The backup runs that finished after `after` and up to `now`, as event data, and the newest of
/// their times.
fn finished_backups(ledger: &Value, after: &str, now: &str) -> (Vec<Value>, String) {
    let mut newest = after.to_owned();
    let mut out = Vec::new();
    for run in ledger["runs"].as_array().into_iter().flatten() {
        let finished = run["finishedAt"].as_str().unwrap_or_default();
        if finished <= after || finished > now || run["state"] == "cancelled" {
            continue;
        }
        newest = newest.max(finished.to_owned());
        let accounts = run["accounts"].as_array().into_iter().flatten();
        out.push(json!({
            "id": run["id"], "state": run["state"], "trigger": run["trigger"], "finishedAt": finished,
            "accounts": accounts.map(|a| json!({ "account": a["username"], "outcome": a["outcome"] })).collect::<Vec<_>>(),
        }));
    }
    (out, newest)
}

/// The trouble of one AutoSSL row, and whether it is a failure; `None` when there is none.
fn trouble(row: &Value) -> Option<(&str, bool)> {
    let reason = row["reason"].as_str().unwrap_or_default();
    match row["outcome"].as_str() {
        Some("failed") => Some((reason, true)),
        // These need no certificate now, or root left them out.
        Some("skipped") if !["valid", "suspended", "excluded", "upload-kept"].contains(&reason) => {
            Some((reason, false))
        }
        _ => None,
    }
}

/// The rows of an AutoSSL run one reader is mailed about at the saved `level`: a new certificate
/// at `all`, and a trouble once until it changes.
fn certificate_news<'a>(
    rows: &[&'a Value],
    level: &str,
    reader: &str,
    told: &BTreeMap<String, String>,
) -> Vec<&'a Value> {
    let wanted = |row: &&&Value| match trouble(row) {
        None => row["outcome"] == "issued" && level == "all",
        Some((reason, failure)) => {
            let known = told.get(&told_key(reader, row));
            ((failure && level == "failures") || matches!(level, "all" | "problems"))
                && known.map(String::as_str) != Some(reason)
        }
    };
    rows.iter().filter(wanted).copied().collect()
}

fn told_key(reader: &str, row: &Value) -> String {
    format!("{reader}:{}", row["domain"].as_str().unwrap_or_default())
}

fn certificate_line(row: &Value, locale: Locale) -> String {
    let t = translator(locale);
    let domain = row["domain"].as_str().unwrap_or_default();
    let Some((reason, _)) = trouble(row) else {
        return format!("{domain}: {}", t.t(msgid("a new certificate is installed")));
    };
    let why = match (row["error"].as_str(), reason) {
        (Some(error), _) => t.translation(error).unwrap_or_else(|| error.to_owned()),
        (None, "dns-not-pointing-here") => t.t(msgid("the domain does not point to this server")),
        (None, "dns-no-address") => t.t(msgid("the domain has no address in DNS")),
        (None, "dns-no-answer") => t.t(msgid("the name servers of the domain do not answer")),
        (None, _) => return format!("{domain}: {}", t.t(msgid("no new certificate"))),
    };
    format!("{domain}: {}: {why}", t.t(msgid("no new certificate")))
}

/// Mails the report of a full AutoSSL run to the readers its policy names: the administrator, and
/// the contact address of each account for its own domains.
async fn mail_certificates<T: AlertTransport>(
    server_dir: &Path,
    transport: &T,
    server: &str,
    contacts: &Contacts,
    run: &Value,
    told: &mut BTreeMap<String, String>,
) -> usize {
    let saved: Option<Value> =
        read_json_if_exists(&server_dir.join(AUTOSSL_POLICY_FILE)).unwrap_or_default();
    let defaults = autossl_default_policy();
    let level = |key: &str| {
        let of = |policy: &Value| policy[key].as_str().map(str::to_owned);
        saved
            .as_ref()
            .and_then(of)
            .or_else(|| of(&defaults))
            .unwrap_or_default()
    };
    let rows: Vec<&Value> = run["results"].as_array().into_iter().flatten().collect();
    // What is in order again is news when it breaks the next time.
    for row in rows.iter().filter(|row| trouble(row).is_none()) {
        told.remove(&told_key("admin", row));
        told.remove(&told_key("user", row));
    }
    let locale = panel_locale(server_dir);
    let mut reports = vec![(
        "admin",
        contacts.admin.as_str(),
        server,
        certificate_news(&rows, &level("adminNotify"), "admin", told),
    )];
    let mut by_account: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for row in &rows {
        if let Some(username) = row["username"].as_str() {
            by_account.entry(username).or_default().push(row);
        }
    }
    let user_level = level("userNotify");
    for (username, rows) in by_account {
        let to = contacts.accounts.get(username);
        let news = certificate_news(&rows, &user_level, "user", told);
        reports.push(("user", to.map_or("", String::as_str), username, news));
    }
    let mut mailed = 0;
    for (reader, to, account, news) in reports {
        if news.is_empty() || to.is_empty() {
            continue;
        }
        let lines: Vec<String> = news.iter().map(|r| certificate_line(r, locale)).collect();
        let summary = lines.join("\n");
        let values = [
            ("account", account),
            ("summary", &summary),
            ("server", server),
        ];
        if !mail_notice(server_dir, transport, CERTIFICATE_REPORT, to, &values).await {
            continue;
        }
        mailed += 1;
        for row in news {
            if let Some((reason, _)) = trouble(row) {
                told.insert(told_key(reader, row), reason.to_owned());
            }
        }
    }
    mailed
}

/// The addresses notices go to; an empty one gets none.
#[derive(Default)]
struct Contacts {
    admin: String,
    accounts: BTreeMap<String, String>,
}

fn contacts(st: &AgentAppState, snapshot: Option<&StateSnapshot>) -> Contacts {
    let settings = st.store.get_server_settings().ok().flatten();
    let accounts = snapshot.map_or(&[][..], |s| &s.accounts);
    Contacts {
        admin: settings.and_then(|s| s.admin_email).unwrap_or_default(),
        accounts: accounts
            .iter()
            .map(|a| (a.account.username.clone(), a.account.contact_email.clone()))
            .collect(),
    }
}

/// One pass: queues the webhooks of what finished since the last one, reports new errors, mails
/// the certificate report and sends the deliveries that are due.
pub async fn tick(st: &AgentAppState) -> Result<String> {
    let (transport, server) = host_transport(st);
    run(st, &transport, &server, OffsetDateTime::now_utc()).await
}

async fn run<T: AlertTransport>(
    st: &AgentAppState,
    transport: &T,
    server: &str,
    now: OffsetDateTime,
) -> Result<String> {
    let server_dir = st.store.root_dir().join(xpanel_state::paths::SERVER_DIR);
    let path = server_dir.join(CURSORS_FILE);
    let before: Cursors = read_json_if_exists(&path)?.unwrap_or_default();
    let mut cursors = before.clone();
    let at = iso_millis(now);
    // Where a clock that ran ahead left a later time, it reads on from now.
    for cursor in [
        &mut cursors.jobs_at,
        &mut cursors.backups_at,
        &mut cursors.autossl_at,
    ] {
        *cursor = cursor.take().map(|c| c.min(at.clone()));
    }
    let snapshot = st.store.live().read_snapshot().ok();
    let mut events: Vec<(&str, Value)> = Vec::new();
    let mut errors: Vec<(String, String)> = Vec::new();

    let jobs = st
        .db
        .list_durable_jobs(None, Some("failed"), FAILED_JOBS)
        .await?;
    let (failed, newest) = failed_jobs(jobs, cursors.jobs_at.as_deref().unwrap_or(&at), &at);
    cursors.jobs_at = Some(newest);
    for job in failed {
        let account = snapshot.as_ref().and_then(|s| {
            let of =
                |a: &&crate::ports::AccountRecord| Some(&a.account.id) == job.account_id.as_ref();
            s.accounts.iter().find(of).map(|a| &a.account.username)
        });
        let data =
            json!({ "id": job.id, "kind": job.kind, "account": account, "error": job.error });
        events.push(("job.failed", data));
        errors.push((job.kind, job.error.unwrap_or_default()));
    }

    let ledger: Option<Value> =
        read_json_if_exists(Path::new(crate::backups::BACKUP_RUN_LEDGER_PATH))?;
    let after = cursors.backups_at.as_deref().unwrap_or(&at);
    let (backups, newest) = finished_backups(&ledger.unwrap_or_default(), after, &at);
    cursors.backups_at = Some(newest);
    events.extend(backups.into_iter().map(|run| ("backup.completed", run)));

    let signals = st
        .db
        .alert_signals(cursors.audit_id, ERROR_ACTIONS, at.clone(), at.clone())
        .await?;
    cursors.audit_id = Some(signals.audit_cursor);
    errors.extend(signals.audit.into_iter().map(|a| (a.action, a.target)));

    let run: Option<Value> = read_json_if_exists(&server_dir.join(AUTOSSL_RUN_FILE))?;
    let finished = run.as_ref().and_then(|r| r["finishedAt"].as_str());
    let known = cursors
        .autossl_at
        .replace(finished.unwrap_or(&at).min(&at).to_owned());
    let mut mailed = 0;
    if let (Some(run), Some(finished), Some(known)) = (&run, finished, known)
        && *finished > *known
        && *finished <= *at
    {
        for row in run["results"].as_array().into_iter().flatten() {
            if row["outcome"] == "issued" {
                let data = json!({ "domain": row["domain"], "account": row["username"], "names": row["names"], "notAfter": row["notAfter"] });
                events.push(("ssl.renewed", data));
            }
        }
        let contacts = contacts(st, snapshot.as_ref());
        let told = &mut cursors.told;
        mailed = mail_certificates(&server_dir, transport, server, &contacts, run, told).await;
    }

    // The first pass only takes note of the week, so that no report comes for one that is over.
    let week = crate::weekly_report::monday(now).to_string();
    let last = cursors.week.replace(week.clone());
    let new_week = last.is_some_and(|last| last < week)
        && is_sent(templates(&server_dir).as_ref(), WEEKLY_REPORT);

    let mut queued = 0;
    for (event, data) in events {
        queued += queue_webhooks(&server_dir, event, data, now).await?;
    }
    if cursors != before {
        atomic_write_json(&path, &cursors, 0o640)?;
    }
    // After the cursors are saved: what stops the agent halfway never mails a customer twice.
    let mut weekly = 0;
    if let Some(snapshot) = snapshot.as_ref().filter(|_| new_week) {
        let locale = panel_locale(&server_dir);
        for (account, domain, to, report) in
            crate::weekly_report::all(st, snapshot, locale, now).await
        {
            let values = [
                ("account", account.as_str()),
                ("domain", &domain),
                ("report", &report),
                ("server", server),
            ];
            let mailed = mail_notice(&server_dir, transport, WEEKLY_REPORT, &to, &values).await;
            weekly += usize::from(mailed);
        }
    }
    let draw = || uuid::Uuid::new_v4().as_u128() as f64 / u128::MAX as f64;
    let reported = report_errors(&server_dir, transport, &errors, draw, now).await?;
    let delivered = deliver_webhooks(&server_dir, transport, now).await?;
    Ok(format!(
        "{queued} webhooks queued, {delivered} delivered; {reported} errors reported; {mailed} certificate reports; {weekly} weekly reports"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::SendError;
    use std::sync::Mutex;
    use time::macros::datetime;

    /// Keeps every message handed to the mail port, and every post.
    #[derive(Default)]
    struct Outside {
        mail: Mutex<Vec<(String, String, String)>>,
        refuse: bool,
    }

    impl AlertTransport for Outside {
        async fn email(
            &self,
            to: &str,
            subject: &str,
            text: &str,
        ) -> std::result::Result<(), SendError> {
            if self.refuse {
                return Err(("mail_refused", None));
            }
            let message = (to.to_owned(), subject.to_owned(), text.to_owned());
            self.mail.lock().unwrap().push(message);
            Ok(())
        }
        async fn post(
            &self,
            _: &str,
            _: &[u8],
            _: &[(String, String)],
        ) -> std::result::Result<(u16, String), SendError> {
            Ok((200, String::new()))
        }
    }

    fn sandbox(files: &[(&str, Value)]) -> crate::test_dir::TestDir {
        let dir = crate::test_dir::TestDir::new("xpanel-server-events");
        for (name, value) in files {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, value.to_string()).unwrap();
        }
        dir
    }

    fn switched_on(events: &[&str]) -> Value {
        json!({ "templates": {}, "sent": events })
    }

    #[tokio::test]
    async fn an_account_change_is_mailed_to_its_contact_only_where_the_notice_is_on() {
        let on = switched_on(&[
            "account.provisioned",
            "account.suspended",
            "account.deleted",
        ]);
        let dir = sandbox(&[(TEMPLATES_FILE, on)]);
        let now = datetime!(2026-12-16 10:00:00 UTC);
        let out = Outside::default();
        let tell = |event: &str, contact: &str| {
            let body = json!({ "event": event, "username": "alice", "domain": "alice.test", "contact": contact });
            let (dir, out) = (&dir, &out);
            async move { account_changed(dir, out, "s.test", &body, now).await }
        };
        assert_eq!(
            tell("account.created", "a@alice.test").await.unwrap()["mailed"],
            true
        );
        // No contact is a change the customer is not told about; unsuspended is switched off.
        for (event, contact) in [
            ("account.suspended", ""),
            ("account.unsuspended", "a@alice.test"),
        ] {
            assert_eq!(tell(event, contact).await.unwrap()["mailed"], false);
        }
        assert!(tell("account.renamed", "a@alice.test").await.is_err());
        let gone = tell("account.deleted", "a@alice.test").await.unwrap();
        assert_eq!(gone["mailed"], true);
        let mail = out.mail.lock().unwrap();
        assert_eq!(mail.len(), 2);
        assert_eq!(mail[1].1, "Your hosting account alice was deleted");
        assert_eq!(mail[0].0, "a@alice.test");
        assert_eq!(mail[0].1, "Your hosting account alice is ready");
        assert!(mail[0].2.contains("alice.test is ready on s.test"));
    }

    #[tokio::test]
    async fn the_owner_of_a_held_sender_is_told_where_the_notice_is_on() {
        let hold = xpanel_state::mail_outbound::Hold {
            key: "sales@alice.test".into(),
            scope: "mailbox".into(),
            window: "hourly".into(),
            count: 250,
            limit: 200,
            at: "2026-12-16T10:00:00.000Z".into(),
        };
        let out = Outside::default();
        let off = sandbox(&[(TEMPLATES_FILE, switched_on(&[]))]);
        assert!(!mail_held(&off, &out, "s.test", "a@alice.test", &hold).await);
        let on = sandbox(&[(TEMPLATES_FILE, switched_on(&[OUTBOUND_HOLD]))]);
        assert!(mail_held(&on, &out, "s.test", "a@alice.test", &hold).await);
        let mail = out.mail.lock().unwrap();
        assert_eq!(mail.len(), 1);
        assert!(
            mail[0].2.contains("250 messages this hour"),
            "{}",
            mail[0].2
        );
    }

    #[tokio::test]
    async fn a_failed_renewal_is_mailed_once_to_the_readers_the_policy_names() {
        let policy = |admin: &str, user: &str| json!({ "adminNotify": admin, "userNotify": user });
        let run = json!({ "results": [
            { "domain": "ok.test", "username": "alice", "outcome": "issued" },
            { "domain": "dns.test", "username": "alice", "outcome": "skipped", "reason": "dns-not-pointing-here" },
            { "domain": "bad.test", "username": "alice", "outcome": "failed", "error": "the order was refused" },
            { "domain": "fine.test", "username": "bob", "outcome": "skipped", "reason": "valid" },
        ] });
        let contacts = Contacts {
            admin: "root@s.test".into(),
            accounts: [("alice", "a@alice.test"), ("bob", "b@bob.test")]
                .map(|(a, b)| (a.to_owned(), b.to_owned()))
                .into(),
        };
        let mail = |policy: Value, told: BTreeMap<String, String>, refuse: bool| {
            let (run, contacts) = (&run, &contacts);
            async move {
                let dir = sandbox(&[(AUTOSSL_POLICY_FILE, policy)]);
                let out = Outside {
                    refuse,
                    ..Outside::default()
                };
                let mut told = told;
                mail_certificates(&dir, &out, "s.test", contacts, run, &mut told).await;
                (out.mail.into_inner().unwrap(), told)
            }
        };
        // Off hands none to the mail port.
        let (sent, _) = mail(policy("none", "none"), BTreeMap::new(), false).await;
        assert_eq!(sent, vec![]);
        // Failures only: one message, about the failed domain.
        let (sent, told) = mail(policy("none", "failures"), BTreeMap::new(), false).await;
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "a@alice.test");
        assert!(
            sent[0]
                .2
                .contains("bad.test: no new certificate: the order was refused")
        );
        assert!(!sent[0].2.contains("dns.test") && !sent[0].2.contains("ok.test"));
        // The next run with the same failure says nothing again.
        let (sent, _) = mail(policy("none", "failures"), told, false).await;
        assert_eq!(sent, vec![]);
        // Every event, for the administrator: all of it in one message, without what is in order.
        let (sent, told) = mail(policy("all", "none"), BTreeMap::new(), false).await;
        assert_eq!((sent.len(), sent[0].0.as_str()), (1, "root@s.test"));
        for line in [
            "ok.test: a new certificate is installed",
            "dns.test: no new certificate: the domain does not point to this server",
        ] {
            assert!(sent[0].2.contains(line), "{}", sent[0].2);
        }
        assert!(!sent[0].2.contains("fine.test"));
        assert_eq!(told.len(), 2);
        // A message that did not leave is not counted as told.
        let (_, told) = mail(policy("failures", "failures"), BTreeMap::new(), true).await;
        assert!(told.is_empty());
    }

    #[test]
    fn only_what_finished_after_the_cursor_is_an_event() {
        let ledger = json!({ "runs": [
            { "id": "old", "state": "succeeded", "finishedAt": "2026-12-16T09:00:00.000Z" },
            { "id": "new", "state": "partial", "trigger": "scheduled", "finishedAt": "2026-12-16T11:00:00.000Z",
              "accounts": [{ "username": "alice", "outcome": "created", "path": "/x" }] },
            { "id": "stopped", "state": "cancelled", "finishedAt": "2026-12-16T12:00:00.000Z" },
            { "id": "running", "state": "running" },
        ] });
        let (after, now) = ("2026-12-16T10:00:00.000Z", "2026-12-16T12:30:00.000Z");
        let (events, newest) = finished_backups(&ledger, after, now);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["id"], "new");
        assert_eq!(
            events[0]["accounts"],
            json!([{ "account": "alice", "outcome": "created" }])
        );
        assert_eq!(newest, "2026-12-16T11:00:00.000Z");
        assert_eq!(
            finished_backups(&ledger, &newest, now).0,
            Vec::<Value>::new()
        );
        let ahead = finished_backups(&ledger, after, "2026-12-16T10:30:00.000Z");
        assert_eq!((ahead.0.len(), ahead.1.as_str()), (0, after));
    }
}
