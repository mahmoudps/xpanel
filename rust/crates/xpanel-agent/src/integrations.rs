//! Test deliveries for root's outbound integrations: one signed webhook POST to a saved endpoint
//! and one synthetic event to the saved error reporting DSN. Both leave through the alerts'
//! pinned HTTPS egress (`AlertTransport`), so the signing secret and DSN key travel only in the
//! curl config on standard input.

use std::path::Path;

use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{ErrorCode, Result};
use xpanel_state::integrations::{
    ERROR_REPORTING_FILE, MAX_WEBHOOK_DELIVERIES, MIN_WEBHOOK_SECRET, WEBHOOK_DELIVERIES_FILE,
    WEBHOOK_SECRETS_FILE, WEBHOOKS_FILE, parse_dsn, parse_error_reporting, parse_webhooks,
};

use crate::alerts::{AlertTransport, webhook_signature};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::server_health::iso_millis;
use crate::state_store::{atomic_write_json, read_json_if_exists};

const TEST_EVENT: &str = "account.created";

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
    let secret = secrets[id]
        .as_str()
        .filter(|s| s.len() >= MIN_WEBHOOK_SECRET)
        .ok_or_else(|| {
            refused(
                "the endpoint has no signing secret; save it again to generate one",
                "secret_missing",
                None,
            )
        })?;
    let at = iso_millis(now);
    let delivery_id = format!("whd_test_{:x}", now.unix_timestamp_nanos() / 1_000_000);
    let body = json!({ "event": TEST_EVENT, "test": true, "at": at }).to_string();
    let timestamp = now.unix_timestamp();
    let signature = webhook_signature(secret, timestamp, &body)
        .ok_or_else(|| refused("the signing secret is too short", "secret_missing", None))?;
    let headers = [
        ("content-type".to_owned(), "application/json".to_owned()),
        ("x-xpanel-signature".to_owned(), signature),
        ("x-xpanel-event".to_owned(), TEST_EVENT.to_owned()),
        ("x-xpanel-delivery".to_owned(), delivery_id.clone()),
    ];
    let url = endpoint["url"].as_str().unwrap_or_default();
    let (status, error) = match transport.post(url, &body, &headers).await {
        Ok(s) => (Some(s), None),
        Err((code, s)) => (s, Some(code)),
    };
    let ok = status.is_some_and(delivered);
    let state = if ok { "delivered" } else { "failed" };
    let record = json!({
        "id": delivery_id, "endpointId": id, "event": TEST_EVENT, "createdAt": at, "state": state,
        "attempts": [{ "attempt": 1, "at": at, "outcome": state, "status": status, "error": error }],
    });
    let log_path = server_dir.join(WEBHOOK_DELIVERIES_FILE);
    let mut log: Vec<Value> = read_json_if_exists(&log_path)
        .ok()
        .flatten()
        .unwrap_or_default();
    log.push(record);
    let excess = log.len().saturating_sub(MAX_WEBHOOK_DELIVERIES);
    log.drain(..excess);
    atomic_write_json(&log_path, &log, 0o640)?;
    if !ok {
        return Err(refused(
            "the endpoint did not accept the test delivery",
            error.unwrap_or("delivery_failed"),
            status,
        ));
    }
    Ok(json!({
        "delivery": { "id": delivery_id, "endpointId": id, "event": TEST_EVENT, "state": state, "attempts": 1, "lastStatus": status },
    }))
}

/// A Sentry envelope: header line, item header line, event line.
fn test_envelope(dsn: &str, environment: &str, event_id: &str, at: &str) -> String {
    let event = json!({
        "event_id": event_id, "timestamp": at, "platform": "other", "level": "error", "logger": "xpanel",
        "release": format!("xpanel@{}", env!("CARGO_PKG_VERSION")), "environment": environment,
        "tags": { "component": "agent" },
        "exception": { "values": [{ "type": "Error", "value": "xPanel error reporting test event" }] },
    });
    [
        json!({ "event_id": event_id, "sent_at": at, "dsn": dsn }).to_string(),
        json!({ "type": "event" }).to_string(),
        event.to_string(),
    ]
    .join("\n")
        + "\n"
}

/// `POST /host/error-reporting/test`: one synthetic event to the saved DSN's envelope endpoint.
pub async fn test_error_reporting<T: AlertTransport>(
    server_dir: &Path,
    transport: &T,
    now: OffsetDateTime,
) -> Result<Value> {
    let saved: Option<Value> = read_json_if_exists(&server_dir.join(ERROR_REPORTING_FILE))?;
    let config = saved.as_ref().and_then(parse_error_reporting);
    let Some(dsn) = config.as_ref().and_then(|c| c["dsn"].as_str()) else {
        return Err(refused(
            "save a DSN first; nothing was sent",
            "dsn_not_configured",
            None,
        ));
    };
    let (key, envelope_url) = parse_dsn(dsn)
        .ok_or_else(|| refused("the saved DSN is invalid", "dsn_not_configured", None))?;
    let environment = config
        .as_ref()
        .and_then(|c| c["environment"].as_str())
        .unwrap_or("production");
    let event_id = uuid::Uuid::new_v4().simple().to_string();
    let body = test_envelope(dsn, environment, &event_id, &iso_millis(now));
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
    match transport.post(&envelope_url, &body, &headers).await {
        Ok(status) if delivered(status) => {
            Ok(json!({ "delivered": true, "status": status, "eventId": event_id }))
        }
        Ok(status) => Err(refused(
            "the DSN host did not accept the test event",
            "delivery_failed",
            Some(status),
        )),
        Err((code, status)) => Err(refused(
            "the DSN host did not accept the test event",
            code,
            status,
        )),
    }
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
        async fn email(
            &self,
            _: &[String],
            _: &str,
            _: &str,
        ) -> std::result::Result<(), SendError> {
            Err(("refused", None))
        }
        async fn post(
            &self,
            url: &str,
            body: &str,
            headers: &[(String, String)],
        ) -> std::result::Result<u16, SendError> {
            self.sent
                .lock()
                .unwrap()
                .push((url.to_owned(), body.to_owned(), headers.to_vec()));
            Ok(self.status)
        }
    }

    fn sandbox() -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("xpanel-integrations-{}", uuid::Uuid::new_v4()));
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
        std::fs::remove_dir_all(ext).unwrap();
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
        std::fs::remove_dir_all(ext).unwrap();
    }
}
