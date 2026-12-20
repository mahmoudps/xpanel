//! What an API token may repeat: a call limit per token, and `Idempotency-Key`, which makes a
//! repeated `POST` or `PATCH` answer the first call's reply instead of running again.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use xpanel_core::ErrorCode;
use xpanel_db::repos::{
    IDEMPOTENCY_KEY_TTL, IdempotencyClaim, claim_idempotency_key, find_active_api_token_by_hash,
    finish_idempotency_key,
};

use crate::AppState;
use crate::routes::ApiError;
use crate::session::{AuthCheckOptions, RequestMeta, sha256_hex};

/// Calls one token may make in a minute. A client that polls every live view stays far below it.
pub const CALLS_PER_MINUTE: u32 = 600;
const WINDOW: Duration = Duration::from_secs(60);

const KEY: HeaderName = HeaderName::from_static("idempotency-key");
const REPLAYED: HeaderName = HeaderName::from_static("idempotency-replayed");

/// Replies kept for a repeat. They may hold a new secret, so they stay in memory; after a restart
/// a repeat is told the first call's status instead.
const MAX_REPLIES: usize = 256;
const MAX_REPLY_BYTES: usize = 64 * 1024;

struct Reply {
    at: Instant,
    status: StatusCode,
    content_type: Option<HeaderValue>,
    body: Bytes,
}

static CALLS: Mutex<Option<HashMap<String, (Instant, u32)>>> = Mutex::new(None);
static REPLIES: Mutex<Option<HashMap<(String, String), Reply>>> = Mutex::new(None);

/// Counts one call of an accepted token.
pub(crate) fn admit(token_id: &str) -> Result<(), ApiError> {
    let now = Instant::now();
    let Ok(mut calls) = CALLS.lock() else {
        return Ok(());
    };
    let wait = count(calls.get_or_insert_default(), token_id, now);
    let Some(wait) = wait else { return Ok(()) };
    let mut err = ApiError::custom_status(
        StatusCode::TOO_MANY_REQUESTS,
        "RATE_LIMITED",
        "this API token made too many calls; wait and try again",
    );
    err.detail.insert("stateChanged".to_owned(), json!(false));
    err.detail
        .insert("limitPerMinute".to_owned(), json!(CALLS_PER_MINUTE));
    let seconds = HeaderValue::from(wait.as_secs().max(1));
    err.extra_headers.push((header::RETRY_AFTER, seconds));
    Err(err)
}

/// `None` admits the call; otherwise the time until the token's window ends.
fn count(
    calls: &mut HashMap<String, (Instant, u32)>,
    token_id: &str,
    now: Instant,
) -> Option<Duration> {
    calls.retain(|_, (from, _)| now.duration_since(*from) < WINDOW);
    let (from, n) = calls.entry(token_id.to_owned()).or_insert((now, 0));
    *n += 1;
    (*n > CALLS_PER_MINUTE).then(|| WINDOW.saturating_sub(now.duration_since(*from)))
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let token = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))?
        .trim();
    (!token.is_empty()).then_some(token)
}

fn conflict(message: &str, unknown: bool) -> ApiError {
    let mut err = ApiError::new(ErrorCode::Conflict, message);
    if unknown {
        err.detail.insert("unknownOutcome".to_owned(), json!(true));
    }
    err
}

/// Runs a keyed change of an API token once.
pub(crate) async fn once(State(state): State<AppState>, req: Request, next: Next) -> Response {
    if !matches!(*req.method(), Method::POST | Method::PATCH)
        || !req.headers().contains_key(&KEY)
        || bearer(req.headers()).is_none()
    {
        return next.run(req).await;
    }
    match keyed(&state, req, next).await {
        Ok(res) => res,
        Err(e) => e.into_response(),
    }
}

async fn keyed(state: &AppState, req: Request, next: Next) -> Result<Response, ApiError> {
    let key = req
        .headers()
        .get(&KEY)
        .and_then(|v| v.to_str().ok())
        .filter(|k| (1..=128).contains(&k.len()) && k.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::Validation,
                "Idempotency-Key must be 1 to 128 visible ASCII characters",
            )
        })?
        .to_owned();
    let hash = sha256_hex(bearer(req.headers()).unwrap_or_default());
    let db = state.require_db()?;
    let db_c = db.clone();
    let token = blocking(move || find_active_api_token_by_hash(&db_c, &hash, None)).await?;
    let Some(token) = token else {
        // The route itself refuses an unknown token.
        return Ok(next.run(req).await);
    };
    let (parts, body) = req.into_parts();
    let body = to_bytes(body, crate::MAX_API_BODY_BYTES)
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::Validation, "the request body is too large"))?;
    let request_hash = sha256_hex(&format!(
        "{} {}\n{}",
        parts.method,
        parts.uri,
        xpanel_os::crypto::sha256_hex(&body)
    ));
    let (db_c, id, k) = (db.clone(), token.id.clone(), key.clone());
    match blocking(move || claim_idempotency_key(&db_c, &id, &k, &request_hash)).await? {
        IdempotencyClaim::New => {}
        IdempotencyClaim::Other => {
            return Err(ApiError::unchanged(
                ErrorCode::Conflict,
                "this Idempotency-Key was used for a different request",
            ));
        }
        IdempotencyClaim::Same(status) => {
            // The reply may hold what only an admitted caller may read.
            let meta = parts
                .extensions
                .get::<RequestMeta>()
                .cloned()
                .unwrap_or_default();
            state
                .authenticate_headers(
                    &parts.headers,
                    &parts.method,
                    &parts.uri,
                    &meta,
                    AuthCheckOptions::default(),
                )
                .await?;
            return repeat(&token.id, &key, status);
        }
    }
    let res = next.run(Request::from_parts(parts, Body::from(body))).await;
    finish(&db, token.id, key, res).await
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> xpanel_core::Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "database worker failed"))?
        .map_err(ApiError::from_xpanel)
}

fn repeat(token_id: &str, key: &str, status: Option<u16>) -> Result<Response, ApiError> {
    let Some(status) = status else {
        return Err(conflict(
            "the first call with this Idempotency-Key has not finished; read the state before sending a new one",
            true,
        ));
    };
    let kept = REPLIES.lock().ok().and_then(|replies| {
        let reply = replies
            .as_ref()?
            .get(&(token_id.to_owned(), key.to_owned()))?;
        let mut res = (reply.status, reply.body.clone()).into_response();
        let headers = res.headers_mut();
        headers.remove(header::CONTENT_TYPE);
        if let Some(ct) = &reply.content_type {
            headers.insert(header::CONTENT_TYPE, ct.clone());
        }
        crate::routes::apply_security_headers(headers);
        headers.insert(REPLAYED, HeaderValue::from_static("true"));
        Some(res)
    });
    kept.ok_or_else(|| {
        let mut err = conflict(
            "this Idempotency-Key was already used and its reply is no longer kept; read the state",
            false,
        );
        err.detail.insert("firstStatus".to_owned(), json!(status));
        err
    })
}

/// Records the outcome. A call that changed nothing gives its key back, so it can be corrected
/// and sent again under the same key.
async fn finish(
    db: &std::sync::Arc<xpanel_db::Db>,
    token_id: String,
    key: String,
    res: Response,
) -> Result<Response, ApiError> {
    let (parts, body) = res.into_parts();
    let small = parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<usize>().ok())
        .or_else(|| {
            axum::body::HttpBody::size_hint(&body)
                .exact()
                .map(|n| n as usize)
        })
        .is_some_and(|n| n <= MAX_REPLY_BYTES);
    let (body, kept) = if small {
        let bytes = to_bytes(body, MAX_REPLY_BYTES)
            .await
            .map_err(|_| conflict("the reply could not be read; read the state", true))?;
        (Body::from(bytes.clone()), Some(bytes))
    } else {
        (body, None)
    };
    let unchanged = parts.status.is_client_error()
        || kept.as_ref().is_some_and(|b| {
            !parts.status.is_success()
                && serde_json::from_slice::<Value>(b).is_ok_and(|v| v["stateChanged"] == false)
        });
    let status = (!unchanged).then(|| parts.status.as_u16());
    if let (Some(bytes), false, Ok(mut replies)) = (kept, unchanged, REPLIES.lock()) {
        keep(
            replies.get_or_insert_default(),
            (token_id.clone(), key.clone()),
            Reply {
                at: Instant::now(),
                status: parts.status,
                content_type: parts.headers.get(header::CONTENT_TYPE).cloned(),
                body: bytes,
            },
        );
    }
    let db = db.clone();
    // The reply stands even when its record fails: a repeat is then told the call is unfinished.
    if let Err(e) = blocking(move || finish_idempotency_key(&db, &token_id, &key, status)).await {
        tracing::warn!("an idempotency key was not recorded: {}", e.message);
    }
    Ok(Response::from_parts(parts, body))
}

fn keep(replies: &mut HashMap<(String, String), Reply>, id: (String, String), reply: Reply) {
    let ttl = IDEMPOTENCY_KEY_TTL.unsigned_abs();
    replies.retain(|_, r| r.at.elapsed() < ttl);
    if replies.len() >= MAX_REPLIES
        && let Some(oldest) = replies
            .iter()
            .min_by_key(|(_, r)| r.at)
            .map(|(k, _)| k.clone())
    {
        replies.remove(&oldest);
    }
    replies.insert(id, reply);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_waits_once_its_minute_is_used_up() {
        let mut calls = HashMap::new();
        let start = Instant::now();
        for _ in 0..CALLS_PER_MINUTE {
            assert_eq!(count(&mut calls, "a", start), None);
        }
        let later = start + Duration::from_secs(20);
        assert_eq!(count(&mut calls, "a", later), Some(Duration::from_secs(40)));
        assert_eq!(
            count(&mut calls, "b", later),
            None,
            "another token is not affected"
        );
        assert_eq!(count(&mut calls, "a", start + WINDOW), None);
    }
}
