//! Root's outbound integrations: signed webhook posts to the saved endpoints and errors to the
//! saved error reporting DSN, as real events (`server_events`) and as tests. All leave through
//! the alerts' pinned HTTPS egress (`AlertTransport`), so the signing secret and DSN key travel
//! only in the curl config on standard input.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};
use xpanel_core::{ErrorCode, Result};
use xpanel_state::integrations::{
    ERROR_REPORTING_FILE, MAX_WEBHOOK_DELIVERIES, MIN_WEBHOOK_SECRET, WEBHOOK_DELIVERIES_FILE,
    WEBHOOK_SECRETS_FILE, WEBHOOKS_FILE, parse_dsn, parse_error_reporting, parse_webhooks,
    subscribers,
};

use crate::alerts::{AlertTransport, BACKOFF_SECS, MAX_ATTEMPTS, SendError, webhook_signature};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::server_health::iso_millis;
use crate::state_store::{atomic_write_json, read_json_if_exists};

const TEST_EVENT: &str = "account.created";

/// Held for a read and write of the delivery log, never while a delivery is on its way.
static DELIVERIES_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn delivered(status: u16) -> bool {
    (200..300).contains(&status)
}

fn refused(message: &str, reason: &str, status: Option<u16>) -> xpanel_core::XpanelError {
    xpanel_err_detail(
        ErrorCode::PreconditionFailed,
        message,
        &[
            ("reason", json!(reason)),
            ("status", json!(status)),
            ("stateChanged", json!(false)),
        ],
    )
}

fn secret_of<'a>(secrets: &'a Value, id: &str) -> Option<&'a str> {
    secrets[id]
        .as_str()
        .filter(|s| s.len() >= MIN_WEBHOOK_SECRET)
}

fn read_deliveries(server_dir: &Path) -> Vec<Value> {
    read_json_if_exists(&server_dir.join(WEBHOOK_DELIVERIES_FILE))
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Keeps every delivery still to be sent and the newest of the finished ones.
fn write_deliveries(server_dir: &Path, mut log: Vec<Value>) -> Result<()> {
    let mut excess = log.len().saturating_sub(MAX_WEBHOOK_DELIVERIES);
    log.retain(|r| {
        let old = excess > 0 && r["state"] != "pending";
        excess -= usize::from(old);
        !old
    });
    atomic_write_json(&server_dir.join(WEBHOOK_DELIVERIES_FILE), &log, 0o640)
}

/// One attempt of one delivery: its HTTP status, or why there was none.
struct Attempt {
    status: Option<u16>,
    error: Option<&'static str>,
}

impl Attempt {
    fn ok(&self) -> bool {
        self.status.is_some_and(delivered)
    }

    fn record(&self, number: usize, at: &str) -> Value {
        let outcome = if self.ok() { "delivered" } else { "failed" };
        json!({ "attempt": number, "at": at, "outcome": outcome, "status": self.status, "error": self.error })
    }
}

/// Posts one signed delivery to a saved endpoint.
async fn post_signed<T: AlertTransport>(
    transport: &T,
    url: &str,
    secret: &str,
    (event, delivery_id, body): (&str, &str, &str),
    now: OffsetDateTime,
) -> Attempt {
    let Some(signature) = webhook_signature(secret, now.unix_timestamp(), body) else {
        return Attempt {
            status: None,
            error: Some("secret_missing"),
        };
    };
    let headers = [
        ("content-type".to_owned(), "application/json".to_owned()),
        ("x-xpanel-signature".to_owned(), signature),
        ("x-xpanel-event".to_owned(), event.to_owned()),
        ("x-xpanel-delivery".to_owned(), delivery_id.to_owned()),
    ];
    match transport.post(url, body.as_bytes(), &headers).await {
        Ok((status, _)) => Attempt {
            status: Some(status),
            error: None,
        },
        Err((code, status)) => Attempt {
            status,
            error: Some(code),
        },
    }
}

/// `POST /host/integrations/test`: one signed delivery of a test `account.created` event to the
/// saved endpoint `id`, recorded in the bounded delivery log.
pub async fn test_webhook<T: AlertTransport>(
    server_dir: &Path,
    id: &str,
    transport: &T,
    now: OffsetDateTime,
) -> Result<Value> {
    let saved: Option<Value> = read_json_if_exists(&server_dir.join(WEBHOOKS_FILE))?;
    let endpoints = saved.as_ref().and_then(parse_webhooks).ok_or_else(|| {
        xpanel_err(
            ErrorCode::NotFound,
            "the webhook endpoint is not registered",
        )
    })?;
    let endpoint = endpoints.iter().find(|e| e["id"] == id).ok_or_else(|| {
        xpanel_err(
            ErrorCode::NotFound,
            "the webhook endpoint is not registered",
        )
    })?;
    let secrets: Value =
        read_json_if_exists(&server_dir.join(WEBHOOK_SECRETS_FILE))?.unwrap_or(Value::Null);
    let secret = secret_of(&secrets, id).ok_or_else(|| {
        refused(
            "the endpoint has no signing secret; save it again to generate one",
            "secret_missing",
            None,
        )
    })?;
    let at = iso_millis(now);
    let delivery_id = format!("whd_test_{:x}", now.unix_timestamp_nanos() / 1_000_000);
    let body = json!({ "event": TEST_EVENT, "test": true, "at": at }).to_string();
    let url = endpoint["url"].as_str().unwrap_or_default();
    let message = (TEST_EVENT, delivery_id.as_str(), body.as_str());
    let attempt = post_signed(transport, url, secret, message, now).await;
    let state = if attempt.ok() { "delivered" } else { "failed" };
    {
        let _guard = DELIVERIES_LOCK.lock().await;
        let mut log = read_deliveries(server_dir);
        log.push(json!({
            "id": delivery_id, "endpointId": id, "event": TEST_EVENT, "createdAt": at, "state": state,
            "attempts": [attempt.record(1, &at)],
        }));
        write_deliveries(server_dir, log)?;
    }
    if !attempt.ok() {
        return Err(refused(
            "the endpoint did not accept the test delivery",
            attempt.error.unwrap_or("delivery_failed"),
            attempt.status,
        ));
    }
    Ok(json!({
        "delivery": { "id": delivery_id, "endpointId": id, "event": TEST_EVENT, "state": state, "attempts": 1, "lastStatus": attempt.status },
    }))
}

/// Puts one event in the delivery log for each active endpoint that asked for it; the next
/// `deliver_webhooks` sends it.
pub async fn queue_webhooks(
    server_dir: &Path,
    event: &str,
    data: Value,
    now: OffsetDateTime,
) -> Result<usize> {
    let saved: Option<Value> = read_json_if_exists(&server_dir.join(WEBHOOKS_FILE))?;
    let to = subscribers(saved.as_ref(), event);
    if to.is_empty() {
        return Ok(0);
    }
    let at = iso_millis(now);
    let body = json!({ "event": event, "at": at, "data": data }).to_string();
    let _guard = DELIVERIES_LOCK.lock().await;
    let mut log = read_deliveries(server_dir);
    log.extend(to.iter().map(|(id, _)| {
        json!({
            "id": format!("whd_{}", uuid::Uuid::new_v4().simple()), "endpointId": id, "event": event,
            "createdAt": at, "state": "pending", "attempts": [], "body": body, "nextAttemptAt": at,
        })
    }));
    write_deliveries(server_dir, log)?;
    Ok(to.len())
}

/// Sends the deliveries that are due and returns how many arrived. A failed one waits on the
/// alerts' backoff until `MAX_ATTEMPTS`; an endpoint that failed gets no more in this pass.
pub async fn deliver_webhooks<T: AlertTransport>(
    server_dir: &Path,
    transport: &T,
    now: OffsetDateTime,
) -> Result<usize> {
    let at = iso_millis(now);
    // The longest wait between two tries: a later time was saved while the clock ran ahead.
    let latest = iso_millis(now + Duration::seconds(BACKOFF_SECS[BACKOFF_SECS.len() - 1]));
    let due: Vec<Value> = {
        let _guard = DELIVERIES_LOCK.lock().await;
        let mut log = read_deliveries(server_dir);
        log.retain(|r| {
            r["state"] == "pending"
                && r["nextAttemptAt"]
                    .as_str()
                    .is_none_or(|t| t <= at.as_str() || t > latest.as_str())
        });
        log
    };
    if due.is_empty() {
        return Ok(0);
    }
    let saved: Option<Value> = read_json_if_exists(&server_dir.join(WEBHOOKS_FILE))?;
    let secrets: Value =
        read_json_if_exists(&server_dir.join(WEBHOOK_SECRETS_FILE))?.unwrap_or(Value::Null);
    let mut down = BTreeSet::new();
    let mut tried = Vec::new();
    for r in &due {
        let text = |key: &str| r[key].as_str().unwrap_or_default();
        let (id, endpoint, event) = (text("id"), text("endpointId"), text("event"));
        if down.contains(endpoint) {
            continue;
        }
        // An endpoint that was removed, switched off or no longer asks for the event gets nothing.
        let url = subscribers(saved.as_ref(), event)
            .into_iter()
            .find_map(|(e, url)| (e == endpoint).then_some(url));
        let (attempt, last) = match (url, secret_of(&secrets, endpoint)) {
            (Some(url), Some(secret)) => {
                let message = (event, id, text("body"));
                let attempt = post_signed(transport, &url, secret, message, now).await;
                (attempt, false)
            }
            (url, _) => {
                let error = Some(match url {
                    Some(_) => "secret_missing",
                    None => "not_subscribed",
                });
                let status = None;
                (Attempt { status, error }, true)
            }
        };
        if !attempt.ok() && !last {
            down.insert(endpoint.to_owned());
        }
        tried.push((id.to_owned(), attempt, last));
    }
    let _guard = DELIVERIES_LOCK.lock().await;
    let mut log = read_deliveries(server_dir);
    for (id, attempt, last) in &tried {
        let Some(r) = log.iter_mut().find(|r| r["id"] == **id) else {
            continue;
        };
        let done = r["attempts"].as_array().map_or(0, Vec::len) + 1;
        if let Some(attempts) = r["attempts"].as_array_mut() {
            attempts.push(attempt.record(done, &at));
        }
        if attempt.ok() || *last || done >= MAX_ATTEMPTS as usize {
            r["state"] = json!(if attempt.ok() { "delivered" } else { "failed" });
            if let Some(r) = r.as_object_mut() {
                r.remove("body");
                r.remove("nextAttemptAt");
            }
        } else {
            r["nextAttemptAt"] = json!(iso_millis(now + Duration::seconds(BACKOFF_SECS[done])));
        }
    }
    write_deliveries(server_dir, log)?;
    Ok(tried.iter().filter(|(_, attempt, _)| attempt.ok()).count())
}

/// A Sentry envelope: header line, item header line, event line.
fn envelope(
    dsn: &str,
    environment: &str,
    event_id: &str,
    at: &str,
    kind: &str,
    text: &str,
) -> String {
    let event = json!({
        "event_id": event_id, "timestamp": at, "platform": "other", "level": "error", "logger": "xpanel",
        "release": format!("xpanel@{}", xpanel_os::panel_release::version()), "environment": environment,
        "tags": { "component": "agent" },
        "exception": { "values": [{ "type": kind, "value": text }] },
    });
    [
        json!({ "event_id": event_id, "sent_at": at, "dsn": dsn }).to_string(),
        json!({ "type": "event" }).to_string(),
        event.to_string(),
    ]
    .join("\n")
        + "\n"
}

/// The saved error reporting settings with a DSN; `None` when root saved none that verifies.
fn error_reporting(server_dir: &Path) -> Result<Option<Value>> {
    let saved: Option<Value> = read_json_if_exists(&server_dir.join(ERROR_REPORTING_FILE))?;
    Ok(saved
        .as_ref()
        .and_then(parse_error_reporting)
        .filter(|c| c["dsn"].is_string()))
}

/// Posts one event to the envelope endpoint of the saved DSN and returns its status and id.
async fn post_error<T: AlertTransport>(
    transport: &T,
    config: &Value,
    (kind, text): (&str, &str),
    now: OffsetDateTime,
) -> std::result::Result<(u16, String), SendError> {
    let dsn = config["dsn"].as_str().unwrap_or_default();
    let (key, envelope_url) = parse_dsn(dsn).ok_or(("dsn_not_configured", None))?;
    let environment = config["environment"].as_str().unwrap_or("production");
    let event_id = uuid::Uuid::new_v4().simple().to_string();
    let body = envelope(dsn, environment, &event_id, &iso_millis(now), kind, text);
    let headers = [
        (
            "content-type".to_owned(),
            "application/x-sentry-envelope".to_owned(),
        ),
        (
            "x-sentry-auth".to_owned(),
            format!("Sentry sentry_version=7, sentry_client=xpanel/1, sentry_key={key}"),
        ),
    ];
    match transport
        .post(&envelope_url, body.as_bytes(), &headers)
        .await?
    {
        (status, _) if delivered(status) => Ok((status, event_id)),
        (status, _) => Err(("delivery_failed", Some(status))),
    }
}

/// `POST /host/error-reporting/test`: one synthetic event to the saved DSN's envelope endpoint.
pub async fn test_error_reporting<T: AlertTransport>(
    server_dir: &Path,
    transport: &T,
    now: OffsetDateTime,
) -> Result<Value> {
    let config = error_reporting(server_dir)?.ok_or_else(|| {
        refused(
            "save a DSN first; nothing was sent",
            "dsn_not_configured",
            None,
        )
    })?;
    let event = ("Error", "xPanel error reporting test event");
    match post_error(transport, &config, event, now).await {
        Ok((status, event_id)) => {
            Ok(json!({ "delivered": true, "status": status, "eventId": event_id }))
        }
        Err((code, status)) => Err(refused(
            "the DSN host did not accept the test event",
            code,
            status,
        )),
    }
}

/// Reports errors of this server to the saved DSN and returns how many arrived. Each is kept at
/// the saved sample rate: `draw` gives a number from 0 up to 1.
pub async fn report_errors<T: AlertTransport>(
    server_dir: &Path,
    transport: &T,
    errors: &[(String, String)],
    draw: impl Fn() -> f64,
    now: OffsetDateTime,
) -> Result<usize> {
    let Some(config) = error_reporting(server_dir)? else {
        return Ok(0);
    };
    let rate = config["sampleRate"].as_f64().unwrap_or(1.0);
    let mut arrived = 0;
    for (kind, text) in errors {
        if draw() >= rate {
            continue;
        }
        match post_error(transport, &config, (kind, text), now).await {
            Ok(_) => arrived += 1,
            Err((code, status)) => {
                tracing::warn!(code, status, "an error report did not arrive");
                // The rest would wait for the same host.
                break;
            }
        }
    }
    Ok(arrived)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::SendError;
    use std::sync::Mutex;
    use time::macros::datetime;

    /// One recorded post: address, body and headers.
    type Post = (String, String, Vec<(String, String)>);

    struct Recorder {
        status: u16,
        sent: Mutex<Vec<Post>>,
    }

    impl AlertTransport for Recorder {
        async fn email(&self, _: &str, _: &str, _: &str) -> std::result::Result<(), SendError> {
            Err(("mail_refused", None))
        }
        async fn post(
            &self,
            url: &str,
            body: &[u8],
            headers: &[(String, String)],
        ) -> std::result::Result<(u16, String), SendError> {
            let body = String::from_utf8(body.to_vec()).unwrap();
            self.sent
                .lock()
                .unwrap()
                .push((url.to_owned(), body, headers.to_vec()));
            Ok((self.status, String::new()))
        }
    }

    fn sandbox() -> crate::test_dir::TestDir {
        let dir = crate::test_dir::TestDir::new("xpanel-integrations");
        std::fs::create_dir_all(dir.join("server")).unwrap();
        dir
    }

    #[tokio::test]
    async fn webhook_test_signs_the_body_with_the_saved_secret_and_logs_the_delivery() {
        let ext = sandbox();
        let id = "whk_0123456789abcdef";
        let secret = "whsec_0123456789abcdef0123456789abcdef";
        std::fs::write(
            ext.join(WEBHOOKS_FILE),
            json!({ "endpoints": [{ "id": id, "url": "https://hooks.example.com/in", "events": ["job.failed"], "active": true }] }).to_string(),
        )
        .unwrap();
        std::fs::write(
            ext.join(WEBHOOK_SECRETS_FILE),
            json!({ id: secret }).to_string(),
        )
        .unwrap();
        let t = Recorder {
            status: 204,
            sent: Mutex::new(Vec::new()),
        };
        let now = datetime!(2026-12-16 10:00:00 UTC);
        let out = test_webhook(&ext, id, &t, now).await.unwrap();
        assert_eq!(out["delivery"]["state"], "delivered");
        let (url, body, headers) = t.sent.lock().unwrap()[0].clone();
        let body = body.as_str();
        assert_eq!(url, "https://hooks.example.com/in");
        let sig = headers
            .iter()
            .find(|(k, _)| k == "x-xpanel-signature")
            .unwrap();
        assert_eq!(
            Some(sig.1.clone()),
            webhook_signature(secret, now.unix_timestamp(), body)
        );
        assert!(!body.contains(secret));
        let log: Vec<Value> = serde_json::from_str(
            &std::fs::read_to_string(ext.join(WEBHOOK_DELIVERIES_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            (log.len(), log[0]["attempts"][0]["status"].as_u64()),
            (1, Some(204))
        );

        let failing = Recorder {
            status: 500,
            sent: Mutex::new(Vec::new()),
        };
        let err = test_webhook(&ext, id, &failing, now).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::PreconditionFailed);
        let err = test_webhook(&ext, "whk_ffffffffffffffff", &t, now)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn error_reporting_test_posts_an_envelope_with_the_dsn_key_in_a_header() {
        let ext = sandbox();
        let t = Recorder {
            status: 200,
            sent: Mutex::new(Vec::new()),
        };
        let now = datetime!(2026-12-16 10:00:00 UTC);
        let err = test_error_reporting(&ext, &t, now).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::PreconditionFailed);
        let dsn = "https://0123456789abcdef@o1.ingest.example.com/42";
        std::fs::write(
            ext.join(ERROR_REPORTING_FILE),
            json!({ "dsn": dsn, "environment": "staging", "sampleRate": 0.5 }).to_string(),
        )
        .unwrap();
        let out = test_error_reporting(&ext, &t, now).await.unwrap();
        assert_eq!(out["delivered"], true);
        let sent = t.sent.lock().unwrap();
        let (url, body, headers) = &sent[0];
        assert_eq!(url, "https://o1.ingest.example.com/api/42/envelope/");
        let lines: Vec<Value> = body
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines[1]["type"], "event");
        assert_eq!(lines[2]["environment"], "staging");
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "x-sentry-auth" && v.ends_with("sentry_key=0123456789abcdef"))
        );
    }

    #[tokio::test]
    async fn a_queued_event_is_signed_delivered_once_and_retried_when_refused() {
        let ext = sandbox();
        let (id, other) = ("whk_0123456789abcdef", "whk_fedcba9876543210");
        let secret = "whsec_0123456789abcdef0123456789abcdef";
        let endpoint = |id: &str, events: Value| json!({ "id": id, "url": format!("https://hooks.example.com/{id}"), "events": events, "active": true });
        let save = |list: Value| {
            std::fs::write(
                ext.join(WEBHOOKS_FILE),
                json!({ "endpoints": list }).to_string(),
            )
            .unwrap()
        };
        save(json!([
            endpoint(id, json!(["account.created"])),
            endpoint(other, json!(["job.failed"]))
        ]));
        std::fs::write(
            ext.join(WEBHOOK_SECRETS_FILE),
            json!({ id: secret, other: secret }).to_string(),
        )
        .unwrap();
        let recorder = |status| Recorder {
            status,
            sent: Mutex::new(Vec::new()),
        };
        let start = datetime!(2026-12-16 10:00:00 UTC);
        let data = json!({ "account": "alice", "domain": "alice.test" });
        let queue = |event: &'static str, now| queue_webhooks(&ext, event, data.clone(), now);
        assert_eq!(queue("account.suspended", start).await.unwrap(), 0);
        assert_eq!(queue("account.created", start).await.unwrap(), 1);

        // Refused: it waits, and goes again with the same id when its time comes.
        let down = recorder(503);
        assert_eq!(deliver_webhooks(&ext, &down, start).await.unwrap(), 0);
        let up = recorder(200);
        assert_eq!(deliver_webhooks(&ext, &up, start).await.unwrap(), 0);
        assert!(up.sent.lock().unwrap().is_empty(), "not due yet");
        let later = start + Duration::seconds(BACKOFF_SECS[1]);
        assert_eq!(deliver_webhooks(&ext, &up, later).await.unwrap(), 1);
        assert_eq!(deliver_webhooks(&ext, &up, later).await.unwrap(), 0);
        let sent = up.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 1, "one delivery, once");
        let (url, body, headers) = &sent[0];
        assert_eq!(url, &format!("https://hooks.example.com/{id}"));
        let said: Value = serde_json::from_str(body).unwrap();
        assert_eq!(said["event"], "account.created");
        assert_eq!(said["data"], data);
        assert_eq!(said.get("test"), None);
        let header = |name: &str| headers.iter().find(|(k, _)| k == name).unwrap().1.clone();
        assert_eq!(
            Some(header("x-xpanel-signature")),
            webhook_signature(secret, later.unix_timestamp(), body)
        );
        let first = down.sent.lock().unwrap()[0].2.clone();
        assert!(first.contains(&("x-xpanel-delivery".to_owned(), header("x-xpanel-delivery"))));
        let log = read_deliveries(&ext);
        assert_eq!((log.len(), &log[0]["state"]), (1, &json!("delivered")));
        assert_eq!(log[0]["attempts"].as_array().unwrap().len(), 2);
        assert_eq!(log[0].get("body"), None);

        // It gives up after the last attempt, and sends nothing to an endpoint that was removed.
        queue("account.created", start).await.unwrap();
        let mut now = start;
        for wait in BACKOFF_SECS {
            now += Duration::seconds(wait);
            deliver_webhooks(&ext, &down, now).await.unwrap();
        }
        assert_eq!(read_deliveries(&ext)[1]["state"], "failed");
        queue("account.created", start).await.unwrap();
        save(json!([]));
        assert_eq!(deliver_webhooks(&ext, &up, now).await.unwrap(), 0);
        assert_eq!(up.sent.lock().unwrap().len(), 1);
        assert_eq!(read_deliveries(&ext)[2]["state"], "failed");
    }

    #[test]
    fn the_delivery_log_keeps_what_is_still_to_be_sent() {
        let ext = sandbox();
        let row = |n: usize, state: &str| json!({ "id": n, "state": state });
        let mut log = vec![row(0, "pending")];
        log.extend((1..=MAX_WEBHOOK_DELIVERIES + 1).map(|n| row(n, "delivered")));
        write_deliveries(&ext, log).unwrap();
        let kept = read_deliveries(&ext);
        assert_eq!(kept.len(), MAX_WEBHOOK_DELIVERIES);
        assert_eq!((&kept[0]["id"], &kept[1]["id"]), (&json!(0), &json!(3)));
    }

    #[tokio::test]
    async fn errors_are_reported_at_the_saved_sample_rate() {
        let ext = sandbox();
        let t = Recorder {
            status: 200,
            sent: Mutex::new(Vec::new()),
        };
        let now = datetime!(2026-12-16 10:00:00 UTC);
        let errors = [("backup.run".to_owned(), "the disk is full".to_owned())];
        let sent = |draw: f64| report_errors(&ext, &t, &errors, move || draw, now);
        assert_eq!(sent(0.0).await.unwrap(), 0, "no DSN is saved");
        std::fs::write(
            ext.join(ERROR_REPORTING_FILE),
            json!({ "dsn": "https://0123456789abcdef@o1.ingest.example.com/42", "environment": "staging", "sampleRate": 0.5 }).to_string(),
        )
        .unwrap();
        assert_eq!(sent(0.7).await.unwrap(), 0);
        assert_eq!(sent(0.2).await.unwrap(), 1);
        let posts = t.sent.lock().unwrap();
        assert_eq!(posts.len(), 1);
        let event: Value = serde_json::from_str(posts[0].1.lines().nth(2).unwrap()).unwrap();
        assert_eq!(event["exception"]["values"][0]["type"], "backup.run");
        assert_eq!(event["exception"]["values"][0]["value"], "the disk is full");
    }
}
