//! Held outgoing mail of senders over their sending limit: the messages Postfix keeps in its
//! hold queue for those senders are released or deleted one queue id at a time, then the queue
//! is read again, so the caller learns how many are still held.

use std::path::Path;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};

use crate::error::{host_gated, xpanel_err};
use crate::executor::LinuxHostExecutor;
use crate::mail_queue::{POSTQUEUE, POSTSUPER, is_queue_id};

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

/// The fixed argv that releases (`-H`) or deletes (`-d`, from the hold queue only) one message.
pub fn action_argv(action: &str, queue_id: &str) -> Result<Vec<String>> {
    if !is_queue_id(queue_id) {
        return Err(xpanel_err(ErrorCode::Validation, "invalid queue id"));
    }
    let mut argv = match action {
        "release" => vec![POSTSUPER.to_owned(), "-H".to_owned()],
        "delete" => vec![POSTSUPER.to_owned(), "-d".to_owned()],
        _ => return Err(xpanel_err(ErrorCode::Validation, "unsupported action")),
    };
    argv.push(queue_id.to_owned());
    if action == "delete" {
        argv.push("hold".to_owned());
    }
    Ok(argv)
}

/// Queue ids of held messages whose envelope sender is one of `senders` (an address) or at one
/// of them (a domain), read from `postqueue -j` output.
pub fn held_ids(postqueue_json: &str, senders: &[String]) -> Vec<String> {
    postqueue_json
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .filter(|m| m["queue_name"] == "hold")
        .filter(|m| {
            let sender = m["sender"].as_str().unwrap_or("").to_ascii_lowercase();
            let domain = sender.rsplit_once('@').map_or("", |(_, d)| d);
            senders.iter().any(|s| *s == sender || *s == domain)
        })
        .filter_map(|m| m["queue_id"].as_str().map(str::to_owned))
        .collect()
}

async fn read_held(executor: &LinuxHostExecutor, senders: &[String]) -> Result<Vec<String>> {
    let res = executor
        .run_command(&[POSTQUEUE.to_owned(), "-j".to_owned()])
        .await?;
    if !res.ok {
        return Err(xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the mail queue could not be read",
        ));
    }
    Ok(held_ids(&res.stdout, senders))
}

/// Releases or deletes every held message of `senders`, then reads the queue back.
/// `matched` counts the messages found, `remaining` those still held afterwards.
pub async fn act_on_held(
    executor: &LinuxHostExecutor,
    senders: &[String],
    action: &str,
) -> Result<Value> {
    if !matches!(action, "release" | "delete")
        || senders.is_empty()
        || senders.len() > MAX_SENDERS
        || !senders.iter().all(|s| is_sender(s))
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
    let ids = read_held(executor, senders).await?;
    for id in &ids {
        // A malformed id is left alone and stays counted below as still held.
        if let Ok(argv) = action_argv(action, id) {
            executor.run_command(&argv).await?;
        }
    }
    let remaining = read_held(executor, senders).await?.len();
    Ok(json!({ "action": action, "matched": ids.len(), "remaining": remaining }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_ids_are_checked_and_argv_is_fixed() {
        assert_eq!(
            action_argv("release", "3F2A1B9C0D").unwrap(),
            ["/usr/sbin/postsuper", "-H", "3F2A1B9C0D"]
        );
        assert_eq!(
            action_argv("delete", "4XbQkL2mZ9z").unwrap(),
            ["/usr/sbin/postsuper", "-d", "4XbQkL2mZ9z", "hold"]
        );
        for bad in [
            "",
            "ALL",
            "-",
            "-d",
            "ABC12",
            "abcdef",
            "3F2A1B9C0D*",
            "../hold",
            "3F2A 1B9C0D",
            "3F2A1B9C0D3F2A1B9C0D3",
        ] {
            assert!(action_argv("release", bad).is_err(), "{bad}");
        }
        assert!(action_argv("hold", "3F2A1B9C0D").is_err());
        assert!(action_argv("requeue", "3F2A1B9C0D").is_err());
    }

    #[test]
    fn only_held_messages_of_the_senders_match() {
        let queue = [
            r#"{"queue_name":"hold","queue_id":"AAAA11","sender":"Ann@Shop.test"}"#,
            r#"{"queue_name":"hold","queue_id":"BBBB22","sender":"bob@other.test"}"#,
            r#"{"queue_name":"deferred","queue_id":"CCCC33","sender":"ann@shop.test"}"#,
            r#"{"queue_name":"hold","queue_id":"DDDD44","sender":"news@bulk.test"}"#,
            r#"{"queue_name":"hold","queue_id":"EEEE55","sender":"x@notbulk.test"}"#,
            "not json",
        ]
        .join("\n");
        let senders = ["ann@shop.test".to_owned(), "bulk.test".to_owned()];
        assert_eq!(held_ids(&queue, &senders), ["AAAA11", "DDDD44"]);
    }

    #[test]
    fn senders_must_be_plain_addresses_or_domains() {
        assert!(is_sender("ann@shop.test") && is_sender("shop.test"));
        for bad in ["", "-oQ", "@x", "a@b@c", "Ann@shop.test", "a b", "a\n@b"] {
            assert!(!is_sender(bad), "{bad}");
        }
    }
}
