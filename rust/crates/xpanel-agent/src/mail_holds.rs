//! Held outgoing mail of senders over their sending limit: the messages Postfix keeps in its
//! hold queue for those senders, or from the programs of those system users, are released or
//! deleted, then the queue is read again, so the caller learns how many are still held. The
//! messages of a sender or system user another hold still names stay.

use std::collections::HashMap;
use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};

use crate::error::{host_gated, xpanel_err};
use crate::executor::LinuxHostExecutor;
use crate::mail_queue::{POSTQUEUE, POSTSUPER, is_queue_id};

const POSTCAT: &str = "/usr/sbin/postcat";
/// The queue manager looks at the waiting queue at once, as it does by itself each five minutes.
const LOOK_NOW: [&str; 4] = ["/usr/sbin/postkick", "public", "qmgr", "D"];
const MAX_SENDERS: usize = 2000;

/// A held sender: a lower-case address or a domain, as the outbound hold section saves it.
fn is_sender(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 254
        && !s.starts_with(['-', '.', '@'])
        && s.matches('@').count() <= 1
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"@._+-".contains(&b))
}

/// The fixed argv that releases (`-H`) or deletes (`-d`, from the hold queue only) the messages
/// whose queue ids it reads from standard input.
fn action_argv(action: &str) -> Result<Vec<String>> {
    let argv: &[&str] = match action {
        "release" => &[POSTSUPER, "-H", "-"],
        "delete" => &[POSTSUPER, "-d", "-", "hold"],
        _ => return Err(xpanel_err(ErrorCode::Validation, "unsupported action")),
    };
    Ok(argv.iter().map(|&a| a.to_owned()).collect())
}

/// The senders (addresses and domains) and system users of the lifted hold, and of the holds
/// that stay.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Held {
    pub senders: Vec<String>,
    pub uids: Vec<u32>,
    pub kept_senders: Vec<String>,
    pub kept_uids: Vec<u32>,
}

impl Held {
    /// Whether the user of the program that sent a message can change what happens to it.
    fn asks_user(&self, named: bool) -> bool {
        !if named { &self.kept_uids } else { &self.uids }.is_empty()
    }

    /// Whether the lifted hold alone held a message: its envelope sender counts as `named`, or
    /// `user` ran the program that sent it.
    fn takes(&self, named: bool, user: Option<u32>) -> bool {
        match user {
            Some(uid) if self.kept_uids.contains(&uid) => false,
            Some(uid) if self.uids.contains(&uid) => true,
            _ => named,
        }
    }
}

/// The held message in one line of `postqueue -j`: its queue id, and whether its envelope sender
/// is one of the lifted senders (an address) or at one of them (a domain), and of none that stay.
fn held_message(line: &str, held: &Held) -> Option<(String, bool)> {
    let m: Value = serde_json::from_str(line.trim()).ok()?;
    let sender = m["sender"].as_str().unwrap_or("").to_ascii_lowercase();
    let domain = sender.rsplit_once('@').map_or("", |(_, d)| d);
    let of = |list: &[String]| list.iter().any(|s| *s == sender || *s == domain);
    let named = of(&held.senders) && !of(&held.kept_senders);
    let id = m["queue_id"]
        .as_str()
        .filter(|id| m["queue_name"] == "hold" && is_queue_id(id))?;
    Some((id.to_owned(), named))
}

/// The user in the `Received` line pickup(8) writes, in the form the hold itself matches.
fn program_user(line: &str) -> Option<u32> {
    let (host, uid) = line
        .strip_prefix("Received: by ")?
        .split_once(" (Postfix, from userid ")?;
    let uid = uid.strip_suffix(')')?;
    (!host.contains(' ')).then(|| uid.parse().ok())?
}

/// The user of each message in `postcat -eh` output that came from a program: a program can name
/// any sender.
#[derive(Default)]
struct Programs {
    message: Option<String>,
    users: HashMap<String, u32>,
}

impl Programs {
    fn line(&mut self, line: &str) {
        if let Some(file) = line
            .strip_prefix("*** MESSAGE CONTENTS ")
            .and_then(|l| l.strip_suffix(" ***"))
        {
            self.message = file.rsplit('/').next().map(str::to_owned);
        } else if line.starts_with("Received: ")
            // Postfix writes the first one; those below it are the sender's text.
            && let Some(id) = self.message.take()
            && let Some(uid) = program_user(line)
        {
            self.users.insert(id, uid);
        }
    }
}

/// Queue ids of the messages the lifted hold alone holds; `None` when a tool fails.
async fn read_queue(executor: &LinuxHostExecutor, held: &Held) -> Result<Option<Vec<String>>> {
    let mut messages = Vec::new();
    let argv = [POSTQUEUE, "-j"].map(str::to_owned);
    let res = executor
        .run_command_lines_as(&argv, None, &mut |line| {
            messages.extend(held_message(line, held));
        })
        .await?;
    if !res.ok {
        return Ok(None);
    }
    let mut programs = Programs::default();
    let asked: Vec<&String> = messages
        .iter()
        .filter(|(_, named)| held.asks_user(*named))
        .map(|(id, _)| id)
        .collect();
    for some in asked.chunks(1000) {
        let mut argv: Vec<String> = [POSTCAT, "-eh", "-q"].map(str::to_owned).into();
        argv.extend(some.iter().map(|&id| id.clone()));
        let res = executor
            .run_command_lines_as(&argv, None, &mut |line| programs.line(line))
            .await?;
        if !res.ok {
            return Ok(None);
        }
    }
    messages.retain(|(id, named)| held.takes(*named, programs.users.get(id).copied()));
    Ok(Some(messages.into_iter().map(|(id, _)| id).collect()))
}

async fn read_held(executor: &LinuxHostExecutor, held: &Held) -> Result<Vec<String>> {
    // postcat stops at a message that left the queue after it was listed.
    for _ in 0..3 {
        if let Some(ids) = read_queue(executor, held).await? {
            return Ok(ids);
        }
    }
    Err(xpanel_err(
        ErrorCode::ServiceUnavailable,
        "the mail queue could not be read",
    ))
}

/// Releases or deletes every message the lifted hold alone holds, then reads the queue back.
/// `matched` counts the messages found, `remaining` those still held afterwards.
pub async fn act_on_held(executor: &LinuxHostExecutor, held: &Held, action: &str) -> Result<Value> {
    if !matches!(action, "release" | "delete")
        || (held.senders.is_empty() && held.uids.is_empty())
        || held.senders.len() > MAX_SENDERS
        || !held.senders.iter().all(|s| is_sender(s))
    {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "name release or delete and the held senders",
        ));
    }
    if !Path::new(POSTQUEUE).exists() || !Path::new(POSTSUPER).exists() {
        return Err(host_gated(
            "Postfix queue tools (/usr/sbin/postqueue, /usr/sbin/postsuper) are not installed on this server",
        ));
    }
    let ids = read_held(executor, held).await?;
    if !ids.is_empty() {
        let input = ids.join("\n") + "\n";
        executor
            .run_command_input(&action_argv(action)?, None, Some(input.as_bytes()))
            .await?;
        if action == "release" {
            // Without it they leave some minutes later: no reason to call the release failed.
            let _ = executor.run_command(&LOOK_NOW.map(str::to_owned)).await;
        }
    }
    let remaining = read_held(executor, held).await?.len();
    Ok(json!({ "action": action, "matched": ids.len(), "remaining": remaining }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_is_fixed() {
        assert_eq!(
            action_argv("release").unwrap(),
            ["/usr/sbin/postsuper", "-H", "-"]
        );
        assert_eq!(
            action_argv("delete").unwrap(),
            ["/usr/sbin/postsuper", "-d", "-", "hold"]
        );
        assert!(action_argv("hold").is_err() && action_argv("requeue").is_err());
    }

    #[test]
    fn only_held_messages_of_the_senders_are_named() {
        let lifted = Held {
            senders: ["ann@shop.test", "bulk.test"].map(str::to_owned).into(),
            kept_senders: vec!["tom@bulk.test".to_owned()],
            ..Held::default()
        };
        let held = |queue: &str, id: &str, sender: &str| {
            let line = json!({ "queue_name": queue, "queue_id": id, "sender": sender });
            held_message(&line.to_string(), &lifted)
        };
        let some = |id: &str, named| Some((id.to_owned(), named));
        assert_eq!(
            held("hold", "AAAA11", "Ann@Shop.test"),
            some("AAAA11", true)
        );
        assert_eq!(
            held("hold", "BBBB22", "bob@other.test"),
            some("BBBB22", false)
        );
        assert_eq!(held("deferred", "CCCC33", "ann@shop.test"), None);
        assert_eq!(
            held("hold", "4XbQkL2mZ9z", "news@bulk.test"),
            some("4XbQkL2mZ9z", true)
        );
        assert_eq!(
            held("hold", "EEEE55", "x@notbulk.test"),
            some("EEEE55", false)
        );
        assert_eq!(
            held("hold", "FFFF66", "tom@bulk.test"),
            some("FFFF66", false)
        );
        assert_eq!(held_message("not json", &lifted), None);
        // These ids go to postsuper, where ALL and - have a meaning of their own.
        for bad in [
            "",
            "ALL",
            "-",
            "-d",
            "ABC12",
            "../hold",
            "3F2A 1B9C0D",
            "AAAA11\nALL",
        ] {
            assert_eq!(held("hold", bad, "ann@shop.test"), None, "{bad}");
        }
    }

    #[test]
    fn a_message_of_a_program_is_known_only_by_the_line_postfix_wrote() {
        let headers = "\
*** ENVELOPE RECORDS hold/AAAA11 ***
sender: shop@elsewhere.example
*** MESSAGE CONTENTS hold/AAAA11 ***
Received: by mx.example (Postfix, from userid 20002)
\tid AAAA11; Mon, 28 Dec 2026 04:16:20 +0000 (UTC)
Subject: order
*** HEADER EXTRACTED hold/AAAA11 ***
*** MESSAGE FILE END hold/AAAA11 ***
*** MESSAGE CONTENTS hold/BBBB22 ***
Received: by mx.example (Postfix, from userid 20001)
Received: by mx.example (Postfix, from userid 20002)
*** MESSAGE CONTENTS hold/CCCC33 ***
Received: from c.example (c.example [192.0.2.9])
Received: by mx.example (Postfix, from userid 20002)
*** MESSAGE CONTENTS hold/DDDD44 ***
Subject: by mx.example (Postfix, from userid 20002)
*** MESSAGE CONTENTS hold/EEEE55 ***
Received: by mx.example (Postfix, from userid 200021)
";
        let mut found = Programs::default();
        headers.lines().for_each(|line| found.line(line));
        let users = [("AAAA11", 20002), ("BBBB22", 20001), ("EEEE55", 200021)];
        assert_eq!(found.users, users.map(|(id, u)| (id.to_owned(), u)).into());
        for other in [
            "Received: by a b (Postfix, from userid 20002)",
            "Received: by mx.example (Postfix, from userid 20002) by x",
            "Received: from mx.example (Postfix, from userid 20002)",
        ] {
            assert_eq!(program_user(other), None, "{other}");
        }
    }

    #[test]
    fn a_message_of_an_account_that_is_still_held_stays() {
        let of = |uids: &[u32], kept_uids: &[u32]| Held {
            uids: uids.into(),
            kept_uids: kept_uids.into(),
            ..Held::default()
        };
        // The hold of a domain or mailbox, while the account 20002 is held too.
        let domain = of(&[], &[20002]);
        assert!(domain.asks_user(true) && !domain.asks_user(false));
        assert!(domain.takes(true, None) && domain.takes(true, Some(20001)));
        assert!(!domain.takes(true, Some(20002)) && !domain.takes(false, None));
        // The hold of the account 20001: its programs' mail is its own under any sender.
        let account = of(&[20001], &[20002]);
        assert!(account.asks_user(true) && account.asks_user(false));
        assert!(account.takes(false, Some(20001)) && !account.takes(true, Some(20002)));
        assert!(!of(&[], &[]).asks_user(true));
    }

    #[test]
    fn senders_must_be_plain_addresses_or_domains() {
        assert!(is_sender("ann@shop.test") && is_sender("shop.test"));
        for bad in ["", "-oQ", "@x", "a@b@c", "Ann@shop.test", "a b", "a\n@b"] {
            assert!(!is_sender(bad), "{bad}");
        }
    }
}
