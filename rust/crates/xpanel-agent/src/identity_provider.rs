//! `POST /host/identity-provider/request`: one HTTPS request of a panel sign-in to the identity
//! provider root saved: its description, or the exchange of a sign-in code.
//!
//! Only public addresses are reached, pinned after the check, without redirects. The client
//! secret and the code travel to curl in the config on standard input, never in argv or a log.

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::monitoring_alerts::https_target;

use crate::alerts::{HttpsRequest, curl_config_bounded, curl_send, public_address};
use crate::executor::LinuxHostExecutor;

const MAX_SECS: u32 = 8;
const MAX_REPLY_BYTES: u64 = 256 * 1024;
const MAX_FORM_BYTES: usize = 16 * 1024;

fn invalid(message: &str) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

/// The checked parts of a request: exactly `url`, and `form` and `authorization` or null.
fn parse(body: &Value) -> Result<(&str, Option<&str>, Option<&str>)> {
    let o = body
        .as_object()
        .filter(|o| o.len() == 3)
        .ok_or_else(|| invalid("url, form and authorization are required"))?;
    let text = |key: &str| match o.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.len() <= MAX_FORM_BYTES && !s.contains(['\r', '\n', '\0']) => {
            Ok(Some(s.as_str()))
        }
        _ => Err(invalid("url, form and authorization are required")),
    };
    let url = text("url")?
        .filter(|u| https_target(u).is_some())
        .ok_or_else(|| invalid("the provider URL is not an HTTPS address"))?;
    Ok((url, text("form")?, text("authorization")?))
}

/// Answers `{status, text}` with the provider's HTTP status and body, or `{status: 0, error}`.
pub async fn request(body: &Value) -> Result<Value> {
    let (url, form, authorization) = parse(body)?;
    let (host, port) =
        https_target(url).ok_or_else(|| invalid("the provider URL is not an HTTPS address"))?;
    let address = match public_address(&host, port).await {
        Ok(a) => a,
        Err((reason, _)) => return Ok(json!({ "status": 0, "error": reason })),
    };
    let mut headers = vec![("Accept".to_owned(), "application/json".to_owned())];
    if form.is_some() {
        headers.push((
            "Content-Type".to_owned(),
            "application/x-www-form-urlencoded".to_owned(),
        ));
    }
    if let Some(value) = authorization {
        headers.push(("Authorization".to_owned(), value.to_owned()));
    }
    let req = HttpsRequest {
        method: if form.is_some() { "POST" } else { "GET" },
        url,
        headers: &headers,
        body: form,
    };
    let config = curl_config_bounded(&req, &host, port, address, MAX_SECS, MAX_REPLY_BYTES);
    let executor = LinuxHostExecutor::with_limits(10_000, MAX_REPLY_BYTES as usize);
    Ok(match curl_send(&executor, &config).await {
        Ok((status, text)) => json!({ "status": status, "text": text }),
        Err((reason, _)) => json!({ "status": 0, "error": reason }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_requests_with_the_three_fields_pass() {
        let ok = json!({ "url": "https://id.example/token", "form": "a=b", "authorization": null });
        assert!(parse(&ok).is_ok());
        for (key, value) in [
            ("url", json!("http://id.example/token")),
            ("url", json!("file:///etc/shadow")),
            (
                "authorization",
                json!("Basic x\nurl = \"https://evil.example\""),
            ),
            ("extra", json!(1)),
        ] {
            let mut bad = ok.clone();
            bad[key] = value;
            assert!(parse(&bad).is_err(), "{key}");
        }
    }
}
