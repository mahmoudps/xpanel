//! Mail the source kept in Dovecot's mdbox form. This server keeps each mailbox as a Maildir, so
//! the store goes to a folder of its own in the home and Dovecot reads it into the mailbox.
//!
//! The store stays there: a later sync brings only the files that changed, which mean nothing
//! without the others.

use super::*;
use crate::executor::CommandResult;

/// Where the stores lie in the home, one folder for each mailbox below its domain.
const STORES: &str = ".mail-stores";
const DOVECOT: &str = "/usr/sbin/dovecot";

/// A path inside an mdbox store: its mailbox as domain and local part, `None` for the account's
/// own inbox, and the path below the store.
pub(super) fn part(rel: &str) -> Option<(Option<(&str, &str)>, &str)> {
    let inside = |p: &str| matches!(p.split('/').next(), Some("storage" | "mailboxes"));
    let path = rel.strip_prefix("mail/")?;
    if inside(path) {
        return Some((None, path));
    }
    let mut parts = path.splitn(3, '/');
    let (domain, local, rest) = (parts.next()?, parts.next()?, parts.next()?);
    inside(rest).then_some((Some((domain, local)), rest))
}

/// Whether a path is a file of an mdbox store that holds messages.
pub(super) fn holds_messages(rest: &str) -> bool {
    rest.strip_prefix("storage/m.")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The store's folder of a mailbox, below the home.
pub(super) fn folder(domain: &str, local: &str) -> String {
    format!("{STORES}/{domain}/{local}")
}

/// The mailbox, below the home, that the store of `path` is read into; None for any other path.
pub(super) fn mailbox_of(path: &str) -> Option<String> {
    let mut parts = path.strip_prefix(STORES)?.strip_prefix('/')?.split('/');
    Some(format!("mail/{}/{}/", parts.next()?, parts.next()?))
}

fn total(rows: &str) -> Option<u64> {
    serde_json::from_str::<Vec<Value>>(rows)
        .ok()?
        .iter()
        .map(|r| r["messages"].as_str()?.parse::<u64>().ok())
        .sum()
}

/// The settings that point Dovecot at the store in place of the mailbox. They were renamed in 2.4,
/// and 2.3 ignores the new names without a word.
fn at_store(version: &str, store: &str) -> Vec<String> {
    if version.starts_with("2.3.") {
        return owned(&["-o", &format!("mail_location=mdbox:{store}")]);
    }
    owned(&[
        "-o",
        "mail_driver=mdbox",
        "-o",
        &format!("mail_path={store}"),
        "-o",
        "mail_inbox_path=",
    ])
}

/// Reads the store into the mailbox and answers how many messages the store holds. What the
/// mailbox has already is not copied twice.
pub(super) async fn read_into(
    executor: &LinuxHostExecutor,
    address: &str,
    store: &str,
) -> Result<u64> {
    let answered = |out: CommandResult, what: &str| {
        if out.ok {
            return Ok(out.stdout);
        }
        let line = out
            .stderr
            .lines()
            .rfind(|l| l.contains("Error"))
            .unwrap_or("no answer")
            .to_owned();
        Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("{what}: {}", clip(&line, 300)),
        ))
    };
    let version = answered(
        executor
            .run_command(&owned(&[DOVECOT, "--version"]))
            .await?,
        "the Dovecot version is not known",
    )?;
    let mut count = owned(&[crate::mail_messages::DOVEADM, "-f", "json"]);
    count.extend(at_store(&version, store));
    count.extend(owned(&[
        "mailbox", "status", "-u", address, "messages", "*",
    ]));
    let held = answered(
        executor.run_command(&count).await?,
        "the old mail store cannot be opened",
    )?;
    let held = total(&held).ok_or_else(|| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "the old mail store cannot be counted",
        )
    })?;
    answered(
        executor
            .run_command(&owned(&[
                crate::mail_messages::DOVEADM,
                "sync",
                "-1",
                "-R",
                "-u",
                address,
                &format!("mdbox:{store}"),
            ]))
            .await?,
        "the old mail store was not read to its end",
    )?;
    Ok(held)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_store_is_told_from_a_maildir_by_its_folders() {
        for (rel, wanted) in [
            (
                "mail/a.test/info/storage/m.1",
                Some((Some(("a.test", "info")), "storage/m.1")),
            ),
            (
                "mail/a.test/info/mailboxes/INBOX/dbox-Mails/dovecot.index.log",
                Some((
                    Some(("a.test", "info")),
                    "mailboxes/INBOX/dbox-Mails/dovecot.index.log",
                )),
            ),
            ("mail/storage/m.12", Some((None, "storage/m.12"))),
            ("mail/a.test/info/cur/1", None),
            ("mail/a.test/info/.storage/cur/1", None),
            ("mail/cur/1", None),
            ("public_html/storage/m.1", None),
        ] {
            assert_eq!(part(rel), wanted, "{rel}");
        }
        assert!(holds_messages("storage/m.12"));
        assert!(!holds_messages("storage/dovecot.map.index.log"));
        assert!(!holds_messages("storage/m."));
    }

    #[test]
    fn the_messages_of_a_store_are_counted_and_an_unread_answer_is_no_zero() {
        let rows = r#"[{"mailbox":"Sent","messages":"1"},{"mailbox":"INBOX","messages":"3"}]"#;
        assert_eq!(total(rows), Some(4));
        assert_eq!(total("[]"), Some(0));
        assert_eq!(total(""), None);
        assert_eq!(total(r#"[{"mailbox":"INBOX"}]"#), None);
    }
}
