//! Sign-in from unverified addresses. While the server policy is on, a principal that saved security
//! questions and signs in with the right password from an address it has not verified must also answer
//! them; the address is then verified. An enrolled second factor replaces the questions. Only Argon2id
//! hashes of normalised answers are stored, and nobody can read them back.

use std::collections::BTreeMap;
use std::net::IpAddr;

use axum::http::{HeaderMap, Method};
use axum::response::Response;
use serde_json::{Map, Value, json};
use xpanel_core::{AuditOutcome, ErrorCode};
use xpanel_db::NewAuditEntry;
use xpanel_db::repos::identity_factors::{
    MAX_SECURITY_QUESTIONS, MAX_VERIFIED_IPS, SecurityQuestionInput, VerifiedIpRecord,
    VerifiedIpSource, add_verified_ip, list_security_questions, list_verified_ips,
    remove_verified_ip, replace_security_questions,
};
use xpanel_db::repos::lockouts::LoginSurface;
use xpanel_db::repos::principals::{PrincipalRecord, find_principal_by_username};
use xpanel_state::StateStore;

use crate::AppState;
use crate::auth::{
    confirm_own_password, hash_password_argon2id, record_failed_login, verify_password_argon2id,
};
use crate::routes::{ApiError, CallerContext, json_response};

pub(crate) const POLICY_FILE: &str = "panel/security-questions.json";
pub(crate) const MIN_SECURITY_QUESTIONS: usize = 2;
const ROUTE: &str = "/api/auth/security-questions";
const ADDRESSES_ROUTE: &str = "/api/auth/security-questions/addresses";

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError::unchanged(ErrorCode::Validation, message)
}

async fn blocking<T: Send + 'static>(
    run: impl FnOnce() -> xpanel_core::Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(run)
        .await
        .map_err(|_| {
            ApiError::unchanged(
                ErrorCode::ServiceUnavailable,
                "security questions lookup failed",
            )
        })?
        .map_err(ApiError::from_xpanel)
}

/// An unreadable saved policy keeps the questions on: a damaged file must not drop a sign-in check.
pub(crate) fn policy_enabled(store: &StateStore) -> bool {
    match store.server_settings().read_value_if_exists(POLICY_FILE) {
        Ok(None) => false,
        Ok(Some(raw)) => raw["verifiedIpSignIn"].as_bool().unwrap_or(true),
        Err(_) => true,
    }
}

/// The stored form of an address: dotted IPv4 (also from an IPv4-mapped one) or compressed IPv6.
fn canonical_address(raw: &str) -> Option<String> {
    raw.trim()
        .parse::<IpAddr>()
        .ok()
        .map(|ip| ip.to_canonical().to_string())
}

/// A listed entry: an exact address, or an IPv4 address whose last part is `*`.
fn parse_entry(raw: &str) -> Option<String> {
    let raw = raw.trim();
    match raw.strip_suffix(".*") {
        Some(network) => format!("{network}.0")
            .parse::<std::net::Ipv4Addr>()
            .ok()
            .map(|_| raw.to_owned()),
        None => canonical_address(raw),
    }
}

fn address_verified(address: &str, entries: &[VerifiedIpRecord]) -> bool {
    entries.iter().any(|e| {
        e.address == address
            || e.address.strip_suffix('*').is_some_and(|network| {
                address
                    .strip_prefix(network)
                    .is_some_and(|last| !last.contains('.'))
            })
    })
}

/// Answers compare case-insensitively and without surrounding or repeated spaces.
fn normalize_answer(answer: &str) -> String {
    answer
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn single_line(value: Option<&Value>, min: usize, max: usize) -> Option<String> {
    let raw = value?.as_str()?;
    if raw.chars().any(char::is_control) {
        return None;
    }
    let text = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (min..=max).contains(&text.chars().count()).then_some(text)
}

/// A submitted set: none (questions off) or 2 to 5 distinct questions with distinct answers.
fn parse_question_set(value: Option<&Value>) -> Result<Vec<(String, String)>, ApiError> {
    let items = value
        .and_then(Value::as_array)
        .filter(|a| {
            a.is_empty() || (MIN_SECURITY_QUESTIONS..=MAX_SECURITY_QUESTIONS).contains(&a.len())
        })
        .ok_or_else(|| invalid("choose 2 to 5 security questions, or none to turn them off"))?;
    let mut out: Vec<(String, String)> = Vec::with_capacity(items.len());
    for item in items {
        let question = single_line(item.get("question"), 8, 200)
            .ok_or_else(|| invalid("a security question needs 8 to 200 characters on one line"))?;
        let answer = single_line(item.get("answer"), 3, 200)
            .map(|a| normalize_answer(&a))
            .ok_or_else(|| invalid("an answer needs 3 to 200 characters on one line"))?;
        if out
            .iter()
            .any(|(q, _)| q.to_lowercase() == question.to_lowercase())
        {
            return Err(invalid("each security question must be different"));
        }
        if out.iter().any(|(_, a)| *a == answer) {
            return Err(invalid("use a different answer for each question"));
        }
        out.push((question, answer));
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
async fn audit(
    state: &AppState,
    actor: &str,
    principal_id: &str,
    action: &str,
    target: &str,
    outcome: AuditOutcome,
    ip: Option<String>,
    detail: BTreeMap<String, Value>,
) {
    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: actor.to_owned(),
                action: action.to_owned(),
                target: format!("principal:{target}"),
                detail,
                outcome,
                principal_id: Some(principal_id.to_owned()),
                ip,
            },
            None,
        )
        .await;
}

/// The sign-in step after the password, for a principal without an enrolled second factor: `Ok`
/// when the sign-in may continue. A wrong answer counts toward the sign-in lockout.
pub(crate) async fn check_sign_in(
    state: &AppState,
    headers: &HeaderMap,
    principal: &PrincipalRecord,
    login: &str,
    body: &Map<String, Value>,
) -> Result<(), ApiError> {
    let (store, db, pid) = (
        state.store.clone(),
        state.require_db()?,
        principal.id.clone(),
    );
    let (questions, verified) = blocking(move || {
        if !policy_enabled(&store) {
            return Ok((Vec::new(), Vec::new()));
        }
        Ok((
            list_security_questions(&db, &pid)?,
            list_verified_ips(&db, &pid)?,
        ))
    })
    .await?;
    if questions.is_empty() {
        return Ok(());
    }
    let ip = state.extract_client_ip(headers);
    let address = ip.as_deref().and_then(canonical_address);
    if address
        .as_deref()
        .is_some_and(|a| address_verified(a, &verified))
    {
        return Ok(());
    }
    let challenge = |message: &str| {
        ApiError::with_detail(
            ErrorCode::Unauthenticated,
            message,
            BTreeMap::from([
                ("stateChanged".to_owned(), json!(false)),
                ("securityQuestionsRequired".to_owned(), json!(true)),
                (
                    "questions".to_owned(),
                    questions
                        .iter()
                        .map(|q| json!({ "position": q.position, "question": q.question }))
                        .collect(),
                ),
            ]),
        )
    };
    let Some(given) = body.get("securityAnswers") else {
        return Err(challenge(
            "security questions must be answered for a sign-in from this address",
        ));
    };
    let answers = given
        .as_array()
        .filter(|a| a.len() == questions.len())
        .and_then(|a| {
            a.iter()
                .map(|v| v.as_str().filter(|s| s.len() <= 1024))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or_else(|| invalid("answer every security question"))?;
    // Every answer is checked, so the response time does not tell which one was wrong.
    let mut correct = true;
    for (question, answer) in questions.iter().zip(answers) {
        correct &=
            verify_password_argon2id(&normalize_answer(answer), &question.answer_hash).await?;
    }
    if !correct {
        let lock_ip = ip.clone().unwrap_or_else(|| "127.0.0.1".to_owned());
        record_failed_login(
            state,
            LoginSurface::Panel,
            login,
            &lock_ip,
            "bad_security_answers",
        )
        .await;
        audit(
            state,
            &principal.username,
            &principal.id,
            "auth.security_questions_failed",
            &principal.username,
            AuditOutcome::Denied,
            ip,
            BTreeMap::new(),
        )
        .await;
        return Err(challenge("the security answers are incorrect"));
    }
    // A full list keeps its entries: the sign-in continues and the address is asked again next time.
    let stored = match address {
        Some(address) => {
            let (db, pid) = (state.require_db()?, principal.id.clone());
            blocking(move || {
                match add_verified_ip(&db, &pid, &address, VerifiedIpSource::Answered, None) {
                    Err(e) if e.code == ErrorCode::LimitExceeded => Ok(false),
                    other => other,
                }
            })
            .await?
        }
        None => false,
    };
    audit(
        state,
        &principal.username,
        &principal.id,
        "auth.security_questions_answered",
        &principal.username,
        AuditOutcome::Ok,
        ip,
        BTreeMap::from([("addressVerified".to_owned(), json!(stored))]),
    )
    .await;
    Ok(())
}

async fn own_session(
    state: &AppState,
    headers: &HeaderMap,
    method: Method,
    path: &str,
) -> Result<CallerContext, ApiError> {
    let caller = state.authenticate(headers, &method, path).await?;
    if caller.session_id.is_none() || !caller.in_person() || caller.is_mailbox {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "principal owner session required",
        ));
    }
    if let Some(account_id) = caller.account_id() {
        let account = state
            .read_account_by_id(account_id)
            .await?
            .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "account not found"))?;
        state
            .assert_account_features(&caller, &account, &["security-policy"])
            .await?;
    }
    Ok(caller)
}

async fn own_view(
    state: &AppState,
    headers: &HeaderMap,
    caller: &CallerContext,
) -> Result<Response, ApiError> {
    let (store, db) = (state.store.clone(), state.require_db()?);
    let pid = caller.principal_id().to_owned();
    let (enabled, questions, addresses) = blocking(move || {
        Ok((
            policy_enabled(&store),
            list_security_questions(&db, &pid)?,
            list_verified_ips(&db, &pid)?,
        ))
    })
    .await?;
    let address = state
        .extract_client_ip(headers)
        .as_deref()
        .and_then(canonical_address);
    let verified = address
        .as_deref()
        .is_some_and(|a| address_verified(a, &addresses));
    Ok(json_response(json!({
        "policy": { "verifiedIpSignIn": enabled },
        "questions": questions
            .iter()
            .map(|q| json!({ "position": q.position, "question": q.question }))
            .collect::<Vec<_>>(),
        "addresses": addresses,
        "client": { "address": address, "verified": verified },
        "limits": {
            "minQuestions": MIN_SECURITY_QUESTIONS,
            "maxQuestions": MAX_SECURITY_QUESTIONS,
            "maxAddresses": MAX_VERIFIED_IPS,
        },
    })))
}

fn exact_keys(body: &Map<String, Value>, keys: &[&str]) -> bool {
    body.len() == keys.len() && keys.iter().all(|k| body.contains_key(*k))
}

pub(crate) async fn get_own(state: &AppState, headers: &HeaderMap) -> Result<Response, ApiError> {
    let caller = own_session(state, headers, Method::GET, ROUTE).await?;
    own_view(state, headers, &caller).await
}

pub(crate) async fn put_own(
    state: &AppState,
    headers: &HeaderMap,
    body: &Map<String, Value>,
) -> Result<Response, ApiError> {
    let caller = own_session(state, headers, Method::PUT, ROUTE).await?;
    if !exact_keys(body, &["currentPassword", "questions"]) {
        return Err(invalid(
            "exactly currentPassword and questions are required",
        ));
    }
    let set = parse_question_set(body.get("questions"))?;
    confirm_own_password(
        state,
        headers,
        &caller,
        body["currentPassword"].as_str(),
        "bad_security_questions_password",
    )
    .await?;
    let mut items = Vec::with_capacity(set.len());
    for (question, answer) in set {
        items.push(SecurityQuestionInput {
            question,
            answer_hash: hash_password_argon2id(&answer).await?,
        });
    }
    let count = items.len();
    let (db, pid) = (state.require_db()?, caller.principal_id().to_owned());
    blocking(move || replace_security_questions(&db, &pid, &items, None)).await?;
    audit(
        state,
        caller.username(),
        caller.principal_id(),
        "auth.security_questions_updated",
        caller.username(),
        AuditOutcome::Ok,
        state.extract_client_ip(headers),
        BTreeMap::from([("questions".to_owned(), json!(count))]),
    )
    .await;
    own_view(state, headers, &caller).await
}

pub(crate) async fn change_addresses(
    state: &AppState,
    headers: &HeaderMap,
    body: &Map<String, Value>,
) -> Result<Response, ApiError> {
    let caller = own_session(state, headers, Method::POST, ADDRESSES_ROUTE).await?;
    if !exact_keys(body, &["action", "address"]) {
        return Err(invalid("exactly action and address are required"));
    }
    let add = match body["action"].as_str() {
        Some("add") => true,
        Some("remove") => false,
        _ => return Err(invalid("action must be add or remove")),
    };
    let address = body["address"]
        .as_str()
        .and_then(parse_entry)
        .ok_or_else(|| invalid("enter an IPv4 or IPv6 address; an IPv4 address may end in *"))?;
    let (db, pid, entry) = (
        state.require_db()?,
        caller.principal_id().to_owned(),
        address.clone(),
    );
    let changed = blocking(move || {
        if add {
            add_verified_ip(&db, &pid, &entry, VerifiedIpSource::Added, None)
        } else {
            remove_verified_ip(&db, &pid, &entry)
        }
    })
    .await?;
    if !add && !changed {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "the address is not in your verified list",
        ));
    }
    audit(
        state,
        caller.username(),
        caller.principal_id(),
        if add {
            "auth.verified_address_added"
        } else {
            "auth.verified_address_removed"
        },
        caller.username(),
        AuditOutcome::Ok,
        state.extract_client_ip(headers),
        BTreeMap::from([("address".to_owned(), json!(address))]),
    )
    .await;
    own_view(state, headers, &caller).await
}

/// Root never reads or sets a user's answers; clearing them lets a user who lost the answers sign in
/// and set new ones.
pub(crate) async fn reset(
    state: &AppState,
    caller: &CallerContext,
    body: &Map<String, Value>,
) -> Result<Value, ApiError> {
    if !caller.in_person() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "a direct root session is required",
        ));
    }
    let username = body
        .get("username")
        .and_then(Value::as_str)
        .map(|u| u.trim().to_lowercase())
        .filter(|u| !u.is_empty() && u.len() <= 320 && body.len() == 1)
        .ok_or_else(|| invalid("exactly username is required"))?;
    let db = state.require_db()?;
    let (username, removed) = blocking(move || {
        let Some(principal) = find_principal_by_username(&db, &username)? else {
            return Err(xpanel_core::XpanelError::new(
                ErrorCode::NotFound,
                "that user was not found",
            ));
        };
        let removed = list_security_questions(&db, &principal.id)?.len();
        replace_security_questions(&db, &principal.id, &[], None)?;
        Ok((principal.username, removed))
    })
    .await?;
    audit(
        state,
        caller.username(),
        caller.principal_id(),
        "server.sec.security_questions.reset",
        &username,
        AuditOutcome::Ok,
        None,
        BTreeMap::from([("removed".to_owned(), json!(removed))]),
    )
    .await;
    Ok(json!({ "username": username, "removed": removed }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(address: &str) -> VerifiedIpRecord {
        VerifiedIpRecord {
            address: address.to_owned(),
            source: VerifiedIpSource::Added,
            created_at: String::new(),
        }
    }

    #[test]
    fn question_sets_are_bounded_distinct_and_normalised() {
        let set = |v: Value| parse_question_set(Some(&v));
        assert!(set(json!([])).unwrap().is_empty());
        assert_eq!(
            set(json!([
                { "question": " First  pet name? ", "answer": "  REX  the Dog " },
                { "question": "City of birth?", "answer": "Amman" },
            ]))
            .unwrap(),
            [
                ("First pet name?".to_owned(), "rex the dog".to_owned()),
                ("City of birth?".to_owned(), "amman".to_owned()),
            ]
        );
        let pair = |q1: &str, a1: &str, q2: &str, a2: &str| {
            set(json!([{ "question": q1, "answer": a1 }, { "question": q2, "answer": a2 }]))
        };
        assert!(set(json!([{ "question": "First pet name?", "answer": "rex" }])).is_err());
        assert!(pair("Short", "rex", "City of birth?", "amman").is_err());
        assert!(pair("First pet name?", "ab", "City of birth?", "amman").is_err());
        assert!(pair("First pet name?", "rex", "first PET name?", "amman").is_err());
        assert!(pair("First pet name?", "same", "City of birth?", "SAME").is_err());
        assert!(pair("First pet name?", "r\nex", "City of birth?", "amman").is_err());
    }

    #[test]
    fn addresses_match_exactly_or_by_the_last_ipv4_part() {
        assert_eq!(
            canonical_address("::ffff:203.0.113.9").as_deref(),
            Some("203.0.113.9")
        );
        assert_eq!(
            parse_entry(" 2001:DB8:0:0::1 ").as_deref(),
            Some("2001:db8::1")
        );
        assert_eq!(parse_entry("203.0.113.*").as_deref(), Some("203.0.113.*"));
        assert!(parse_entry("203.0.*.*").is_none());
        assert!(parse_entry("example.test").is_none());
        assert!(address_verified("203.0.113.9", &[entry("203.0.113.*")]));
        assert!(!address_verified("203.0.114.9", &[entry("203.0.113.*")]));
        assert!(address_verified("2001:db8::1", &[entry("2001:db8::1")]));
    }
}
