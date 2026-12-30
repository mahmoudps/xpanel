//! The visitor check of the attack mode. A site's page asks here for a task, works out the answer
//! and gets two cookies nginx reads by itself from then on. nginx sends the request from every
//! site, so nothing here knows an account or a session.

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use hmac::{Hmac, KeyInit, Mac};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use xpanel_core::{EntryPoint, ErrorCode};
use xpanel_os::web::{VISITOR_SIGN_COOKIE, VISITOR_UNTIL_COOKIE, visitor_signature};

use crate::AppState;
use crate::routes::ApiError;

pub const ROUTE: &str = xpanel_os::web::VISITOR_CHECK_ROUTE;
/// Leading zero bits of the answer: about 33000 tries, under a second in a phone's browser.
const BITS: u32 = 15;
const TASK_SECS: i64 = 300;
const PASS_SECS: i64 = 12 * 3600;

/// Who asks, as nginx sees it again on the next request.
struct Visitor<'a> {
    address: &'a str,
    browser: &'a [u8],
}

fn mark(secret: &str, until: &str, nonce: &str, visitor: &Visitor) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("any key length");
    mac.update(format!("task {until} {nonce} {} ", visitor.address).as_bytes());
    mac.update(visitor.browser);
    hex::encode(mac.finalize().into_bytes())
}

fn task(secret: &str, now: i64, nonce: &str, visitor: &Visitor) -> String {
    let until = (now + TASK_SECS).to_string();
    let mark = mark(secret, &until, nonce, visitor);
    format!("{until}.{nonce}.{mark}")
}

fn solved(secret: &str, now: i64, challenge: &str, answer: &str, visitor: &Visitor) -> bool {
    let mut parts = challenge.split('.');
    let (Some(until), Some(nonce), Some(given), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let ours = mark(secret, until, nonce, visitor);
    if !crate::csrf::constant_time_eq(ours.as_bytes(), given.as_bytes())
        || until.parse::<i64>().map_or(true, |until| until < now)
        || answer.len() > 12
        || !answer.bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    let hash = Sha256::digest(format!("{challenge}.{answer}"));
    u32::from_be_bytes([hash[0], hash[1], hash[2], hash[3]]).leading_zeros() >= BITS
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answered {
    challenge: Option<String>,
    answer: Option<String>,
}

pub async fn handle(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let gone = || ApiError::unchanged(ErrorCode::NotFound, "visitors are not checked now");
    crate::routes::require_entry_point(&state, EntryPoint::Xpanel)?;
    if !state.is_valid_ingress_secret(&headers) {
        return Err(gone());
    }
    let store = state.store.clone();
    let mode = tokio::task::spawn_blocking(move || store.get_attack_mode())
        .await
        .map_err(|_| gone())??;
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let mode = mode
        .filter(|m| m.check_visitors && m.until_ms / 1000 > now)
        .ok_or_else(gone)?;
    let address = state
        .extract_client_ip_with_meta(&headers, None)
        .ok_or_else(gone)?;
    let visitor = Visitor {
        address: &address,
        browser: headers
            .get(header::USER_AGENT)
            .map_or(&[], HeaderValue::as_bytes),
    };
    let asked: Answered = serde_json::from_slice(&body)
        .map_err(|_| ApiError::unchanged(ErrorCode::Validation, "not a visitor answer"))?;
    let (Some(challenge), Some(answer)) = (asked.challenge, asked.answer) else {
        let nonce = hex::encode(rand::random::<[u8; 12]>());
        let challenge = task(&mode.secret, now, &nonce, &visitor);
        return Ok(no_store(
            Json(json!({ "challenge": challenge, "bits": BITS })).into_response(),
        ));
    };
    if !solved(&mode.secret, now, &challenge, &answer, &visitor) {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "the answer is wrong or too late",
        ));
    }
    let until = (now + PASS_SECS).min(mode.until_ms / 1000);
    let sign = visitor_signature(&mode.secret, until, visitor.address, visitor.browser);
    let secure = headers
        .get("x-forwarded-proto")
        .is_some_and(|proto| proto == "https");
    let mut response = no_store(StatusCode::NO_CONTENT.into_response());
    for (name, value) in [
        (VISITOR_SIGN_COOKIE, sign),
        (VISITOR_UNTIL_COOKIE, until.to_string()),
    ] {
        let cookie = format!(
            "{name}={value}; Path=/; Max-Age={}; HttpOnly; SameSite=Lax{}",
            until - now,
            if secure { "; Secure" } else { "" }
        );
        if let Ok(cookie) = HeaderValue::from_str(&cookie) {
            response.headers_mut().append(header::SET_COOKIE, cookie);
        }
    }
    Ok(response)
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_worked_out_answer_of_the_same_visitor_passes() {
        let secret = "ab".repeat(32);
        let visitor = Visitor {
            address: "192.0.2.7",
            browser: b"Browser/1",
        };
        let challenge = task(&secret, 1000, "00ff", &visitor);
        let answer = (0..)
            .map(|n: u64| n.to_string())
            .find(|n| solved(&secret, 1000, &challenge, n, &visitor))
            .unwrap();
        let other = Visitor {
            address: "192.0.2.8",
            ..visitor
        };
        assert!(!solved(&secret, 1000, &challenge, &answer, &other));
        assert!(!solved(
            &"cd".repeat(32),
            1000,
            &challenge,
            &answer,
            &visitor
        ));
        assert!(!solved(
            &secret,
            1000 + TASK_SECS + 1,
            &challenge,
            &answer,
            &visitor
        ));
        assert!(!solved(
            &secret,
            1000,
            &challenge.replacen('1', "9", 1),
            &answer,
            &visitor
        ));
        assert!(!solved(&secret, 1000, "a.b", &answer, &visitor));
        // No answer at all is the wrong one in all but one of 32768 tasks.
        assert!(answer == "0" || !solved(&secret, 1000, &challenge, "0", &visitor));
    }
}
