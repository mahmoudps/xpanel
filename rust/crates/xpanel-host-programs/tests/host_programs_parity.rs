use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hyper::body::{Body, Bytes, Frame};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::convert::Infallible;
use std::fs;
use std::io::Cursor;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use time::{Date, Month, OffsetDateTime, Time};
use tokio::net::TcpListener;
use xpanel_host_programs::boxtrapper::{self, MAX_LOG_BYTES};
use xpanel_host_programs::host_task::{
    self, HostTaskOptions, HostTaskTrigger, LOG_MAX, RECORDS_MAX,
};
use xpanel_host_programs::list_gate::{self, NOTICE_BUDGET_MS};
use xpanel_host_programs::mime::{
    Rule, RuleField, addresses, decode_words, parse_head, parse_rule, wildcard,
};
use xpanel_host_programs::sendmail::{SendmailInput, SendmailRunner};

struct TempDir {
    path: PathBuf,
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("{prefix}{}-{seq}", std::process::id()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Clone, Debug)]
struct SentMail {
    args: Vec<String>,
    text: String,
}

struct MockSendmail {
    mail: Vec<SentMail>,
    sending: bool,
}

impl MockSendmail {
    fn new() -> Self {
        Self {
            mail: Vec::new(),
            sending: true,
        }
    }
}

impl SendmailRunner for MockSendmail {
    fn send(&mut self, args: &[String], input: SendmailInput<'_>) -> bool {
        if !self.sending {
            return false;
        }
        let text = match input {
            SendmailInput::Text(s) => s.to_string(),
            SendmailInput::File(p) => fs::read_to_string(p).unwrap_or_default(),
        };
        self.mail.push(SentMail {
            args: args.to_vec(),
            text,
        });
        true
    }
}

fn utc(year: i32, month: Month, day: u8, hour: u8, min: u8, sec: u8) -> OffsetDateTime {
    OffsetDateTime::new_utc(
        Date::from_calendar_date(year, month, day).unwrap(),
        Time::from_hms(hour, min, sec).unwrap(),
    )
}

fn fixed_now() -> OffsetDateTime {
    utc(2026, Month::November, 7, 10, 0, 0)
}

fn bt_templates() -> Value {
    let mut map = serde_json::Map::new();
    for kind in ["verify", "released", "failed", "deny"] {
        map.insert(
            kind.to_string(),
            json!({
                "subject": format!("{kind} {{token}}"),
                "body": format!("{kind} {{sender}} {{subject}}"),
            }),
        );
    }
    Value::Object(map)
}

fn write_bt_rules(rules_path: &Path, store: &Path, extra: Value) {
    let mut base = json!({
        "mailbox": "me@hosted.test",
        "store": store.to_string_lossy(),
        "extraAddresses": ["alias@hosted.test"],
        "displayName": "",
        "retentionDays": 15,
        "spamBypass": null,
        "autoAllowSent": true,
        "allowByAssociation": true,
        "dailyNotices": 100,
        "templates": bt_templates(),
    });
    if let (Some(base_obj), Some(extra_obj)) = (base.as_object_mut(), extra.as_object()) {
        for (k, v) in extra_obj {
            base_obj.insert(k.clone(), v.clone());
        }
    }
    fs::write(rules_path, serde_json::to_string(&base).unwrap()).unwrap();
}

fn bt_message(from: &str, subject: &str, extra: &str) -> String {
    format!("From: Someone <{from}>\nTo: me@hosted.test\nSubject: {subject}\n{extra}\nbody\n")
}

fn bt_deliver(
    rules_path: &Path,
    raw: &str,
    sender: &str,
    sendmail: &mut dyn SendmailRunner,
    at: OffsetDateTime,
) -> Result<String, Box<dyn std::error::Error>> {
    let mut env = HashMap::new();
    env.insert("SENDER".to_string(), sender.to_string());
    let mut cursor = Cursor::new(raw.as_bytes());
    boxtrapper::run_main(
        &["filter".into(), rules_path.to_string_lossy().into_owned()],
        &mut cursor,
        &env,
        sendmail,
        at,
    )
}

fn bt_held(store: &Path) -> Vec<String> {
    let day = store.join("queue").join("20261107");
    if !day.exists() {
        return Vec::new();
    }
    fs::read_dir(day)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.ends_with(".eml"))
        .collect()
}

fn bt_list(store: &Path, name: &str) -> String {
    fs::read_to_string(store.join(format!("{name}.txt"))).unwrap_or_default()
}

fn bt_review(argv: &[&str], sendmail: &mut dyn SendmailRunner) -> Value {
    let args: Vec<String> = argv.iter().map(|s| (*s).to_string()).collect();
    let mut empty = Cursor::new(b"");
    let out = boxtrapper::run_main(&args, &mut empty, &HashMap::new(), sendmail, fixed_now())
        .expect("boxtrapper review command should succeed");
    serde_json::from_str(&out).expect("valid JSON")
}

fn extract_bt_token(mail_text: &str) -> String {
    let idx = mail_text.find("verify ").expect("verify token in notice");
    mail_text[idx + 7..idx + 7 + 41].to_string()
}

#[test]
fn a_store_file_that_is_a_pipe_or_too_large_is_refused_at_once() {
    use xpanel_host_programs::sendmail::{open_file, read_text};
    let dir = TempDir::new("xp-store-");
    let pipe = dir.path().join("allow.txt");
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.unwrap().success());
    assert!(open_file(&pipe).is_err());
    let text = dir.path().join("deny.txt");
    fs::write(&text, "from a\n").unwrap();
    assert_eq!(read_text(&text, 7).unwrap(), "from a\n");
    assert!(read_text(&text, 6).is_err());
}

#[test]
fn boxtrapper_parses_rules_globs_addresses_and_encoded_subjects() {
    assert_eq!(
        parse_rule("from *@Example.com"),
        Some(Rule {
            field: RuleField::From,
            pattern: "*@example.com".into()
        })
    );
    assert_eq!(
        parse_rule("Subject invoice *"),
        Some(Rule {
            field: RuleField::Subject,
            pattern: "invoice *".into()
        })
    );
    assert_eq!(
        parse_rule("a@example.com"),
        Some(Rule {
            field: RuleField::From,
            pattern: "a@example.com".into()
        })
    );
    assert_eq!(parse_rule("two words"), None);
    assert!(wildcard("*@example.com", "a@example.com"));
    assert!(wildcard("a?c", "abc"));
    assert!(!wildcard("*@example.com", "a@example.org"));
    assert!(!wildcard("*a*a*a*a*a*a*a*a*b", &"a".repeat(300)));
    assert_eq!(
        addresses("\"Doe, J\" <J@Example.com>, b@example.org (B), not an address"),
        vec!["j@example.com", "b@example.org"]
    );
    assert_eq!(decode_words("=?UTF-8?B?2YXYsdit2KjYpw==?="), "مرحبا");
    let head = parse_head(b"Subject: a\r\n b\r\n\r\nIgnored: x\r\n");
    assert_eq!(head.get("subject").unwrap(), &vec!["a b".to_string()]);
}

#[test]
fn boxtrapper_queues_unknown_sender_challenges_once_per_day_and_releases_on_token() {
    let dir = TempDir::new("bt-");
    let store = dir.path().join("box").join("boxtrapper");
    let rules_path = dir.path().join("rules.json");
    fs::create_dir_all(dir.path().join("box")).unwrap();
    write_bt_rules(&rules_path, &store, json!({}));
    let mut sm = MockSendmail::new();

    assert_eq!(
        bt_deliver(
            &rules_path,
            &bt_message("stranger@example.com", "Hello", ""),
            "stranger@example.com",
            &mut sm,
            fixed_now()
        )
        .unwrap(),
        "hold"
    );
    assert_eq!(bt_held(&store).len(), 1);
    assert_eq!(sm.mail.len(), 1);
    assert_eq!(
        sm.mail[0].args,
        vec!["-i", "-f", "<>", "--", "stranger@example.com"]
    );
    assert!(sm.mail[0].text.contains("Auto-Submitted: auto-replied"));

    assert_eq!(
        bt_deliver(
            &rules_path,
            &bt_message("stranger@example.com", "Second", ""),
            "stranger@example.com",
            &mut sm,
            fixed_now()
        )
        .unwrap(),
        "hold"
    );
    assert_eq!(bt_held(&store).len(), 2);
    assert_eq!(sm.mail.len(), 1);

    let tok = extract_bt_token(&sm.mail[0].text);
    let reply_b64 = STANDARD.encode(format!("Re: verify#{tok}"));
    assert_eq!(
        bt_deliver(
            &rules_path,
            &bt_message(
                "stranger@example.com",
                &format!("=?UTF-8?B?{reply_b64}?="),
                ""
            ),
            "stranger@example.com",
            &mut sm,
            fixed_now()
        )
        .unwrap(),
        "hold"
    );
    assert_eq!(bt_held(&store).len(), 0);
    assert_eq!(bt_list(&store, "allow"), "from stranger@example.com\n");

    let released: Vec<SentMail> = sm
        .mail
        .iter()
        .filter(|m| m.args.last().map(String::as_str) == Some("me@hosted.test"))
        .cloned()
        .collect();
    assert_eq!(released.len(), 2);
    assert_eq!(
        released[0].args,
        vec!["-i", "-f", "stranger@example.com", "--", "me@hosted.test"]
    );
    assert!(sm.mail.last().unwrap().text.contains("released"));

    let release_line = released[0]
        .text
        .lines()
        .find(|l| l.starts_with("X-BoxTrapper-Release: "))
        .unwrap();
    let release_id = release_line.trim_start_matches("X-BoxTrapper-Release: ");
    assert!(store.join("pass").join(release_id).exists());
    assert_eq!(
        bt_deliver(
            &rules_path,
            &released[0].text,
            "stranger@example.com",
            &mut sm,
            fixed_now()
        )
        .unwrap(),
        "allow"
    );
    assert!(!store.join("pass").join(release_id).exists());
    assert_eq!(
        bt_deliver(
            &rules_path,
            &bt_message("stranger@example.com", "Third", ""),
            "stranger@example.com",
            &mut sm,
            fixed_now()
        )
        .unwrap(),
        "allow"
    );
}

#[test]
fn boxtrapper_wrong_token_and_auto_reply_and_precedence() {
    let dir = TempDir::new("bt-");
    let store = dir.path().join("box").join("boxtrapper");
    let rules_path = dir.path().join("rules.json");
    fs::create_dir_all(dir.path().join("box")).unwrap();
    write_bt_rules(&rules_path, &store, json!({}));
    let mut sm = MockSendmail::new();

    bt_deliver(
        &rules_path,
        &bt_message("stranger@example.com", "Hello", ""),
        "stranger@example.com",
        &mut sm,
        fixed_now(),
    )
    .unwrap();
    let tok = extract_bt_token(&sm.mail[0].text);
    let before = sm.mail.len();

    assert_eq!(
        bt_deliver(
            &rules_path,
            &bt_message("other@example.com", &format!("Re: verify#{tok}"), ""),
            "other@example.com",
            &mut sm,
            fixed_now()
        )
        .unwrap(),
        "hold"
    );
    assert_eq!(bt_held(&store).len(), 1);
    assert_eq!(sm.mail.len(), before + 1);
    assert!(sm.mail.last().unwrap().text.contains("failed"));
    assert_eq!(bt_list(&store, "allow"), "");

    assert_eq!(
        bt_deliver(
            &rules_path,
            &bt_message(
                "stranger@example.com",
                &format!("Re: verify#{tok}"),
                "Auto-Submitted: auto-replied\n"
            ),
            "stranger@example.com",
            &mut sm,
            fixed_now()
        )
        .unwrap(),
        "hold"
    );
    assert_eq!(bt_list(&store, "allow"), "");
    assert_eq!(bt_held(&store).len(), 2);
}

#[test]
fn boxtrapper_ignore_beats_allow_and_deny_notifies_and_beats_allow() {
    let dir = TempDir::new("bt-");
    let store = dir.path().join("box").join("boxtrapper");
    let rules_path = dir.path().join("rules.json");
    fs::create_dir_all(&store).unwrap();
    write_bt_rules(&rules_path, &store, json!({}));
    fs::write(
        store.join("allow.txt"),
        "from both@example.com\nfrom denied@example.com\n",
    )
    .unwrap();
    fs::write(store.join("ignore.txt"), "from both@example.com\n").unwrap();
    fs::write(
        store.join("deny.txt"),
        "from *@denied.example\nfrom denied@example.com\n",
    )
    .unwrap();
    let mut sm = MockSendmail::new();

    assert_eq!(
        bt_deliver(
            &rules_path,
            &bt_message("both@example.com", "Hello", ""),
            "both@example.com",
            &mut sm,
            fixed_now()
        )
        .unwrap(),
        "hold"
    );
    assert_eq!(sm.mail.len(), 0);
    assert_eq!(bt_held(&store).len(), 0);

    assert_eq!(
        bt_deliver(
            &rules_path,
            &bt_message("denied@example.com", "Hello", ""),
            "denied@example.com",
            &mut sm,
            fixed_now()
        )
        .unwrap(),
        "hold"
    );
    assert_eq!(sm.mail.len(), 1);
    assert!(sm.mail[0].text.contains("deny denied@example.com"));
    assert_eq!(bt_held(&store).len(), 0);
}

#[test]
fn boxtrapper_quiet_holds_extra_address_daily_cap_spam_score_sent_assoc_purge() {
    let dir = TempDir::new("bt-");
    let store = dir.path().join("box").join("boxtrapper");
    let rules_path = dir.path().join("rules.json");
    fs::create_dir_all(dir.path().join("box")).unwrap();
    write_bt_rules(&rules_path, &store, json!({}));
    let mut sm = MockSendmail::new();

    for (raw, sender) in [
        (
            bt_message("list@example.com", "News", "List-Id: <news.example.com>\n"),
            "list@example.com",
        ),
        (
            bt_message("bulk@example.com", "Sale", "Precedence: bulk\n"),
            "bulk@example.com",
        ),
        (
            bt_message(
                "robot@example.com",
                "Bot",
                "Auto-Submitted: auto-generated\n",
            ),
            "robot@example.com",
        ),
        (bt_message("bounce@example.com", "Hello", ""), ""),
        (
            bt_message("spam@example.com", "Pills", "X-Spam: Yes\n"),
            "spam@example.com",
        ),
        (
            "From: x@example.com\nTo: someone@else.test\nSubject: bcc\n\nb\n".to_string(),
            "x@example.com",
        ),
        (
            bt_message("me@hosted.test", "Forged", ""),
            "forged@example.com",
        ),
    ] {
        assert_eq!(
            bt_deliver(&rules_path, &raw, sender, &mut sm, fixed_now()).unwrap(),
            "hold"
        );
    }
    assert_eq!(sm.mail.len(), 0);
    assert_eq!(bt_held(&store).len(), 7);

    // Extra address & dailyNotices cap
    sm.mail.clear();
    write_bt_rules(&rules_path, &store, json!({ "dailyNotices": 1 }));
    bt_deliver(
        &rules_path,
        "From: a@example.com\nTo: alias@hosted.test\nSubject: s\n\nb\n",
        "a@example.com",
        &mut sm,
        fixed_now(),
    )
    .unwrap();
    bt_deliver(
        &rules_path,
        "From: b@example.com\nCc: Me <me@hosted.test>\nSubject: s\n\nb\n",
        "b@example.com",
        &mut sm,
        fixed_now(),
    )
    .unwrap();
    let dests: Vec<&str> = sm
        .mail
        .iter()
        .map(|m| m.args.last().unwrap().as_str())
        .collect();
    assert_eq!(dests, vec!["a@example.com"]);

    // Spam score bypass
    write_bt_rules(&rules_path, &store, json!({}));
    let scored_minus5 = bt_message(
        "s@example.com",
        "x",
        "X-Spam-Status: No, score=-5.0 required=5.0\n",
    );
    let scored_minus1 = bt_message(
        "s@example.com",
        "x",
        "X-Spam-Status: No, score=-1.0 required=5.0\n",
    );
    assert_eq!(
        bt_deliver(
            &rules_path,
            &scored_minus5,
            "s@example.com",
            &mut sm,
            fixed_now()
        )
        .unwrap(),
        "hold"
    );
    write_bt_rules(&rules_path, &store, json!({ "spamBypass": -2.5 }));
    assert_eq!(
        bt_deliver(
            &rules_path,
            &scored_minus1,
            "s@example.com",
            &mut sm,
            fixed_now()
        )
        .unwrap(),
        "hold"
    );
    assert_eq!(
        bt_deliver(
            &rules_path,
            &scored_minus5,
            "s@example.com",
            &mut sm,
            fixed_now()
        )
        .unwrap(),
        "allow"
    );
    assert_eq!(bt_list(&store, "allow"), "");

    // Sent folder auto-allow
    fs::create_dir_all(dir.path().join("box").join(".Sent").join("cur")).unwrap();
    fs::write(
        dir.path()
            .join("box")
            .join(".Sent")
            .join("cur")
            .join("1762500000.M1.host:2,S"),
        "To: Friend <friend@example.com>\nSubject: hi\n\nbody\n",
    )
    .unwrap();
    write_bt_rules(&rules_path, &store, json!({ "autoAllowSent": false }));
    assert_eq!(
        bt_deliver(
            &rules_path,
            &bt_message("friend@example.com", "Hello", ""),
            "friend@example.com",
            &mut sm,
            fixed_now()
        )
        .unwrap(),
        "hold"
    );
    write_bt_rules(&rules_path, &store, json!({}));
    assert_eq!(
        bt_deliver(
            &rules_path,
            &bt_message("friend@example.com", "Hello", ""),
            "friend@example.com",
            &mut sm,
            fixed_now()
        )
        .unwrap(),
        "allow"
    );
    assert_eq!(bt_list(&store, "allow"), "from friend@example.com\n");

    // Allow by association
    assert_eq!(
        bt_deliver(
            &rules_path,
            "From: friend@example.com\nTo: me@hosted.test, colleague@example.com\nCc: alias@hosted.test\nSubject: s\n\nb\n",
            "friend@example.com",
            &mut sm,
            fixed_now()
        )
        .unwrap(),
        "allow"
    );
    assert_eq!(
        bt_list(&store, "allow"),
        "from friend@example.com\nfrom colleague@example.com\n"
    );
    write_bt_rules(&rules_path, &store, json!({ "allowByAssociation": false }));
    assert_eq!(
        bt_deliver(
            &rules_path,
            "From: friend@example.com\nTo: me@hosted.test, third@example.com\nSubject: s\n\nb\n",
            "friend@example.com",
            &mut sm,
            fixed_now()
        )
        .unwrap(),
        "allow"
    );
    assert!(!bt_list(&store, "allow").contains("third@example.com"));
}

#[test]
fn boxtrapper_fails_tempfail_on_unreadable_rules_and_purges_old_days() {
    let dir = TempDir::new("bt-");
    let store = dir.path().join("box").join("boxtrapper");
    let rules_path = dir.path().join("rules.json");
    fs::create_dir_all(dir.path().join("box")).unwrap();
    let mut sm = MockSendmail::new();

    // Missing rules.json fails
    assert!(
        bt_deliver(
            &rules_path,
            &bt_message("a@example.com", "Hello", ""),
            "a@example.com",
            &mut sm,
            fixed_now()
        )
        .is_err()
    );

    write_bt_rules(&rules_path, &store, json!({}));
    // File blocking store directory fails
    fs::write(&store, "in the way").unwrap();
    assert!(
        bt_deliver(
            &rules_path,
            &bt_message("a@example.com", "Hello", ""),
            "a@example.com",
            &mut sm,
            fixed_now()
        )
        .is_err()
    );
    fs::remove_file(&store).unwrap();

    // Retention purge
    let oct1 = utc(2026, Month::October, 1, 0, 0, 0);
    bt_deliver(
        &rules_path,
        &bt_message("old@example.com", "Hello", ""),
        "old@example.com",
        &mut sm,
        oct1,
    )
    .unwrap();
    assert!(store.join("queue").join("20261001").exists());
    bt_deliver(
        &rules_path,
        &bt_message("new@example.com", "Hello", ""),
        "new@example.com",
        &mut sm,
        fixed_now(),
    )
    .unwrap();
    assert!(!store.join("queue").join("20261001").exists());
    assert!(!store.join("log").join("2026-10-01.log").exists());
    assert!(!store.join("sent").join("20261001").exists());
}

#[test]
fn boxtrapper_review_queue_message_act_log_lists_set_and_sendmail_failure() {
    let dir = TempDir::new("bt-");
    let store = dir.path().join("box").join("boxtrapper");
    let rules_path = dir.path().join("rules.json");
    fs::create_dir_all(dir.path().join("box")).unwrap();
    write_bt_rules(&rules_path, &store, json!({}));
    let mut sm = MockSendmail::new();

    bt_deliver(
        &rules_path,
        &bt_message("a@example.com", "First", ""),
        "a@example.com",
        &mut sm,
        fixed_now(),
    )
    .unwrap();
    bt_deliver(
        &rules_path,
        &bt_message("a@example.com", "=?UTF-8?B?2YXYsdit2KjYpw==?=", ""),
        "a@example.com",
        &mut sm,
        fixed_now(),
    )
    .unwrap();
    bt_deliver(
        &rules_path,
        &bt_message("b@example.com", "Other", ""),
        "b@example.com",
        &mut sm,
        fixed_now(),
    )
    .unwrap();

    let store_s = store.to_string_lossy().into_owned();
    let queue = bt_review(&["queue", &store_s, "latest"], &mut sm);
    assert_eq!(queue["day"], "2026-11-07");
    assert_eq!(queue["days"], json!([{ "day": "2026-11-07", "count": 3 }]));
    let mut subjects: Vec<String> = queue["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["subject"].as_str().unwrap().to_string())
        .collect();
    subjects.sort();
    let mut expected_subj = vec![
        "First".to_string(),
        "Other".to_string(),
        "مرحبا".to_string(),
    ];
    expected_subj.sort();
    assert_eq!(subjects, expected_subj);

    let first_id = queue["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["subject"] == "First")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let other_id = queue["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["subject"] == "Other")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let shown = bt_review(&["message", &store_s, &first_id], &mut sm);
    assert_eq!(shown["found"], true);
    assert_eq!(shown["from"], "a@example.com");
    assert_eq!(shown["truncated"], false);
    assert!(
        shown["headers"]
            .as_str()
            .unwrap()
            .contains("Subject: First")
    );
    assert!(
        !shown["headers"]
            .as_str()
            .unwrap()
            .contains("X-BoxTrapper-Release")
    );
    assert_eq!(shown["body"], "body\n");

    let missing_id = format!("20261107-{}", "a".repeat(32));
    assert_eq!(
        bt_review(&["message", &store_s, &missing_id], &mut sm),
        json!({ "found": false })
    );

    assert_eq!(
        bt_review(
            &["act", &store_s, "me@hosted.test", "allow", &first_id],
            &mut sm
        ),
        json!({ "done": 2, "failed": 0 })
    );
    assert_eq!(bt_list(&store, "allow"), "from a@example.com\n");
    assert_eq!(
        bt_review(
            &["act", &store_s, "me@hosted.test", "deny", &other_id],
            &mut sm
        ),
        json!({ "done": 1, "failed": 0 })
    );
    assert_eq!(bt_list(&store, "deny"), "from b@example.com\n");
    assert_eq!(bt_held(&store).len(), 0);

    let log_res = bt_review(&["log", &store_s, "latest"], &mut sm);
    let log_joined: String = log_res["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(log_joined.contains("challenge a@example.com First"));

    // Keeps held message when sendmail refuses it
    bt_deliver(
        &rules_path,
        &bt_message("c@example.com", "Held", ""),
        "c@example.com",
        &mut sm,
        fixed_now(),
    )
    .unwrap();
    let held_id = bt_review(&["queue", &store_s, "latest"], &mut sm)["rows"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    sm.sending = false;
    assert_eq!(
        bt_review(
            &["act", &store_s, "me@hosted.test", "deliver", &held_id],
            &mut sm
        ),
        json!({ "done": 0, "failed": 1 })
    );
    assert_eq!(bt_held(&store).len(), 1);
    assert!(!store.join("pass").join(&held_id).exists());
    sm.sending = true;

    // lists-set revision and validation
    let read = bt_review(&["lists", &store_s], &mut sm);
    let rev = read["revision"].as_str().unwrap().to_string();
    let lists_val = json!({
        "allow": ["from *@example.com"],
        "ignore": [],
        "deny": ["subject casino*"]
    });
    let b64 = STANDARD.encode(serde_json::to_string(&lists_val).unwrap());
    let saved = bt_review(&["lists-set", &store_s, &rev, &b64], &mut sm);
    assert_eq!(saved["saved"], true);
    assert_eq!(saved["lists"], lists_val);
    assert_eq!(
        bt_review(&["lists-set", &store_s, &rev, &b64], &mut sm),
        json!({ "saved": false, "reason": "lists_changed" })
    );
    let saved_rev = saved["revision"].as_str().unwrap().to_string();
    let bad_b64 = STANDARD.encode(
        serde_json::to_string(&json!({
            "allow": ["two words here"],
            "ignore": [],
            "deny": []
        }))
        .unwrap(),
    );
    assert_eq!(
        bt_review(&["lists-set", &store_s, &saved_rev, &bad_b64], &mut sm),
        json!({ "saved": false, "reason": "lists_invalid" })
    );

    // Log cap constant sanity
    assert_eq!(MAX_LOG_BYTES, 1024 * 1024);
}

// ---------------- List Gate Parity Tests ----------------

const LIST_ADDR: &str = "team@hosted.test";

fn write_lg_rules(rules_path: &Path, store: &Path, extra: Value) {
    let mut base = json!({
        "address": LIST_ADDR,
        "store": store.to_string_lossy(),
        "members": ["ann@member.test", "bob@member.test"],
        "moderators": ["mod@hosted.test"],
        "moderatedMembers": [],
        "posting": "members",
        "nonMemberAction": "hold",
        "memberAction": "hold",
        "acceptSenders": [],
        "holdSenders": [],
        "rejectSenders": [],
        "discardSenders": [],
        "maxMessageKb": 0,
        "notifyModerators": true,
        "notifySender": true,
        "retentionDays": 14,
    });
    if let (Some(base_obj), Some(extra_obj)) = (base.as_object_mut(), extra.as_object()) {
        for (k, v) in extra_obj {
            base_obj.insert(k.clone(), v.clone());
        }
    }
    fs::write(rules_path, serde_json::to_string(&base).unwrap()).unwrap();
}

fn lg_message(from: &str, subject: &str, extra: &str) -> String {
    format!(
        "Return-Path: <{from}>\nDelivered-To: rabc@hidden.invalid\nFrom: Someone <{from}>\nTo: {LIST_ADDR}\nSubject: {subject}\n{extra}\nbody line\n"
    )
}

fn lg_deliver(
    rules_path: &Path,
    raw: &str,
    sender: &str,
    sendmail: &mut dyn SendmailRunner,
    at: OffsetDateTime,
) -> Result<String, Box<dyn std::error::Error>> {
    let mut env = HashMap::new();
    env.insert("SENDER".to_string(), sender.to_string());
    let mut cursor = Cursor::new(raw.as_bytes());
    list_gate::run_main(
        &["filter".into(), rules_path.to_string_lossy().into_owned()],
        &mut cursor,
        &env,
        sendmail,
        at,
    )
}

fn lg_review(argv: &[&str], sendmail: &mut dyn SendmailRunner, at: OffsetDateTime) -> Value {
    let args: Vec<String> = argv.iter().map(|s| (*s).to_string()).collect();
    let mut empty = Cursor::new(b"");
    let out = list_gate::run_main(&args, &mut empty, &HashMap::new(), sendmail, at)
        .expect("list_gate review command should succeed");
    serde_json::from_str(&out).expect("valid JSON")
}

fn lg_queue(store: &Path, maildir: &Path, sendmail: &mut dyn SendmailRunner) -> Value {
    lg_review(
        &[
            "queue",
            &store.to_string_lossy(),
            &maildir.to_string_lossy(),
        ],
        sendmail,
        fixed_now(),
    )
}

#[test]
fn list_gate_fans_out_member_posts_and_holds_non_members() {
    let dir = TempDir::new("lg-");
    let store = dir.path().join("home").join("listgate");
    let maildir = dir.path().join("home").join("hidden");
    let rules_path = dir.path().join("rules.json");
    fs::create_dir_all(dir.path().join("home")).unwrap();
    write_lg_rules(&rules_path, &store, json!({}));
    let mut sm = MockSendmail::new();

    assert_eq!(
        lg_deliver(
            &rules_path,
            &lg_message("ANN@member.test", "Hello", ""),
            "ann@member.test",
            &mut sm,
            fixed_now()
        )
        .unwrap(),
        ""
    );
    assert_eq!(sm.mail.len(), 1);
    assert_eq!(
        sm.mail[0].args,
        vec![
            "-i",
            "-f",
            "ann@member.test",
            "--",
            "ann@member.test",
            "bob@member.test"
        ]
    );
    assert!(sm.mail[0].text.contains(
        "List-Id: <team.hosted.test>\nList-Post: <mailto:team@hosted.test>\nPrecedence: list\n"
    ));
    assert!(sm.mail[0].text.contains("From: Someone <ANN@member.test>"));
    assert!(sm.mail[0].text.contains("\n\nbody line\n"));
    for gone in ["Delivered-To", "Return-Path", "X-List-Release"] {
        assert!(!sm.mail[0].text.contains(gone));
    }
    assert!(!store.join("held").exists() || fs::read_dir(store.join("held")).unwrap().count() == 0);

    // Hold non-member, notify moderator each time and sender once a day
    sm.mail.clear();
    lg_deliver(
        &rules_path,
        &lg_message("stranger@example.com", "Hello", ""),
        "stranger@example.com",
        &mut sm,
        fixed_now(),
    )
    .unwrap();
    lg_deliver(
        &rules_path,
        &lg_message("stranger@example.com", "Again", ""),
        "stranger@example.com",
        &mut sm,
        fixed_now(),
    )
    .unwrap();
    let q = lg_queue(&store, &maildir, &mut sm);
    let pairs: Vec<(&str, &str)> = q["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["from"].as_str().unwrap(), r["reason"].as_str().unwrap()))
        .collect();
    assert_eq!(
        pairs,
        vec![
            ("stranger@example.com", "non_member"),
            ("stranger@example.com", "non_member")
        ]
    );
    let to_mod: Vec<&SentMail> = sm
        .mail
        .iter()
        .filter(|m| m.args.contains(&"mod@hosted.test".to_string()))
        .collect();
    let to_stranger: Vec<&SentMail> = sm
        .mail
        .iter()
        .filter(|m| m.args.contains(&"stranger@example.com".to_string()))
        .collect();
    assert_eq!(to_mod.len(), 2);
    assert_eq!(to_stranger.len(), 1);
    assert_eq!(
        to_mod[0].args,
        vec!["-i", "-f", "<>", "--", "mod@hosted.test"]
    );
    assert!(
        to_mod[0]
            .text
            .contains("Subject: Message held for team@hosted.test: Hello")
    );
    assert!(
        to_mod[0]
            .text
            .contains("Reason: The sender is not a member of this list.")
    );
    assert!(
        !sm.mail
            .iter()
            .any(|m| m.args.contains(&"ann@member.test".to_string()))
    );
}

#[test]
fn list_gate_switches_filters_budget_automated_loop_and_adopt() {
    let dir = TempDir::new("lg-");
    let store = dir.path().join("home").join("listgate");
    let maildir = dir.path().join("home").join("hidden");
    let rules_path = dir.path().join("rules.json");
    fs::create_dir_all(dir.path().join("home")).unwrap();
    let mut sm = MockSendmail::new();

    write_lg_rules(
        &rules_path,
        &store,
        json!({ "notifyModerators": false, "notifySender": false }),
    );
    lg_deliver(
        &rules_path,
        &lg_message("stranger@example.com", "Hello", ""),
        "stranger@example.com",
        &mut sm,
        fixed_now(),
    )
    .unwrap();
    assert!(sm.mail.is_empty());

    write_lg_rules(
        &rules_path,
        &store,
        json!({ "notifyModerators": false, "notifySender": false, "nonMemberAction": "reject" }),
    );
    lg_deliver(
        &rules_path,
        &lg_message("r@example.com", "Nope", ""),
        "r@example.com",
        &mut sm,
        fixed_now(),
    )
    .unwrap();
    assert!(
        sm.mail
            .iter()
            .find(|m| m.args.contains(&"r@example.com".to_string()))
            .unwrap()
            .text
            .contains("Subject: Your message to team@hosted.test was not delivered")
    );
    assert_eq!(lg_queue(&store, &maildir, &mut sm)["total"], 1);

    write_lg_rules(
        &rules_path,
        &store,
        json!({ "notifyModerators": false, "notifySender": false, "nonMemberAction": "discard" }),
    );
    sm.mail.clear();
    lg_deliver(
        &rules_path,
        &lg_message("d@example.com", "Hello", ""),
        "d@example.com",
        &mut sm,
        fixed_now(),
    )
    .unwrap();
    assert!(sm.mail.is_empty());
    assert_eq!(lg_queue(&store, &maildir, &mut sm)["total"], 1);

    // Order of checks: member flag, sender filters, moderated list, size limit
    write_lg_rules(
        &rules_path,
        &store,
        json!({ "moderatedMembers": ["ann@member.test"], "memberAction": "discard" }),
    );
    lg_deliver(
        &rules_path,
        &lg_message("ann@member.test", "Hello", ""),
        "ann@member.test",
        &mut sm,
        fixed_now(),
    )
    .unwrap();
    assert!(sm.mail.is_empty());

    write_lg_rules(
        &rules_path,
        &store,
        json!({
            "posting": "open",
            "acceptSenders": ["ok@*"],
            "holdSenders": ["*@hold.test"],
            "rejectSenders": ["*@reject.test"],
            "discardSenders": ["*@drop.test"],
            "notifySender": false,
            "notifyModerators": false
        }),
    );
    lg_deliver(
        &rules_path,
        &lg_message("x@hold.test", "Hello", ""),
        "x@hold.test",
        &mut sm,
        fixed_now(),
    )
    .unwrap();
    assert!(
        lg_queue(&store, &maildir, &mut sm)["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["from"] == "x@hold.test" && r["reason"] == "sender_filter")
    );
    lg_deliver(
        &rules_path,
        &lg_message("x@drop.test", "Hello", ""),
        "x@drop.test",
        &mut sm,
        fixed_now(),
    )
    .unwrap();
    assert_eq!(lg_queue(&store, &maildir, &mut sm)["total"], 2);
    lg_deliver(
        &rules_path,
        &lg_message("ok@hold.test", "Hello", ""),
        "ok@hold.test",
        &mut sm,
        fixed_now(),
    )
    .unwrap();
    assert_eq!(sm.mail.len(), 1);

    write_lg_rules(
        &rules_path,
        &store,
        json!({ "posting": "moderated", "notifyModerators": false, "notifySender": false }),
    );
    lg_deliver(
        &rules_path,
        &lg_message("ann@member.test", "Hello", ""),
        "ann@member.test",
        &mut sm,
        fixed_now(),
    )
    .unwrap();
    assert!(
        lg_queue(&store, &maildir, &mut sm)["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["reason"] == "moderated_list")
    );

    write_lg_rules(
        &rules_path,
        &store,
        json!({ "posting": "open", "maxMessageKb": 1, "notifyModerators": false, "notifySender": false }),
    );
    let big = format!(
        "{}{}",
        lg_message("ann@member.test", "Big", ""),
        "x".repeat(2000)
    );
    lg_deliver(&rules_path, &big, "ann@member.test", &mut sm, fixed_now()).unwrap();
    assert!(
        lg_queue(&store, &maildir, &mut sm)["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["reason"] == "too_large")
    );
}

#[test]
fn list_gate_notice_budget_loop_two_authors_adopt_and_moderation() {
    let dir = TempDir::new("lg-");
    let store = dir.path().join("home").join("listgate");
    let rules_path = dir.path().join("rules.json");
    fs::create_dir_all(dir.path().join("home")).unwrap();

    // Time budget test
    write_lg_rules(
        &rules_path,
        &store,
        json!({ "moderators": ["one@hosted.test", "two@hosted.test", "three@hosted.test"] }),
    );
    struct SlowSendmail {
        clock: Arc<AtomicU64>,
        mail: Vec<SentMail>,
    }
    impl SendmailRunner for SlowSendmail {
        fn send(&mut self, args: &[String], input: SendmailInput<'_>) -> bool {
            self.clock
                .fetch_add(NOTICE_BUDGET_MS + 1000, Ordering::Relaxed);
            let text = match input {
                SendmailInput::Text(s) => s.to_string(),
                SendmailInput::File(p) => fs::read_to_string(p).unwrap_or_default(),
            };
            self.mail.push(SentMail {
                args: args.to_vec(),
                text,
            });
            true
        }
    }
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let mut slow = SlowSendmail {
        clock: clock.clone(),
        mail: Vec::new(),
    };
    let mut env = HashMap::new();
    env.insert("SENDER".into(), "stranger@example.com".into());
    let raw = lg_message("stranger@example.com", "Hello", "");
    let mut cursor = Cursor::new(raw.as_bytes());
    list_gate::filter_with_clock(
        &rules_path,
        &mut cursor,
        &env,
        &mut slow,
        fixed_now(),
        &|| clock.load(Ordering::Relaxed),
    )
    .unwrap();
    let dests: Vec<&str> = slow
        .mail
        .iter()
        .map(|m| m.args.last().unwrap().as_str())
        .collect();
    assert_eq!(dests, vec!["one@hosted.test"]);

    // Fresh store for loop and two authors
    {
        let dir2 = TempDir::new("lg-loop-");
        let store2 = dir2.path().join("home").join("listgate");
        let maildir2 = dir2.path().join("home").join("hidden");
        let rules_path2 = dir2.path().join("rules.json");
        fs::create_dir_all(dir2.path().join("home")).unwrap();
        write_lg_rules(&rules_path2, &store2, json!({}));
        let mut sm = MockSendmail::new();

        lg_deliver(
            &rules_path2,
            &lg_message("ann@member.test", "Away", "Auto-Submitted: auto-replied\n"),
            "ann@member.test",
            &mut sm,
            fixed_now(),
        )
        .unwrap();
        assert_eq!(
            lg_queue(&store2, &maildir2, &mut sm)["rows"][0]["reason"],
            "automated"
        );
        lg_deliver(
            &rules_path2,
            &lg_message("ann@member.test", "Loop", "List-Id: <team.hosted.test>\n"),
            "ann@member.test",
            &mut sm,
            fixed_now(),
        )
        .unwrap();
        assert_eq!(lg_queue(&store2, &maildir2, &mut sm)["total"], 1);
        lg_deliver(
            &rules_path2,
            "From: ann@member.test, stranger@example.com\nSubject: Two\n\nx\n",
            "ann@member.test",
            &mut sm,
            fixed_now(),
        )
        .unwrap();
        assert!(
            lg_queue(&store2, &maildir2, &mut sm)["rows"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["reason"] == "non_member")
        );
    }

    // Fresh store for failed fan-out -> adopt from maildir/new
    {
        let dir2 = TempDir::new("lg-adopt-");
        let store2 = dir2.path().join("home").join("listgate");
        let maildir2 = dir2.path().join("home").join("hidden");
        let rules_path2 = dir2.path().join("rules.json");
        fs::create_dir_all(dir2.path().join("home")).unwrap();
        write_lg_rules(&rules_path2, &store2, json!({}));
        let mut sm = MockSendmail::new();

        sm.sending = false;
        let member_raw = lg_message("ann@member.test", "Hello", "");
        let err = lg_deliver(
            &rules_path2,
            &member_raw,
            "ann@member.test",
            &mut sm,
            fixed_now(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("fan_out_failed"));
        sm.sending = true;
        fs::create_dir_all(maildir2.join("new")).unwrap();
        fs::write(maildir2.join("new").join("1.host"), &member_raw).unwrap();
        let q = lg_queue(&store2, &maildir2, &mut sm);
        assert_eq!(q["rows"][0]["from"], "ann@member.test");
        assert_eq!(q["rows"][0]["reason"], "gate_failed");
        assert_eq!(fs::read_dir(maildir2.join("new")).unwrap().count(), 0);
        let shown = lg_review(
            &[
                "message",
                &store2.to_string_lossy(),
                q["rows"][0]["id"].as_str().unwrap(),
            ],
            &mut sm,
            fixed_now(),
        );
        assert_eq!(shown["found"], true);
        assert_eq!(shown["truncated"], false);
    }

    // Fresh store for approve one-time release mark, failure keeps held, reject, discard, purge
    {
        let dir2 = TempDir::new("lg-mod-");
        let store2 = dir2.path().join("home").join("listgate");
        let maildir2 = dir2.path().join("home").join("hidden");
        let rules_path2 = dir2.path().join("rules.json");
        fs::create_dir_all(dir2.path().join("home")).unwrap();
        write_lg_rules(&rules_path2, &store2, json!({}));
        let mut sm = MockSendmail::new();

        let store2_s = store2.to_string_lossy().into_owned();
        let maildir2_s = maildir2.to_string_lossy().into_owned();

        lg_deliver(
            &rules_path2,
            &lg_message("stranger@example.com", "Hello", ""),
            "stranger@example.com",
            &mut sm,
            fixed_now(),
        )
        .unwrap();
        let stranger_id = lg_queue(&store2, &maildir2, &mut sm)["rows"][0]["id"]
            .as_str()
            .unwrap()
            .to_string();
        sm.sending = false;
        assert_eq!(
            lg_review(
                &["act", &store2_s, LIST_ADDR, "approve", "-", &stranger_id],
                &mut sm,
                fixed_now()
            ),
            json!({ "done": 0, "failed": 1 })
        );
        assert_eq!(lg_queue(&store2, &maildir2, &mut sm)["total"], 1);
        assert!(!store2.join("pass").join(&stranger_id).exists());
        sm.sending = true;
        sm.mail.clear();
        assert_eq!(
            lg_review(
                &["act", &store2_s, LIST_ADDR, "approve", "-", &stranger_id],
                &mut sm,
                fixed_now()
            ),
            json!({ "done": 1, "failed": 0 })
        );
        assert_eq!(
            sm.mail[0].args,
            vec!["-i", "-f", "stranger@example.com", "--", LIST_ADDR]
        );
        let released = sm.mail[0].text.clone();
        assert!(released.starts_with(&format!("X-List-Release: {stranger_id}\n")));
        assert_eq!(lg_queue(&store2, &maildir2, &mut sm)["total"], 0);
        sm.mail.clear();
        lg_deliver(
            &rules_path2,
            &released,
            "stranger@example.com",
            &mut sm,
            fixed_now(),
        )
        .unwrap();
        assert_eq!(sm.mail.len(), 1);
        assert!(!sm.mail[0].text.contains("X-List-Release"));
        // Replay fails
        sm.mail.clear();
        lg_deliver(
            &rules_path2,
            &released,
            "stranger@example.com",
            &mut sm,
            fixed_now(),
        )
        .unwrap();
        assert_eq!(
            lg_queue(&store2, &maildir2, &mut sm)["rows"][0]["reason"],
            "non_member"
        );

        // Reject with moderator reason, discard without notice, and skip unknown ids
        let rej_id = lg_queue(&store2, &maildir2, &mut sm)["rows"][0]["id"]
            .as_str()
            .unwrap()
            .to_string();
        sm.mail.clear();
        assert_eq!(
            lg_review(
                &[
                    "act",
                    &store2_s,
                    LIST_ADDR,
                    "reject",
                    &STANDARD.encode("Off topic"),
                    &rej_id
                ],
                &mut sm,
                fixed_now()
            ),
            json!({ "done": 1, "failed": 0 })
        );
        assert!(
            sm.mail
                .iter()
                .find(|m| m.args.contains(&"stranger@example.com".to_string()))
                .unwrap()
                .text
                .contains("Off topic")
        );

        lg_deliver(
            &rules_path2,
            &lg_message("other@example.com", "Hello", ""),
            "other@example.com",
            &mut sm,
            fixed_now(),
        )
        .unwrap();
        let other_id = lg_queue(&store2, &maildir2, &mut sm)["rows"][0]["id"]
            .as_str()
            .unwrap()
            .to_string();
        sm.mail.clear();
        let unknown_id = format!("20261107-{}", "f".repeat(32));
        assert_eq!(
            lg_review(
                &[
                    "act",
                    &store2_s,
                    LIST_ADDR,
                    "discard",
                    "-",
                    &other_id,
                    &unknown_id
                ],
                &mut sm,
                fixed_now()
            ),
            json!({ "done": 1, "failed": 0 })
        );
        assert!(sm.mail.is_empty());
        assert_eq!(lg_queue(&store2, &maildir2, &mut sm)["total"], 0);

        // Purge
        assert_eq!(
            lg_review(&["purge", &store2_s, &maildir2_s], &mut sm, fixed_now()),
            json!({ "purged": true })
        );
        assert!(!store2.exists());
    }
}

// ---------------- Host Task Parity Tests ----------------

const TASK_ID: &str = "aaaaaaaaaaa1";
const TRIG_ID: &str = "bbbbbbbbbbb1";

fn sh_echo(text: &str, code: i32) -> Vec<String> {
    vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        format!("printf '%s' {text}; exit {code}"),
    ]
}

fn write_task_spec(tasks_dir: &Path, extra: Value) {
    let mut base = json!({
        "id": TASK_ID,
        "name": "Check",
        "steps": [],
        "stamped": false,
        "returns": "string",
        "alert": false,
        "retention": null,
        "triggers": [],
        "refuse": null,
    });
    if let (Some(base_obj), Some(extra_obj)) = (base.as_object_mut(), extra.as_object()) {
        for (k, v) in extra_obj {
            base_obj.insert(k.clone(), v.clone());
        }
    }
    fs::write(
        tasks_dir.join(format!("{TASK_ID}.json")),
        serde_json::to_string(&base).unwrap(),
    )
    .unwrap();
}

fn read_runs(logs_dir: &Path, id: &str) -> Vec<Value> {
    fs::read_to_string(logs_dir.join(format!("{id}.runs")))
        .unwrap()
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[tokio::test]
async fn host_task_logs_runs_triggers_types_retention_and_errors() {
    let dir = TempDir::new("xp-task-");
    let tasks = dir.path().join("tasks");
    let logs = dir.path().join("logs");
    fs::create_dir_all(&tasks).unwrap();

    // 1. Keeps output in log and records run with 0600 permissions
    write_task_spec(
        &tasks,
        json!({ "steps": [{ "argv": ["printf", "hello\\n"] }] }),
    );
    let mut opts = HostTaskOptions {
        tasks_dir: tasks.clone(),
        logs_dir: logs.clone(),
        ..Default::default()
    };
    assert_eq!(host_task::run_main(TASK_ID, &mut opts).await.unwrap(), 0);
    let log_text = fs::read_to_string(logs.join(format!("{TASK_ID}.log"))).unwrap();
    assert!(log_text.contains("hello\n"));
    let runs = read_runs(&logs, TASK_ID);
    assert_eq!(runs[0]["code"], 0);
    assert_eq!(runs[0]["result"], "ok");
    let mode = fs::metadata(logs.join(format!("{TASK_ID}.runs")))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    // 2. Include trigger fires on matching output and not otherwise
    let started: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let started_clone = started.clone();
    let mut trig_opts = HostTaskOptions {
        tasks_dir: tasks.clone(),
        logs_dir: logs.clone(),
        start: Box::new(move |unit| {
            started_clone.lock().unwrap().push(unit.to_string());
            true
        }),
        ..Default::default()
    };
    let triggers = json!([{
        "id": TRIG_ID,
        "name": "Stopped",
        "match": "include",
        "value": "stopped",
        "target": "xpanel-task-ccccccccccc1.service"
    }]);
    write_task_spec(
        &tasks,
        json!({ "steps": [{ "argv": ["printf", "service stopped\n"] }], "triggers": triggers }),
    );
    assert_eq!(
        host_task::run_main(TASK_ID, &mut trig_opts).await.unwrap(),
        0
    );
    assert_eq!(
        *started.lock().unwrap(),
        vec!["xpanel-task-ccccccccccc1.service".to_string()]
    );
    assert_eq!(
        read_runs(&logs, TASK_ID).last().unwrap()["fired"],
        json!([TRIG_ID])
    );
    write_task_spec(
        &tasks,
        json!({ "steps": [{ "argv": ["printf", "service running\n"] }], "triggers": triggers }),
    );
    assert_eq!(
        host_task::run_main(TASK_ID, &mut trig_opts).await.unwrap(),
        0
    );
    assert_eq!(started.lock().unwrap().len(), 1);
    let trig_fired: Vec<bool> = read_runs(&logs, TRIG_ID)
        .iter()
        .map(|r| r["fired"].as_bool().unwrap())
        .collect();
    assert_eq!(trig_fired, vec![true, false]);

    // 3. Fires nothing after failed run and mails when asked
    let mailed: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let mailed_clone = mailed.clone();
    let started2: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let started2_clone = started2.clone();
    let mut fail_opts = HostTaskOptions {
        tasks_dir: tasks.clone(),
        logs_dir: logs.clone(),
        sendmail: Box::new(move |text| {
            mailed_clone.lock().unwrap().push(text.to_string());
            true
        }),
        start: Box::new(move |unit| {
            started2_clone.lock().unwrap().push(unit.to_string());
            true
        }),
        ..Default::default()
    };
    write_task_spec(
        &tasks,
        json!({
            "steps": [{ "argv": sh_echo("'stopped\n'", 3) }],
            "alert": true,
            "triggers": triggers,
        }),
    );
    assert_eq!(
        host_task::run_main(TASK_ID, &mut fail_opts).await.unwrap(),
        1
    );
    assert!(started2.lock().unwrap().is_empty());
    assert!(mailed.lock().unwrap()[0].contains("Subject: xPanel task failed: Check"));
    assert_eq!(read_runs(&logs, TASK_ID).last().unwrap()["code"], 3);
    assert_eq!(
        read_runs(&logs, TASK_ID).last().unwrap()["result"],
        "failed"
    );

    // 4. TYPE_MISMATCH check
    write_task_spec(
        &tasks,
        json!({ "steps": [{ "argv": ["printf", "not a number\n"] }], "returns": "integer" }),
    );
    assert_eq!(host_task::run_main(TASK_ID, &mut opts).await.unwrap(), 1);
    assert_eq!(
        read_runs(&logs, TASK_ID).last().unwrap()["result"],
        "TYPE_MISMATCH"
    );
    assert!(
        fs::read_to_string(logs.join(format!("{TASK_ID}.log")))
            .unwrap()
            .contains("TYPE_MISMATCH: declared integer")
    );
    write_task_spec(
        &tasks,
        json!({ "steps": [{ "argv": ["printf", "noise\n42\n"] }], "returns": "integer" }),
    );
    assert_eq!(host_task::run_main(TASK_ID, &mut opts).await.unwrap(), 0);

    // 5. A step works in the folder opened for it, and not where a link of the account leads
    let home = dir.path().join("home");
    fs::create_dir_all(home.join("site")).unwrap();
    fs::write(home.join("site/page"), "").unwrap();
    std::os::unix::fs::symlink("site", home.join("same")).unwrap();
    std::os::unix::fs::symlink("/usr", home.join("out")).unwrap();
    for (name, code, said) in [
        ("site", 0, "page"),
        ("same", 0, "page"),
        ("out", 1, "a link leads out of its folder"),
    ] {
        write_task_spec(
            &tasks,
            json!({ "steps": [{ "argv": ["ls", "{folder}/"], "folder": home.join(name) }] }),
        );
        let _ = fs::remove_file(logs.join(format!("{TASK_ID}.log")));
        assert_eq!(
            host_task::run_main(TASK_ID, &mut opts).await.unwrap(),
            code,
            "{name}"
        );
        let log = fs::read_to_string(logs.join(format!("{TASK_ID}.log"))).unwrap();
        assert!(log.contains(said), "{log}");
    }

    // 6. returnResult and triggerFires helpers
    assert_eq!(host_task::return_result("float", "1.5e3"), "ok");
    assert_eq!(host_task::return_result("float", "7"), "ok");
    assert_eq!(host_task::return_result("integer", "1.5"), "TYPE_MISMATCH");
    assert_eq!(host_task::return_result("string", "x"), "ok");
    assert!(host_task::trigger_fires(
        &HostTaskTrigger {
            id: TRIG_ID.into(),
            name: "E".into(),
            match_kind: "equal".into(),
            value: "ok".into(),
            target: "u".into(),
        },
        " ok\n"
    ));
    assert!(!host_task::trigger_fires(
        &HostTaskTrigger {
            id: TRIG_ID.into(),
            name: "NE".into(),
            match_kind: "not-equal".into(),
            value: "ok".into(),
            target: "u".into(),
        },
        "ok"
    ));
    assert!(host_task::trigger_fires(
        &HostTaskTrigger {
            id: TRIG_ID.into(),
            name: "EX".into(),
            match_kind: "exclude".into(),
            value: "bad".into(),
            target: "u".into(),
        },
        "fine"
    ));

    // 6. Retention: deletes oldest copy on 4th run with keep 3
    let copies = dir.path().join("copies");
    write_task_spec(
        &tasks,
        json!({
            "stamped": true,
            "retention": { "dir": copies.to_string_lossy(), "keep": 3 },
            "steps": [{ "argv": ["/bin/sh", "-c", format!("printf x > {}/{{stamp}}.tar.zst", copies.display())] }],
        }),
    );
    for day in 1u8..=4 {
        let mut day_opts = HostTaskOptions {
            tasks_dir: tasks.clone(),
            logs_dir: logs.clone(),
            now: Box::new(move || utc(2026, Month::November, day, 0, 0, 0)),
            ..Default::default()
        };
        assert_eq!(
            host_task::run_main(TASK_ID, &mut day_opts).await.unwrap(),
            0
        );
    }
    let mut copy_names: Vec<String> = fs::read_dir(&copies)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    copy_names.sort();
    assert_eq!(
        copy_names,
        vec![
            "20261102T000000000Z.tar.zst",
            "20261103T000000000Z.tar.zst",
            "20261104T000000000Z.tar.zst",
        ]
    );
    assert_eq!(read_runs(&logs, TASK_ID).last().unwrap()["removed"], 1);

    // 7. Leaves no partial copy of failed backup and keeps good ones
    let copies2 = dir.path().join("copies2");
    fs::create_dir_all(&copies2).unwrap();
    fs::write(copies2.join("20261101T000000000Z.tar.zst"), "good").unwrap();
    write_task_spec(
        &tasks,
        json!({
            "stamped": true,
            "retention": { "dir": copies2.to_string_lossy(), "keep": 1 },
            "steps": [{ "argv": ["/bin/sh", "-c", format!("printf partial > {}/{{stamp}}.tar.zst; exit 1", copies2.display())] }],
        }),
    );
    let mut nov2_opts = HostTaskOptions {
        tasks_dir: tasks.clone(),
        logs_dir: logs.clone(),
        now: Box::new(|| utc(2026, Month::November, 2, 0, 0, 0)),
        ..Default::default()
    };
    assert_eq!(
        host_task::run_main(TASK_ID, &mut nov2_opts).await.unwrap(),
        1
    );
    let copy2_names: Vec<String> = fs::read_dir(&copies2)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    assert_eq!(copy2_names, vec!["20261101T000000000Z.tar.zst"]);

    // 8. Refused target and missing binary
    write_task_spec(&tasks, json!({ "refuse": "site_not_found" }));
    assert_eq!(host_task::run_main(TASK_ID, &mut opts).await.unwrap(), 1);
    assert!(
        fs::read_to_string(logs.join(format!("{TASK_ID}.log")))
            .unwrap()
            .contains("refused: site_not_found")
    );

    write_task_spec(
        &tasks,
        json!({ "steps": [{ "argv": ["/nonexistent/binary"] }] }),
    );
    assert_eq!(host_task::run_main(TASK_ID, &mut opts).await.unwrap(), 1);
    assert!(
        fs::read_to_string(logs.join(format!("{TASK_ID}.log")))
            .unwrap()
            .contains("could not start")
    );

    // 9. Invalid id returns 2 before touching any file
    let untouched_logs = dir.path().join("untouched_logs");
    let mut bad_opts = HostTaskOptions {
        tasks_dir: tasks.clone(),
        logs_dir: untouched_logs.clone(),
        ..Default::default()
    };
    assert_eq!(
        host_task::run_main("../etc/passwd", &mut bad_opts)
            .await
            .unwrap(),
        2
    );
    assert!(!untouched_logs.exists());

    // 10. Log rotation (> LOG_MAX) and .runs cap (> RECORDS_MAX)
    let rot_id = "rot000000001";
    write_task_spec_id(
        &tasks,
        rot_id,
        json!({ "steps": [{ "argv": ["printf", "x\n"] }] }),
    );
    fs::write(
        logs.join(format!("{rot_id}.log")),
        vec![b'a'; LOG_MAX + 100],
    )
    .unwrap();
    assert_eq!(host_task::run_main(rot_id, &mut opts).await.unwrap(), 0);
    let rotated_len = fs::metadata(logs.join(format!("{rot_id}.log")))
        .unwrap()
        .len() as usize;
    assert!(rotated_len < LOG_MAX);

    for _ in 0..(RECORDS_MAX + 5) {
        assert_eq!(host_task::run_main(rot_id, &mut opts).await.unwrap(), 0);
    }
    assert_eq!(read_runs(&logs, rot_id).len(), RECORDS_MAX);
}

fn write_task_spec_id(tasks_dir: &Path, id: &str, extra: Value) {
    let mut base = json!({
        "id": id,
        "name": "Check",
        "steps": [],
        "stamped": false,
        "returns": "string",
        "alert": false,
        "retention": null,
        "triggers": [],
        "refuse": null,
    });
    if let (Some(base_obj), Some(extra_obj)) = (base.as_object_mut(), extra.as_object()) {
        for (k, v) in extra_obj {
            base_obj.insert(k.clone(), v.clone());
        }
    }
    fs::write(
        tasks_dir.join(format!("{id}.json")),
        serde_json::to_string(&base).unwrap(),
    )
    .unwrap();
}

struct FullBytesBody(Option<Bytes>);

impl Body for FullBytesBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match self.0.take() {
            Some(bytes) => Poll::Ready(Some(Ok(Frame::data(bytes)))),
            None => Poll::Ready(None),
        }
    }
}

#[tokio::test]
async fn host_task_url_step_follows_redirects_and_handles_status() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        for _ in 0..3 {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let svc = service_fn(|req: Request<hyper::body::Incoming>| async move {
                    let resp = match req.uri().path() {
                        "/redir" => Response::builder()
                            .status(StatusCode::FOUND)
                            .header("location", "/ok")
                            .body(FullBytesBody(None))
                            .unwrap(),
                        "/ok" => Response::builder()
                            .status(StatusCode::OK)
                            .body(FullBytesBody(Some(Bytes::from_static(b"42\n"))))
                            .unwrap(),
                        _ => Response::builder()
                            .status(StatusCode::INTERNAL_SERVER_ERROR)
                            .body(FullBytesBody(Some(Bytes::from_static(b"err"))))
                            .unwrap(),
                    };
                    Ok::<_, Infallible>(resp)
                });
                let _ = http1::Builder::new().serve_connection(io, svc).await;
            });
        }
    });

    let dir = TempDir::new("xp-url-");
    let tasks = dir.path().join("tasks");
    let logs = dir.path().join("logs");
    fs::create_dir_all(&tasks).unwrap();
    let mut opts = HostTaskOptions {
        tasks_dir: tasks.clone(),
        logs_dir: logs.clone(),
        ..Default::default()
    };

    write_task_spec(
        &tasks,
        json!({
            "steps": [{ "url": format!("http://{addr}/redir") }],
            "returns": "integer"
        }),
    );
    assert_eq!(host_task::run_main(TASK_ID, &mut opts).await.unwrap(), 0);
    let log_ok = fs::read_to_string(logs.join(format!("{TASK_ID}.log"))).unwrap();
    assert!(log_ok.contains("HTTP 200\n42\n"));

    write_task_spec(
        &tasks,
        json!({ "steps": [{ "url": format!("http://{addr}/fail") }] }),
    );
    assert_eq!(host_task::run_main(TASK_ID, &mut opts).await.unwrap(), 1);
    let log_err = fs::read_to_string(logs.join(format!("{TASK_ID}.log"))).unwrap();
    assert!(log_err.contains("HTTP 500\n"));

    server.abort();
}
