//! The mail log tick: each minute in which Postfix moved a message, and once an hour, it reads the
//! deliveries since the last read once, gives campaign results to `mail_marketing`, and counts each
//! sender's remote deliveries against the outbound limits (`xpanel_state::mail_outbound`). A sender
//! over its limit is held: the hold is saved, the mail policy `outbound` section is rendered from all
//! holds, and the generation applies it. Detection follows the log, so mail sent inside the minute it
//! passed the limit goes out.

use std::collections::HashSet;
use std::path::Path;

use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{AuditOutcome, ErrorCode, Result, XpanelError};
use xpanel_db::NewAuditEntry;
use xpanel_os::mail_policy;
use xpanel_state::mail_outbound::{
    Hold, POLICY_FILE, Policy, Sender, USAGE_FILE, Usage, apply_usage, hold_maps, sender_owners,
};
use xpanel_state::{MutationOptions, StateSnapshot, StateStore, format_iso_utc};

use crate::journal::{Journal, postfix_matches};
use crate::mail_policy::{LogOutcomes, MAX_QUEUED};
use crate::routes::AgentAppState;

pub const INTERVAL_SECS: u64 = 60;
/// Earlier log lines name a message's sender and login: the first run after a start reads them.
const LOOK_BACK: time::Duration = time::Duration::minutes(5);
/// A run after a long stop counts at most the last hour.
const MAX_CATCH_UP: time::Duration = time::Duration::hours(1);
const ACTOR: &str = "system:outbound";
/// A message is here while Postfix delivers it.
const POSTFIX_ACTIVE: &str = "/var/spool/postfix/active";

/// The saved limits: the defaults until the page saves them, `None` when the saved record is not
/// a policy (nothing is held then).
pub fn read_policy(store: &StateStore) -> Option<Policy> {
    match store.server_settings().read_value_if_exists(POLICY_FILE) {
        Ok(None) => Some(Policy::default()),
        Ok(Some(v)) => serde_json::from_value(v).ok(),
        Err(_) => None,
    }
}

pub fn read_usage(store: &StateStore) -> Usage {
    store
        .server_settings()
        .read_value_if_exists(USAGE_FILE)
        .ok()
        .flatten()
        .as_ref()
        .and_then(Usage::parse)
        .unwrap_or_default()
}

fn save_usage(store: &StateStore, usage: &Usage) -> Result<()> {
    // Counted each minute: a move of the revision would make every opened page old.
    store.write_setting_json(&format!("server/{USAGE_FILE}"), usage, 0o640)
}

/// The mail policy `outbound` section for these holds.
pub fn save_section(store: &StateStore, holds: &[Hold], snapshot: &StateSnapshot) -> Result<()> {
    let (senders, uids) = hold_maps(holds, &snapshot.accounts, &snapshot.domains);
    let policy = mail_policy::parse("outbound", &json!({ "senders": senders, "uids": uids }))
        .map_err(|field| {
            XpanelError::new(
                ErrorCode::PreconditionFailed,
                format!("the holds do not form a valid outbound policy ({field})"),
            )
        })?;
    store.write_json(
        &format!("server/{}", mail_policy::section_path("outbound")),
        &json!({
            "section": "outbound",
            "policy": policy,
            "updatedAt": format_iso_utc(OffsetDateTime::now_utc()),
            "updatedBy": ACTOR,
        }),
        0o640,
        &MutationOptions::default(),
    )?;
    Ok(())
}

/// The start of the window to count: the last cursor, at most an hour back; `None` when there is
/// nothing new.
pub fn window_start(cursor: Option<&str>, now: OffsetDateTime) -> Option<OffsetDateTime> {
    let start = xpanel_state::saved_time(cursor, now)
        .unwrap_or(now - time::Duration::minutes(1))
        .max(now - MAX_CATCH_UP);
    (start < now).then_some(start)
}

/// What one run leaves to the next: where it stopped, and what the log said of the messages that
/// are still on their way.
struct Run {
    log: LogOutcomes,
    next: OffsetDateTime,
    /// The cursor saved with its counts.
    cursor: String,
}

/// The last run whose counts are saved.
static LAST: tokio::sync::Mutex<Option<Run>> = tokio::sync::Mutex::const_new(None);

/// Whether Postfix delivered nothing since `read`, the end of the last read of its log: it holds no
/// message on its way, and none came or went since. A spool that cannot be read says nothing.
fn postfix_rested(active: &Path, read: OffsetDateTime) -> bool {
    let moved = std::fs::metadata(active).and_then(|m| m.modified());
    let mut messages = match std::fs::read_dir(active) {
        Ok(messages) => messages,
        Err(_) => return false,
    };
    // The kernel stamps a folder with a clock a little behind.
    moved.is_ok_and(|at| OffsetDateTime::from(at) + time::Duration::SECOND < read)
        && messages.next().is_none()
}

/// Reads the log from where the last run stopped up to `now`, or as far as the time of one run
/// goes, and forgets the messages of `gone`. `None`: the log could not be read.
async fn read_on(
    journal: &Journal<'_>,
    last: Option<Run>,
    usage: Usage,
    gone: HashSet<String>,
    start: OffsetDateTime,
    now: OffsetDateTime,
) -> Option<Run> {
    let from = start - LOOK_BACK;
    let mut run = last
        .filter(|run| usage.cursor.as_ref() == Some(&run.cursor))
        .filter(|run| (from..now).contains(&run.next))
        .unwrap_or_else(|| Run {
            log: LogOutcomes::new(start, usage.queued),
            next: from,
            cursor: String::new(),
        });
    run.log.left(gone);
    let mut line = |at: OffsetDateTime, text: &str| run.log.line(at, text);
    run.next = journal
        .window(postfix_matches(), run.next, now, &mut line)
        .await?;
    // Before that, the log may still hold a delivery of one of them.
    if run.next >= now {
        run.log.forget_left();
    }
    run.cursor = format_iso_utc(run.next.max(start));
    Some(run)
}

/// The scheduler.
pub async fn tick(st: &AgentAppState) -> Result<String> {
    let store = crate::autossl::open_store(st);
    // Root installs and removes Postfix outside the panel: the mail service and PHP follow it.
    if !crate::compiler::follows_postfix() && !store.list_stored_accounts(None)?.is_empty() {
        st.reconciler
            .reconcile_async(false, ACTOR, Default::default())
            .await?;
    }
    let clock = || {
        let now = OffsetDateTime::now_utc();
        now.replace_nanosecond(0).unwrap_or(now)
    };
    let policy = read_policy(&store).filter(|p| p.enabled);
    let marketing = store
        .server_settings()
        .read_value_if_exists(xpanel_state::mail_marketing::FILE)?
        .is_some();
    if policy.is_none() && !marketing {
        return Ok("idle".to_owned());
    }
    let usage = read_usage(&store);
    let mut now = clock();
    let Some(start) = window_start(usage.cursor.as_deref(), now) else {
        return Ok("idle".to_owned());
    };
    // `postsuper -d ALL` logs no line for each message, and journald drops lines in a burst: once
    // an hour the queue itself says which messages of a long record left it.
    let mut gone = HashSet::new();
    if usage.queued.len() >= MAX_QUEUED / 2 && start.hour() != now.hour() {
        gone = crate::mail_queue::gone(&st.executor, &usage.queued).await;
        now = clock();
    }
    let mut last = LAST.lock().await;
    // The log grows a delivery only when a message moves. The counters turn with the hour, and the
    // next read starts where the last one stopped.
    if start.hour() == now.hour()
        && !usage.unapplied
        && last.as_ref().is_some_and(|run| {
            usage.cursor.as_ref() == Some(&run.cursor)
                && postfix_rested(Path::new(POSTFIX_ACTIVE), run.next)
        })
    {
        return Ok("no mail moved".to_owned());
    }
    let journal = Journal::new(&st.executor);
    let Some(mut run) = read_on(&journal, last.take(), usage, gone, start, now).await else {
        return Err(XpanelError::new(
            ErrorCode::EngineUnavailable,
            "the mail log could not be read; this window is counted on the next tick",
        ));
    };
    let (sent, campaign) = run.log.take();
    let at = format_iso_utc(now);
    crate::mail_marketing::apply_outcomes(&store, &campaign, &at)?;

    // Read again here: a hold lifted while the log was read must not come back.
    let mut usage = read_usage(&store);
    usage.cursor = Some(run.cursor.clone());
    usage.queued = run.log.queued();
    let Some(policy) = policy else {
        save_usage(&store, &usage)?;
        *last = Some(run);
        return Ok(format!("{} campaign results", campaign.len()));
    };
    let snapshot = store.read_snapshot()?;
    let added = apply_usage(
        &mut usage,
        &sent,
        &policy,
        sender_owners(&snapshot.accounts, &snapshot.domains, &snapshot.plans),
        &at,
    );
    if added.is_empty() && !usage.unapplied {
        save_usage(&store, &usage)?;
        *last = Some(run);
        return Ok(format!("{} senders counted", sent.len()));
    }
    // A hold Postfix has not taken is retried each tick; the page already lists it.
    usage.unapplied = true;
    save_section(&store, &usage.holds, &snapshot)?;
    save_usage(&store, &usage)?;
    *last = Some(run);
    let applied = st
        .reconciler
        .reconcile_async(false, ACTOR, Default::default())
        .await
        .is_ok();
    if applied {
        let mut usage = read_usage(&store);
        usage.unapplied = false;
        save_usage(&store, &usage)?;
    }
    let (transport, server) = crate::alerts::host_transport(st);
    let server_dir = st.store.root_dir().join(xpanel_state::paths::SERVER_DIR);
    for hold in &added {
        if applied {
            let contact = hold_contact(&snapshot, hold);
            crate::server_events::mail_held(&server_dir, &transport, &server, contact, hold).await;
        }
        let _ = st
            .db
            .append_audit(NewAuditEntry {
                actor: ACTOR.to_owned(),
                action: "mail.outbound.held".to_owned(),
                target: format!("{}:{}", hold.scope, hold.key),
                detail: [
                    ("window".to_owned(), json!(hold.window)),
                    ("count".to_owned(), json!(hold.count)),
                    ("limit".to_owned(), json!(hold.limit)),
                ]
                .into(),
                outcome: if applied {
                    AuditOutcome::Ok
                } else {
                    AuditOutcome::Failed
                },
                principal_id: None,
                ip: None,
            })
            .await;
    }
    if !applied {
        return Err(XpanelError::new(
            ErrorCode::ConfigTestFailed,
            "a new outbound hold was saved but the mail policy did not apply; it is retried",
        ));
    }
    Ok(format!(
        "{} senders counted, {} held",
        sent.len(),
        added.len()
    ))
}

/// The contact address of the account a held sender belongs to.
fn hold_contact<'a>(snapshot: &'a StateSnapshot, hold: &Hold) -> &'a str {
    let domain = hold.key.rsplit('@').next().unwrap_or_default();
    let owner = sender_owners(&snapshot.accounts, &snapshot.domains, &snapshot.plans)(
        Sender::Domain(domain),
    );
    let username = owner.map_or(hold.key.as_str(), |(username, _)| username);
    snapshot
        .accounts
        .iter()
        .find(|a| a.username == username)
        .map_or("", |a| &a.contact_email)
}

/// `GET /host/security-tools/outbound-spam`: the holds and the busiest counters.
pub fn view(store: &StateStore) -> Value {
    let usage = read_usage(store);
    json!({ "holds": usage.holds, "usage": usage.rows() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mail_policy::CampaignOutcome;
    use std::collections::BTreeMap;
    use time::macros::datetime;
    use xpanel_state::mail_outbound::Sent;

    /// One read of `log`, counted from ten o'clock.
    fn outcomes(
        log: &str,
        queued: &mut BTreeMap<String, u32>,
    ) -> (Vec<Sent>, Vec<CampaignOutcome>) {
        let from = datetime!(2026-12-16 10:00 UTC);
        let mut read = LogOutcomes::new(from, std::mem::take(queued));
        for line in log.lines() {
            read.line(crate::journal::logged_at(line).unwrap(), line);
        }
        *queued = read.queued();
        read.take()
    }

    #[test]
    fn the_log_is_read_only_after_a_message_moved() {
        let active = crate::test_dir::TestDir::new("xpanel-postfix-active");
        let moved = OffsetDateTime::from(std::fs::metadata(&*active).unwrap().modified().unwrap());
        let later = moved + time::Duration::seconds(5);
        assert!(postfix_rested(&active, later));
        // A message came or went around the last read, or after it.
        assert!(!postfix_rested(&active, moved));
        assert!(!postfix_rested(&active, moved - time::Duration::minutes(1)));
        // One with several recipients stays while its deliveries are logged.
        std::fs::write(active.join("4F01A"), "").unwrap();
        assert!(!postfix_rested(&active, later + time::Duration::hours(1)));
        assert!(!postfix_rested(&active.join("none"), later));
    }

    #[test]
    fn a_count_leaves_the_revision_of_the_settings() {
        let dir = crate::test_dir::TestDir::new("xpanel-outbound-usage");
        let store = StateStore::new(xpanel_state::StateStoreConfig {
            root: dir.to_path_buf(),
            state_gid: None,
        });
        let revision = || xpanel_state::DesiredStateStore::read_authority_metadata(&store);
        let before = revision().unwrap().revision;
        let usage = Usage {
            cursor: Some("2026-12-16T10:00:00.000Z".to_owned()),
            ..Usage::default()
        };
        save_usage(&store, &usage).unwrap();
        assert_eq!(read_usage(&store).cursor, usage.cursor);
        assert_eq!(revision().unwrap().revision, before);
    }

    fn owner(sender: Sender<'_>) -> Option<(&'static str, Option<&'static str>)> {
        match sender {
            Sender::Uid(20001) | Sender::Domain("alice.example") => Some(("alice", None)),
            Sender::Uid(20002) | Sender::Domain("bob.example") => Some(("bob", None)),
            _ => None,
        }
    }

    #[test]
    fn mail_of_a_program_counts_for_its_own_account_whatever_it_writes_in_the_message() {
        // Each message: the first line Postfix writes, its sender, its Message-ID and how many
        // recipients take it.
        let messages = [
            (
                "pickup[5]",
                "uid=20002 from=<bob>",
                "bob@panel.example",
                "a@x",
                2,
            ),
            (
                "pickup[5]",
                "uid=20002 from=<a@b>",
                "shop@bob.example",
                "b@x",
                1,
            ),
            (
                "pickup[5]",
                "uid=20002 from=<a@b>",
                "shop@alice.example",
                "c@x",
                3,
            ),
            ("pickup[5]", "uid=20002 from=<>", "", "d@x", 4),
            (
                "pickup[5]",
                "uid=20002 from=<a@b>",
                "news@alice.example",
                "xpm-c0123abcd-7@x",
                5,
            ),
            // Webmail and campaigns: root sends them in the name of the mailbox.
            (
                "pickup[5]",
                "uid=0 from=<a@b>",
                "news@alice.example",
                "e@x",
                1,
            ),
            (
                "pickup[5]",
                "uid=0 from=<a@b>",
                "news@alice.example",
                "xpm-c0123abcd-8@x",
                9,
            ),
            (
                "pickup[5]",
                "uid=0 from=<root>",
                "root@panel.example",
                "f@x",
                9,
            ),
            ("pickup[5]", "uid=89 from=<>", "", "g@x", 9),
            ("smtpd[6]", "client=c[192.0.2.9]", "", "h@x", 9),
            (
                "smtpd[6]",
                "client=c[192.0.2.9]",
                "info@alice.example",
                "xpm-c0123abcd-9@x",
                2,
            ),
        ];
        let mut log = String::new();
        for (n, (daemon, first, sender, id, recipients)) in messages.iter().enumerate() {
            let mut line = |daemon: &str, text: &str| {
                let at = "2026-12-16T10:00:05+0000 mx";
                log.push_str(&format!("{at} postfix/{daemon}: 4F0{n:X}A: {text}\n"));
            };
            line(daemon, first);
            line("cleanup[4]", &format!("message-id=<{id}>"));
            line(
                "qmgr[1]",
                &format!("from=<{sender}>, size=10, nrcpt=9 (queue active)"),
            );
            for _ in 0..*recipients {
                line(
                    "smtp[2]",
                    "to=<w@remote.example>, relay=r[192.0.2.1]:25, delay=1, dsn=2.0.0, status=sent (250 ok)",
                );
            }
            line("qmgr[1]", "removed");
        }
        let mut queued = Default::default();
        let (sent, campaign) = outcomes(&log, &mut queued);
        assert!(queued.is_empty());
        assert_eq!(campaign.len(), 9);
        assert!(campaign.iter().all(|c| c.message_id == "xpm-c0123abcd-8@x"));

        let policy = Policy {
            account_hourly: 14,
            ..Policy::default()
        };
        let mut usage = Usage::default();
        let held = apply_usage(
            &mut usage,
            &sent,
            &policy,
            owner,
            "2026-12-16T10:01:00.000Z",
        );
        let count =
            |of: &std::collections::BTreeMap<String, xpanel_state::mail_outbound::Counter>| {
                of.iter()
                    .map(|(k, c)| (k.clone(), c.hourly))
                    .collect::<Vec<_>>()
            };
        assert_eq!(
            count(&usage.accounts),
            [("alice".into(), 3), ("bob".into(), 15)]
        );
        assert_eq!(count(&usage.domains), [("alice.example".into(), 3)]);
        assert_eq!(
            count(&usage.mailboxes),
            [
                ("info@alice.example".into(), 2),
                ("news@alice.example".into(), 1)
            ]
        );
        assert_eq!(
            held.iter()
                .map(|h| (h.scope.as_str(), h.key.as_str()))
                .collect::<Vec<_>>(),
            [("account", "bob")]
        );
    }

    #[test]
    fn a_message_that_waits_keeps_its_account_until_it_leaves_the_queue() {
        let mut queued = std::collections::BTreeMap::new();
        let mut read = |log: &str| outcomes(log, &mut queued).0;
        let sent = |to: &str| {
            format!(
                "2026-12-16T10:00:07+00:00 mx postfix/smtp[2]: {to}: to=<w@remote.example>, relay=r[192.0.2.1]:25, delay=9, dsn=2.0.0, status=sent (250 ok)\n"
            )
        };
        let from = |id: &str| {
            format!(
                "2026-12-16T10:00:06+00:00 mx postfix/qmgr[1]: {id}: from=<shop@alice.example>, size=10, nrcpt=1 (queue active)\n"
            )
        };
        assert!(read(
            "2026-12-16T10:00:01+00:00 mx postfix/pickup[5]: AAA111: uid=20002 from=<shop@alice.example>\n\
             2026-12-16T10:00:01+00:00 mx postfix/pickup[5]: BBB222: uid=20002 from=<shop@alice.example>\n\
             2026-12-16T10:00:01+00:00 mx postfix/pickup[5]: DDD444: uid=20002 from=<shop@alice.example>\n"
        )
        .is_empty());

        // An hour later: one leaves, one is put into the queue again and gets a new ID, one is
        // deleted there.
        let log = from("AAA111")
            + &sent("AAA111")
            + "2026-12-16T10:00:08+00:00 mx postfix/qmgr[1]: AAA111: removed\n\
               2026-12-16T10:00:08+00:00 mx postfix/pickup[5]: CCC333: uid=89 from=<shop@alice.example> orig_id=BBB222\n\
               2026-12-16T10:00:08+00:00 mx postfix/postsuper[7]: DDD444: removed\n"
            + &from("CCC333")
            + &sent("CCC333");
        let rows = read(&log);
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].uid, rows[0].recipients), (Some(20002), 2));
        // The first run after a start reads the last minutes again.
        assert_eq!(
            read(&log).iter().map(|r| r.uid).collect::<Vec<_>>(),
            [None, Some(20002)]
        );

        // The ID of a removed message is free for one of another sender.
        let rows = read(&(from("AAA111") + &sent("AAA111")));
        assert_eq!(rows[0].uid, None);
        assert_eq!(queued, [("CCC333".to_owned(), 20002)].into());
    }

    #[test]
    fn mail_of_an_unknown_program_counts_for_nobody_while_the_record_is_full() {
        let log = "\
2026-12-16T10:00:06+00:00 mx postfix/qmgr[1]: AAA111: from=<shop@alice.example>, size=10, nrcpt=1 (queue active)
2026-12-16T10:00:07+00:00 mx postfix/smtp[2]: AAA111: to=<w@remote.example>, relay=r[192.0.2.1]:25, delay=9, dsn=2.0.0, status=sent (250 ok)
2026-12-16T10:00:08+00:00 mx postfix/submission/smtpd[6]: BBB222: client=c[192.0.2.9], sasl_method=PLAIN, sasl_username=news@alice.example
2026-12-16T10:00:08+00:00 mx postfix/smtp[2]: BBB222: to=<w@remote.example>, relay=r[192.0.2.1]:25, delay=9, dsn=2.0.0, status=sent (250 ok)
";
        let mut queued = (0..30_000).map(|n| (format!("F{n}"), 20002)).collect();
        let (sent, _) = outcomes(log, &mut queued);
        let users: Vec<&str> = sent.iter().map(|s| s.user.as_str()).collect();
        assert_eq!(users, ["news@alice.example"]);
        assert_eq!(queued.len(), 20_000);
    }

    #[tokio::test]
    async fn every_delivery_of_a_long_log_is_counted_and_the_next_run_goes_on_behind_it() {
        let dir = crate::test_dir::TestDir::new("xpanel-usage-log");
        let executor = crate::executor::LinuxHostExecutor::default();
        let file = dir.join("journal");
        let journal = Journal::of_file(&executor, &file);
        let mut log = String::new();
        let write = |log: &mut String, n: usize, daemon: &str, text: &str| {
            let (minute, second) = (n / 100 / 60, n / 100 % 60);
            log.push_str(&format!(
                "2026-12-16T10:{minute:02}:{second:02}+0000 mx postfix/{daemon}[9]: Q{n:06}: {text}\n"
            ));
        };
        let sent = "to=<w@remote.example>, relay=r[192.0.2.1]:25, delay=1, dsn=2.0.0, status=sent (250 ok)";
        for n in 0..12_000 {
            write(&mut log, n, "pickup", "uid=20002 from=<shop>");
            write(
                &mut log,
                n,
                "qmgr",
                "from=<shop@bob.example>, size=10, nrcpt=1 (queue active)",
            );
            // The last one waits for the next run.
            if n < 11_999 {
                write(&mut log, n, "smtp", sent);
                write(&mut log, n, "qmgr", "removed");
            }
        }
        assert!(log.len() > crate::executor::DEFAULT_MAX_OUTPUT_BYTES);
        std::fs::write(&file, &log).unwrap();
        let start = datetime!(2026-12-16 10:00 UTC);
        let now = datetime!(2026-12-16 10:03 UTC);
        let usage = Usage {
            cursor: Some(format_iso_utc(start)),
            ..Usage::default()
        };
        let none = HashSet::new;
        let mut run = read_on(&journal, None, usage, none(), start, now)
            .await
            .unwrap();
        let (counted, _) = run.log.take();
        assert_eq!((counted.len(), counted[0].recipients), (1, 11_999));
        assert_eq!((counted[0].uid, run.next), (Some(20002), now));
        assert_eq!(run.log.queued(), [("Q011999".to_owned(), 20002)].into());

        // What the last run knew of a message counts in the next one, and nothing counts twice.
        let later = "2026-12-16T10:03:01+0000 mx postfix/smtp[9]: Q011999: ";
        std::fs::write(&file, format!("{later}{sent}\n")).unwrap();
        let usage = Usage {
            cursor: Some(run.cursor.clone()),
            ..Usage::default()
        };
        let next = now + time::Duration::MINUTE;
        let mut run = read_on(&journal, Some(run), usage, none(), now, next)
            .await
            .unwrap();
        let (counted, _) = run.log.take();
        assert_eq!((counted.len(), counted[0].recipients), (1, 1));
        assert_eq!(
            (counted[0].user.as_str(), counted[0].uid),
            ("shop@bob.example", Some(20002))
        );
    }

    #[tokio::test]
    async fn a_message_that_left_the_queue_is_forgotten_and_a_later_one_stays_counted() {
        let dir = crate::test_dir::TestDir::new("xpanel-usage-left");
        let executor = crate::executor::LinuxHostExecutor::default();
        let file = dir.join("journal");
        let journal = Journal::of_file(&executor, &file);
        // DDD4 left just before the listing. The ID of BBB2 went to another message after it, and
        // CCC3 is new.
        let log = "\
2026-12-16T11:00:01+0000 mx postfix/smtp[9]: DDD4: to=<w@remote.example>, relay=r[192.0.2.1]:25, delay=1, dsn=2.0.0, status=sent (250 ok)
2026-12-16T11:00:02+0000 mx postfix/pickup[9]: BBB2: uid=20003 from=<shop>
2026-12-16T11:00:02+0000 mx postfix/pickup[9]: CCC3: uid=20003 from=<shop>
";
        std::fs::write(&file, log).unwrap();
        let start = datetime!(2026-12-16 10:59:30 UTC);
        let now = datetime!(2026-12-16 11:00:03 UTC);
        let id = str::to_owned;
        let usage = || Usage {
            cursor: Some(format_iso_utc(start)),
            queued: ["AAA1", "BBB2", "DDD4", "EEE5"]
                .map(|q| (id(q), 20002))
                .into(),
            ..Usage::default()
        };
        let gone = || HashSet::from(["AAA1", "BBB2", "DDD4"].map(id));
        let mut run = read_on(&journal, None, usage(), gone(), start, now)
            .await
            .unwrap();
        assert_eq!(
            run.log.queued(),
            [("BBB2", 20003), ("CCC3", 20003), ("EEE5", 20002)]
                .map(|(q, uid)| (id(q), uid))
                .into()
        );
        let (counted, _) = run.log.take();
        assert_eq!((counted.len(), counted[0].uid), (1, Some(20002)));
        assert_eq!(counted[0].recipients, 1);
    }

    #[test]
    fn each_tick_counts_from_the_last_cursor_and_at_most_an_hour_back() {
        let now = datetime!(2026-12-16 10:00 UTC);
        assert_eq!(
            window_start(None, now),
            Some(datetime!(2026-12-16 9:59 UTC))
        );
        assert_eq!(
            window_start(Some("2026-12-16T09:58:30.000Z"), now),
            Some(datetime!(2026-12-16 9:58:30 UTC))
        );
        assert_eq!(
            window_start(Some("2026-12-15T00:00:00.000Z"), now),
            Some(datetime!(2026-12-16 9:00 UTC))
        );
        assert_eq!(window_start(Some("2026-12-16T10:00:00.000Z"), now), None);
        // Saved while the clock ran ahead: counting goes on.
        assert_eq!(
            window_start(Some("2026-12-18T10:00:00.000Z"), now),
            Some(datetime!(2026-12-16 9:59 UTC))
        );
    }
}
