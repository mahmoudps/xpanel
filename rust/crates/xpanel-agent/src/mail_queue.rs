//! The Postfix queue: `postqueue -j` read into messages and a revision, and one action on one
//! queue id at a time. A command's exit status never proves an effect: every action is followed
//! by a fresh `postqueue -j` read, and the outcome says what that read found.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};

use crate::crypto_util::sha256_hex;
use crate::error::{host_gated, xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::ports::now_iso_millis_utc;

pub const POSTQUEUE: &str = "/usr/sbin/postqueue";
pub const POSTSUPER: &str = "/usr/sbin/postsuper";
const POSTKICK: &str = "/usr/sbin/postkick";
/// showq(8) also reports maildrop; postsuper(1) does not name it, so it stays read-only.
const QUEUES: [&str; 5] = ["maildrop", "incoming", "active", "deferred", "hold"];
const ACTION_QUEUES: [&str; 4] = ["incoming", "active", "deferred", "hold"];
const ACTIONS: [&str; 5] = ["deliver", "requeue", "hold", "release", "delete"];
const MAX_MESSAGES: usize = 5000;
const MAX_RECIPIENTS: usize = 100;
const MAX_TEXT: usize = 512;
/// The listing stays well below the API's agent message cap.
const MAX_LISTING_BYTES: usize = 960 * 1024;

/// A Postfix queue id: short ids are upper-case hex; long ids (enable_long_queue_ids) use digits
/// and letters without vowels.
pub fn is_queue_id(id: &str) -> bool {
    let short = (6..=20).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b));
    let long = (10..=26).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() && !b"AEIOUaeiou".contains(&b));
    short || long
}

/// The fixed argv of one action: `postqueue -i <id>` schedules delivery, every other action is
/// `postsuper <flag> <id> <queue>`.
pub fn action_argv(action: &str, queue_id: &str, queue: &str) -> Result<Vec<String>> {
    if !is_queue_id(queue_id) || !ACTION_QUEUES.contains(&queue) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "invalid queue id or queue",
        ));
    }
    let flag = match action {
        "deliver" => return Ok(vec![POSTQUEUE.into(), "-i".into(), queue_id.into()]),
        "requeue" => "-r",
        "hold" => "-h",
        "release" => "-H",
        "delete" => "-d",
        _ => {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "unsupported queue action",
            ));
        }
    };
    Ok(vec![
        POSTSUPER.into(),
        flag.into(),
        queue_id.into(),
        queue.into(),
    ])
}

/// Envelope text is remote-controlled: control and bidi characters become spaces, length is bounded.
fn clean(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control()
                || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
            {
                ' '
            } else {
                c
            }
        })
        .take(MAX_TEXT)
        .collect()
}

fn iso_seconds(ts: i64) -> Option<String> {
    let t = time::OffsetDateTime::from_unix_timestamp(ts).ok()?;
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.000Z",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    ))
}

/// One `postqueue -j` line, or None when it does not match the documented grammar.
fn parse_line(line: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(line).ok()?;
    let queue = v["queue_name"].as_str().filter(|q| QUEUES.contains(q))?;
    let id = v["queue_id"].as_str().filter(|i| is_queue_id(i))?;
    let arrival = iso_seconds(v["arrival_time"].as_i64().filter(|t| *t >= 0)?)?;
    let size = v["message_size"].as_u64()?;
    let sender = v["sender"].as_str()?;
    let all = v["recipients"].as_array()?;
    let mut recipients = Vec::new();
    for r in all.iter().take(MAX_RECIPIENTS) {
        let reason = match &r["delay_reason"] {
            Value::Null => Value::Null,
            Value::String(s) => json!(clean(s)),
            _ => return None,
        };
        recipients.push(json!({ "address": clean(r["address"].as_str()?), "delayReason": reason }));
    }
    Some(json!({
        "queueId": id,
        "queue": queue,
        "arrivalTime": arrival,
        "sizeBytes": size,
        "sender": clean(sender),
        "recipients": recipients,
        "recipientCount": all.len(),
        "forcedExpire": v["forced_expire"].as_bool().unwrap_or(false),
    }))
}

/// The queue view from the lines of `postqueue -j`: messages (first sighting of an id wins, since
/// the queue moves while it is listed), counts per queue and a revision over the message
/// identities. `max_bytes` bounds the listed messages, not the counts.
struct Listing {
    max_bytes: usize,
    bytes: usize,
    seen: HashSet<String>,
    counts: serde_json::Map<String, Value>,
    messages: Vec<Value>,
    identity: Vec<String>,
    truncated: bool,
    malformed: bool,
}

impl Listing {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            bytes: 0,
            seen: Default::default(),
            counts: QUEUES.iter().map(|q| (q.to_string(), json!(0))).collect(),
            messages: Vec::new(),
            identity: Vec::new(),
            truncated: false,
            malformed: false,
        }
    }

    fn line(&mut self, line: &str) {
        if self.malformed || line.trim().is_empty() {
            return;
        }
        let Some(m) = parse_line(line) else {
            self.malformed = true;
            return;
        };
        let id = m["queueId"].as_str().unwrap_or_default().to_owned();
        if !self.seen.insert(id.clone()) {
            return;
        }
        let queue = m["queue"].as_str().unwrap_or_default().to_owned();
        self.counts[&queue] = json!(self.counts[&queue].as_u64().unwrap_or(0) + 1);
        self.identity.push(format!(
            "{queue} {id} {} {}",
            m["arrivalTime"].as_str().unwrap_or_default(),
            m["sizeBytes"]
        ));
        self.bytes += m.to_string().len() + 1;
        if self.messages.len() >= MAX_MESSAGES || self.bytes > self.max_bytes {
            self.truncated = true;
        } else {
            self.messages.push(m);
        }
    }

    /// `None` when a line was malformed.
    fn view(mut self) -> Option<Value> {
        self.identity.sort();
        (!self.malformed).then(|| {
            json!({
                "state": "read",
                "revision": sha256_hex(self.identity.join("\n").as_bytes()),
                "truncated": self.truncated,
                "counts": self.counts,
                "messages": self.messages,
            })
        })
    }
}

fn unavailable(reason: &str) -> Value {
    json!({
        "state": "unavailable",
        "observedAt": now_iso_millis_utc(),
        "revision": null,
        "truncated": false,
        "reason": reason,
        "counts": QUEUES.iter().map(|q| (q.to_string(), json!(0))).collect::<serde_json::Map<_, _>>(),
        "messages": [],
    })
}

async fn read(executor: &LinuxHostExecutor, max_bytes: usize) -> Value {
    read_from(executor, &[POSTQUEUE, "-j"], max_bytes).await
}

/// `None` when the command did not end well.
async fn list(executor: &LinuxHostExecutor, argv: &[&str], max_bytes: usize) -> Option<Listing> {
    let argv: Vec<String> = argv.iter().map(|a| a.to_string()).collect();
    let mut listing = Listing::new(max_bytes);
    let mut line = |line: &str| listing.line(line);
    let done = executor.run_command_lines_as(&argv, None, &mut line).await;
    done.is_ok_and(|r| r.ok).then_some(listing)
}

async fn read_from(executor: &LinuxHostExecutor, argv: &[&str], max_bytes: usize) -> Value {
    match list(executor, argv, max_bytes).await.map(Listing::view) {
        Some(Some(mut v)) => {
            v["observedAt"] = json!(now_iso_millis_utc());
            v
        }
        Some(None) => unavailable("malformed_output"),
        None => unavailable("command_failed"),
    }
}

/// The IDs of `known` that are in the queue no more; none when it was not read to its end.
pub async fn gone(executor: &LinuxHostExecutor, known: &BTreeMap<String, u32>) -> HashSet<String> {
    gone_from(executor, &[POSTQUEUE, "-j"], known).await
}

async fn gone_from(
    executor: &LinuxHostExecutor,
    argv: &[&str],
    known: &BTreeMap<String, u32>,
) -> HashSet<String> {
    let mut gone: HashSet<String> = known.keys().cloned().collect();
    // A message that moves to another queue during a listing can be missing in it, so two decide.
    // The mail log is then read up to a whole second, which has to lie after the first one.
    for pause in [1, 0] {
        match list(executor, argv, 0).await {
            Some(listing) if !listing.malformed => gone.retain(|id| !listing.seen.contains(id)),
            _ => return HashSet::new(),
        }
        tokio::time::sleep(std::time::Duration::from_secs(pause)).await;
    }
    gone
}

/// `GET /host/mail/queue`.
pub async fn listing(executor: &LinuxHostExecutor) -> Result<Value> {
    if !Path::new(POSTQUEUE).exists() {
        return Err(host_gated(
            "the Postfix queue tool /usr/sbin/postqueue is not installed on this server",
        ));
    }
    Ok(read(executor, MAX_LISTING_BYTES).await)
}

/// Where the id sits in a full read: `Some(Some(queue))`, `Some(None)` when it is gone, `None`
/// when the read failed or was cut short before the id was seen.
fn locate(view: &Value, queue_id: &str) -> Option<Option<String>> {
    if view["state"] != "read" {
        return None;
    }
    let found = view["messages"]
        .as_array()?
        .iter()
        .find(|m| m["queueId"] == queue_id)
        .and_then(|m| m["queue"].as_str().map(str::to_owned));
    match found {
        Some(q) => Some(Some(q)),
        None if view["truncated"] == true => None,
        None => Some(None),
    }
}

/// Whether the action applies to a message in `queue`.
fn eligible(action: &str, queue: &str) -> bool {
    match action {
        "deliver" => queue == "deferred",
        "release" => queue == "hold",
        "hold" => queue != "hold",
        _ => true,
    }
}

/// The outcome a fresh read proves. `deliver` only schedules delivery, so it is `attempted`.
pub fn outcome(
    action: &str,
    accepted: bool,
    expected: &str,
    after: Option<&Option<String>>,
) -> &'static str {
    let Some(after) = after else {
        return "unknown";
    };
    if !accepted {
        return "unknown";
    }
    let proven = match action {
        "delete" => after.is_none(),
        "hold" => after.as_deref() == Some("hold"),
        "release" => after.as_deref() != Some("hold"),
        "deliver" => return "attempted",
        _ => after.as_deref() != Some(expected),
    };
    if proven { "confirmed" } else { "unknown" }
}

/// `POST /host/mail/queue/action` with exactly action, queueId, queue and expectedRevision.
pub async fn act(executor: &LinuxHostExecutor, body: &Value) -> Result<Value> {
    let o = body.as_object().filter(|o| {
        o.len() == 4
            && ["action", "queueId", "queue", "expectedRevision"]
                .iter()
                .all(|k| o.contains_key(*k))
    });
    let field = |k: &str| o.and_then(|o| o[k].as_str()).unwrap_or("");
    let (action, queue_id, queue, revision) = (
        field("action"),
        field("queueId"),
        field("queue"),
        field("expectedRevision"),
    );
    if o.is_none()
        || !ACTIONS.contains(&action)
        || !is_queue_id(queue_id)
        || !ACTION_QUEUES.contains(&queue)
        || revision.len() != 64
        || !revision.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "action, queueId, queue and expectedRevision are required",
        ));
    }
    if !eligible(action, queue) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "this action does not apply to messages in the selected queue",
        ));
    }
    if !Path::new(POSTQUEUE).exists() || !Path::new(POSTSUPER).exists() {
        return Err(host_gated(
            "Postfix queue tools (/usr/sbin/postqueue, /usr/sbin/postsuper) are not installed on this server",
        ));
    }
    let unchanged = [("stateChanged", json!(false))];
    let before = locate(&read(executor, usize::MAX).await, queue_id).ok_or_else(|| {
        xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "the mail queue could not be read before the action",
            &unchanged,
        )
    })?;
    if before.is_none() && action == "delete" {
        return Err(xpanel_err_detail(
            ErrorCode::NotFound,
            "the message is not in the mail queue",
            &unchanged,
        ));
    }
    // The whole-queue revision churns on a live MTA; the precondition is this id in the queue
    // the operator saw.
    if before.as_deref() != Some(queue) {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "the message is no longer in the expected queue; reload before retrying",
            &unchanged,
        ));
    }
    let accepted = executor
        .run_command(&action_argv(action, queue_id, queue)?)
        .await
        .is_ok_and(|r| r.ok);
    let view = read(executor, usize::MAX).await;
    let after = locate(&view, queue_id);
    if !accepted && after.as_ref().is_some_and(|a| a.as_deref() == Some(queue)) {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "Postfix did not accept the queue action; the message is unchanged",
            &unchanged,
        ));
    }
    let outcome = outcome(action, accepted, queue, after.as_ref());
    Ok(json!({
        "action": action,
        "queueId": queue_id,
        "queue": queue,
        "outcome": outcome,
        "verificationRequired": outcome == "unknown",
        "after": {
            "present": after.as_ref().map(Option::is_some),
            "queue": after.flatten(),
        },
        "observedRevision": revision,
        "revision": view["revision"],
        "observedAt": view["observedAt"],
    }))
}

/// The queued messages addressed to any of `domains`: `(queue id, queue)`. A message whose
/// recipient list was cut short counts, since its other recipients may be there. `None` when
/// the read failed or was itself cut short.
pub fn queued_for(view: &Value, domains: &[String]) -> Option<Vec<(String, String)>> {
    if view["state"] != "read" || view["truncated"] == true {
        return None;
    }
    let hit = |m: &Value| {
        let listed = m["recipients"].as_array().map_or(0, Vec::len);
        m["recipientCount"].as_u64().unwrap_or(0) > listed as u64
            || m["recipients"].as_array().is_some_and(|rs| {
                rs.iter().any(|r| {
                    r["address"]
                        .as_str()
                        .and_then(|a| a.rsplit_once('@'))
                        .is_some_and(|(_, d)| domains.iter().any(|x| x.eq_ignore_ascii_case(d)))
                })
            })
    };
    Some(
        view["messages"]
            .as_array()?
            .iter()
            .filter(|m| hit(m))
            .map(|m| {
                (
                    m["queueId"].as_str().unwrap_or_default().to_owned(),
                    m["queue"].as_str().unwrap_or_default().to_owned(),
                )
            })
            .collect(),
    )
}

/// How long a live transfer's freeze waits for a delivery that already runs.
const DRAIN_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// How many of the queued messages are or may be on their way into a mailbox. After a reload the new
/// queue manager moves a message back to `incoming` while the old delivery still writes it. The
/// others wait in the queue (`waiting_domain_transport`) and follow the account to its new server.
fn in_delivery(queued: &[(String, String)]) -> usize {
    queued
        .iter()
        .filter(|(_, queue)| queue == "active" || queue == "incoming")
        .count()
}

/// Reads the messages in delivery each second until there are none or `DRAIN_WAIT` has passed, and
/// returns the last count. After a reload of Postfix messages can stay in the incoming and active
/// queues until the queue manager is woken, and one whose old delivery still ran is put off in
/// `incoming` for 60 seconds. So `wake` gets the ids in `incoming` before each further read.
async fn delivered<R, W>(read: impl Fn() -> R, wake: impl Fn(Vec<String>) -> W) -> Option<usize>
where
    R: Future<Output = Option<Vec<(String, String)>>>,
    W: Future<Output = ()>,
{
    let deadline = tokio::time::Instant::now() + DRAIN_WAIT;
    loop {
        let queued = read().await;
        let remaining = queued.as_deref().map(in_delivery);
        if remaining == Some(0) || tokio::time::Instant::now() >= deadline {
            return remaining;
        }
        let incoming = queued.into_iter().flatten();
        let incoming = incoming.filter(|(_, queue)| queue == "incoming");
        wake(incoming.map(|(id, _)| id).collect()).await;
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

/// `POST /host/mail/queue/drain` with exactly `domains`: the queue is read until no message for
/// them is being delivered or 30 seconds pass. `{ drained, remaining }`; `remaining` is null when
/// the queue could not be read.
pub async fn drain(executor: &LinuxHostExecutor, body: &Value) -> Result<Value> {
    let domains: Vec<String> = body
        .as_object()
        .filter(|o| o.len() == 1)
        .and_then(|o| o.get("domains")?.as_array())
        .filter(|d| d.len() <= 1000)
        .and_then(|d| {
            d.iter()
                .map(|v| {
                    v.as_str()
                        .filter(|n| xpanel_core::validation::validate_domain_name(n).is_ok())
                        .map(str::to_owned)
                })
                .collect()
        })
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "exactly a list of domains is required",
            )
        })?;
    // No Postfix here: nothing can be queued for the account.
    if domains.is_empty() || !Path::new(POSTQUEUE).exists() {
        return Ok(json!({ "drained": true, "remaining": 0 }));
    }
    let remaining = delivered(
        || async { queued_for(&read(executor, usize::MAX).await, &domains) },
        |incoming| async move {
            let kick = [POSTKICK, "public", "qmgr", "I"].map(str::to_owned);
            // shortcut: 100 messages for each read, more when a drain meets a longer incoming queue.
            let again = incoming.iter().take(100);
            let again = again.filter_map(|id| action_argv("deliver", id, "incoming").ok());
            for argv in again.chain([kick.to_vec()]) {
                if !executor.run_command(&argv).await.is_ok_and(|r| r.ok) {
                    tracing::warn!("the Postfix queue manager could not be woken");
                }
            }
        },
    )
    .await;
    Ok(json!({ "drained": remaining == Some(0), "remaining": remaining }))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const LISTING: &str = r#"{"queue_name":"deferred","queue_id":"3F2A1B4C5D","arrival_time":1765880000,"message_size":2048,"forced_expire":false,"sender":"info@alice.example","recipients":[{"address":"x@remote.example","delay_reason":"connect to mx.remote.example: Connection refused"}]}
{"queue_name":"hold","queue_id":"4kLmNpQrSt","arrival_time":1765880060,"message_size":512,"sender":"bulk@alice.example","recipients":[{"address":"y@remote.example"}]}
{"queue_name":"hold","queue_id":"4kLmNpQrSt","arrival_time":1765880060,"message_size":512,"sender":"bulk@alice.example","recipients":[{"address":"y@remote.example"}]}
"#;

    #[test]
    fn a_drain_waits_for_the_deliveries_to_the_account_domains_only() {
        let view = parse_queue(LISTING, usize::MAX).unwrap();
        assert_eq!(
            queued_for(&view, &["REMOTE.example".to_owned()]).unwrap(),
            [
                ("3F2A1B4C5D".to_owned(), "deferred".to_owned()),
                ("4kLmNpQrSt".to_owned(), "hold".to_owned())
            ]
        );
        assert_eq!(
            queued_for(&view, &["alice.example".to_owned()]).unwrap(),
            []
        );
        // What waits in the queue follows the account; a delivery that runs would be left behind.
        for (queue, runs) in [("deferred", 0), ("hold", 0), ("incoming", 1), ("active", 1)] {
            let queued = [("3F2A1B4C5D".to_owned(), queue.to_owned())];
            assert_eq!(in_delivery(&queued), runs, "{queue}");
        }
        let mut cut = view.clone();
        cut["truncated"] = json!(true);
        assert!(queued_for(&cut, &["remote.example".to_owned()]).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_drain_wakes_a_queue_manager_that_left_its_messages() {
        use std::cell::Cell;
        let started = tokio::time::Instant::now();
        let woken = Cell::new(0);
        // The first wake went to the queue manager that was ending.
        let queued = |queues: &[&str]| {
            let ids = queues
                .iter()
                .zip(["3F2A1B4C5D", "4F2A1B4C5D", "5F2A1B4C5D"]);
            Some(
                ids.map(|(q, id)| (id.to_owned(), (*q).to_owned()))
                    .collect(),
            )
        };
        let left = || async {
            queued(if woken.get() < 2 {
                &["active", "incoming", "deferred"]
            } else {
                &["deferred"]
            })
        };
        // Only what waits in `incoming` is tried again: the others are delivered now or wait.
        let wake = |incoming: Vec<String>| {
            assert_eq!(incoming, ["4F2A1B4C5D"]);
            woken.set(woken.get() + 1);
            async {}
        };
        assert_eq!(delivered(left, wake).await, Some(0));
        assert_eq!(started.elapsed().as_secs(), 2);
        // Nothing to wait for wakes nothing, and a delivery that goes on ends the wait.
        assert_eq!(
            delivered(|| async { queued(&[]) }, |_| async { panic!("woken") }).await,
            Some(0)
        );
        let runs = || async { queued(&["active"]) };
        assert_eq!(delivered(runs, |_| async {}).await, Some(1));
        assert_eq!(delivered(|| async { None }, |_| async {}).await, None);
        assert_eq!(started.elapsed().as_secs(), 62);
    }

    pub(crate) fn parse_queue(log: &str, max_bytes: usize) -> Option<Value> {
        let mut listing = Listing::new(max_bytes);
        log.lines().for_each(|line| listing.line(line));
        listing.view()
    }

    #[tokio::test]
    async fn a_long_queue_is_counted_in_full_and_its_list_says_that_it_is_cut() {
        let dir = crate::test_dir::TestDir::new("xpanel-mail-queue");
        let file = dir.join("queue");
        let message = LISTING.lines().next().unwrap();
        let mut one: Value = serde_json::from_str(message).unwrap();
        let queue = one["queue_name"].as_str().unwrap().to_owned();
        let log: String = (0..12_000)
            .map(|n| {
                one["queue_id"] = json!(format!("{:010X}", 0x3F_0000_0000_u64 + n));
                format!("{one}\n")
            })
            .collect();
        assert!(log.len() > crate::executor::DEFAULT_MAX_OUTPUT_BYTES);
        std::fs::write(&file, log).unwrap();
        let executor = LinuxHostExecutor::default();
        let argv = ["/bin/cat", file.to_str().unwrap()];
        let view = read_from(&executor, &argv, MAX_LISTING_BYTES).await;
        assert_eq!(
            (&view["state"], &view["truncated"]),
            (&json!("read"), &json!(true))
        );
        assert_eq!(view["counts"][&queue], 12_000);
        let shown = view["messages"].as_array().unwrap().len();
        assert!((1_000..12_000).contains(&shown), "{shown}");
    }

    #[tokio::test]
    async fn a_message_is_gone_only_when_the_whole_queue_was_read_without_it() {
        let dir = crate::test_dir::TestDir::new("xpanel-mail-queue-gone");
        let file = dir.join("queue");
        let file = file.to_str().unwrap();
        let waiting = parse_queue(LISTING, usize::MAX).unwrap()["messages"][0]["queueId"]
            .as_str()
            .unwrap()
            .to_owned();
        let known = [(waiting, 20001), ("4kGoneGone".to_owned(), 20002)].into();
        let executor = LinuxHostExecutor::default();
        std::fs::write(file, LISTING).unwrap();
        assert_eq!(
            gone_from(&executor, &["/bin/cat", file], &known).await,
            ["4kGoneGone".to_owned()].into()
        );
        // It prints the queue and then fails.
        let cut = ["/bin/cat", file, "/nonexistent"];
        assert!(gone_from(&executor, &cut, &known).await.is_empty());
        std::fs::write(file, format!("{LISTING}\n{{\"queue_name\":\"x\"}}\n")).unwrap();
        let malformed = ["/bin/cat", file];
        assert!(gone_from(&executor, &malformed, &known).await.is_empty());
    }

    #[test]
    fn listing_has_the_ui_shape_counts_and_a_stable_revision() {
        let v = parse_queue(LISTING, usize::MAX).unwrap();
        assert_eq!(v["state"], "read");
        assert_eq!(v["counts"]["deferred"], 1);
        assert_eq!(v["counts"]["hold"], 1);
        assert_eq!(v["counts"]["maildrop"], 0);
        let m = &v["messages"][0];
        for key in [
            "queueId",
            "queue",
            "arrivalTime",
            "sizeBytes",
            "sender",
            "recipients",
            "recipientCount",
            "forcedExpire",
        ] {
            assert!(m.get(key).is_some(), "{key}");
        }
        assert_eq!(m["arrivalTime"], "2025-12-16T10:13:20.000Z");
        assert_eq!(
            v["messages"][1]["recipients"][0]["delayReason"],
            Value::Null
        );
        assert_eq!(v["revision"].as_str().unwrap().len(), 64);
        assert_eq!(v, parse_queue(LISTING, usize::MAX).unwrap());
        assert!(parse_queue("{\"queue_name\":\"x\"}", usize::MAX).is_none());
    }

    #[test]
    fn action_argv_is_fixed_and_validated() {
        assert_eq!(
            action_argv("deliver", "3F2A1B4C5D", "deferred").unwrap(),
            [POSTQUEUE, "-i", "3F2A1B4C5D"]
        );
        assert_eq!(
            action_argv("delete", "4kLmNpQrSt", "hold").unwrap(),
            [POSTSUPER, "-d", "4kLmNpQrSt", "hold"]
        );
        assert_eq!(
            action_argv("release", "3F2A1B4C5D", "hold").unwrap(),
            [POSTSUPER, "-H", "3F2A1B4C5D", "hold"]
        );
        for (a, id, q) in [
            ("delete", "ALL", "hold"),
            ("delete", "-", "hold"),
            ("delete", "3F2A1B4C5D", "maildrop"),
            ("flush", "3F2A1B4C5D", "deferred"),
            ("hold", "aeiouaeiouae", "active"),
        ] {
            assert!(action_argv(a, id, q).is_err(), "{a} {id} {q}");
        }
    }

    #[test]
    fn outcome_comes_from_the_readback() {
        let gone: Option<String> = None;
        let held = Some("hold".to_owned());
        let deferred = Some("deferred".to_owned());
        assert_eq!(
            outcome("delete", true, "deferred", Some(&gone)),
            "confirmed"
        );
        assert_eq!(
            outcome("delete", true, "deferred", Some(&deferred)),
            "unknown"
        );
        assert_eq!(outcome("hold", true, "deferred", Some(&held)), "confirmed");
        assert_eq!(
            outcome("release", true, "hold", Some(&deferred)),
            "confirmed"
        );
        assert_eq!(
            outcome("deliver", true, "deferred", Some(&deferred)),
            "attempted"
        );
        assert_eq!(outcome("requeue", true, "deferred", None), "unknown");
        assert_eq!(outcome("hold", false, "deferred", Some(&held)), "unknown");
        assert!(eligible("deliver", "deferred") && !eligible("deliver", "hold"));
        assert!(!eligible("release", "deferred") && !eligible("hold", "hold"));
    }
}
