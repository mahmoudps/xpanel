//! `POST /host/assistant/complete`: one request of the server assistant to its AI provider.
//!
//! The panel sends the provider, the model, the unsealed key and the request body. The agent
//! builds the URL and headers itself from the provider, so it only ever reaches the four
//! providers' fixed hosts, pinned to a checked public address. The key travels to curl only in
//! the config on standard input, never in argv or a log.

use serde_json::{Value, json};
use xpanel_assistant::provider::{self, Provider};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::monitoring_alerts::https_target;

use crate::alerts::{HttpsRequest, curl_config_bounded, curl_send, public_address};
use crate::executor::LinuxHostExecutor;

/// A model turn with many tool calls can think for minutes.
const MAX_SECS: u32 = 240;
const MAX_REPLY_BYTES: u64 = 8 * 1024 * 1024;
const MAX_REQUEST_BYTES: usize = 6 * 1024 * 1024;

fn invalid(message: &str) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

/// The checked parts of a request: exactly `provider`, `model`, `key` and `request`.
pub fn parse(body: &Value) -> Result<(Provider, String, String, String)> {
    let o = body
        .as_object()
        .filter(|o| o.len() == 4)
        .ok_or_else(|| invalid("provider, model, key and request are required"))?;
    let text = |k: &str| o.get(k).and_then(Value::as_str);
    let provider = text("provider")
        .and_then(Provider::parse)
        .ok_or_else(|| invalid("unknown provider"))?;
    let model = text("model")
        .filter(|m| provider::is_model_id(m))
        .ok_or_else(|| invalid("invalid model id"))?;
    let key = text("key")
        .filter(|k| provider::is_key(k))
        .ok_or_else(|| invalid("invalid provider key"))?;
    if provider.model(model).is_none() {
        return Err(invalid("invalid model id"));
    }
    let request = o
        .get("request")
        .filter(|r| r.is_object())
        .map(Value::to_string)
        .filter(|r| r.len() <= MAX_REQUEST_BYTES)
        .ok_or_else(|| invalid("the request must be a JSON object of at most 6 MiB"))?;
    Ok((provider, model.to_owned(), key.to_owned(), request))
}

/// Sends the request and answers `{status, text}` with the provider's HTTP status and body, or
/// `{status: 0, error}` when it could not be reached.
pub async fn complete(body: &Value) -> Result<Value> {
    let (provider, model, key, request) = parse(body)?;
    let url = provider.url(&model);
    let (host, port) =
        https_target(&url).ok_or_else(|| invalid("the provider URL is not an HTTPS address"))?;
    if host != provider.host() {
        return Err(invalid("the provider URL left the provider's host"));
    }
    let address = match public_address(&host, port).await {
        Ok(a) => a,
        Err((reason, _)) => return Ok(json!({ "status": 0, "error": reason })),
    };
    let headers = provider.headers(&key);
    let req = HttpsRequest {
        method: "POST",
        url: &url,
        headers: &headers,
        body: Some(&request),
    };
    let config = curl_config_bounded(&req, &host, port, address, MAX_SECS, MAX_REPLY_BYTES);
    let executor = LinuxHostExecutor::with_limits(245_000, MAX_REPLY_BYTES as usize);
    Ok(match curl_send(&executor, &config).await {
        Ok((status, text)) => json!({ "status": status, "text": text }),
        Err((reason, _)) => json!({ "status": 0, "error": reason }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Map;

    fn req() -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("provider".into(), json!("anthropic"));
        m.insert(
            "model".into(),
            json!(Provider::Anthropic.default_model().id),
        );
        m.insert("key".into(), json!("x".repeat(32)));
        m.insert("request".into(), json!({ "messages": [] }));
        m
    }

    #[test]
    fn only_the_four_fields_and_known_providers_pass() {
        assert!(parse(&Value::Object(req())).is_ok());
        let mut extra = req();
        extra.insert("url".into(), json!("https://evil.example/"));
        assert!(parse(&Value::Object(extra)).is_err());
        let mut bad = req();
        bad.insert("provider".into(), json!("local"));
        assert!(parse(&Value::Object(bad)).is_err());
        let mut path = req();
        path.insert("model".into(), json!("../../v1/files"));
        assert!(parse(&Value::Object(path)).is_err());
        let mut key = req();
        key.insert("key".into(), json!("short"));
        assert!(parse(&Value::Object(key)).is_err());
        for p in Provider::ALL {
            let (host, _) = https_target(&p.url(p.default_model().id)).unwrap();
            assert_eq!(host, p.host());
        }
    }
}
