//! Sign-in with a passkey (WebAuthn), on all three panels, and a passkey as the proof of identity
//! before a root terminal.
//!
//! A ceremony lives in memory for five minutes under a random value only the browser that started
//! it holds, in a cookie, and is taken once. The device always checks its user (`userVerification:
//! required`), so a passkey stands for the password and the second factor together. The sign-in
//! page names no user: the device tells which passkey it holds, so the page reveals nobody.
//!
//! A passkey belongs to the host name of the panel. The password keeps working beside it, which is
//! the way back when a device is lost.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use axum::http::{HeaderMap, HeaderValue, Method, header};
use axum::response::Response;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use url::Url;
use uuid::Uuid;
use webauthn_rs::prelude::{
    DiscoverableAuthentication, DiscoverableKey, Passkey, PasskeyAuthentication,
    PasskeyRegistration, PublicKeyCredential, RegisterPublicKeyCredential, Webauthn,
    WebauthnBuilder,
};
use webauthn_rs_proto::ResidentKeyRequirement;
use xpanel_core::{AccountStatus, AuditOutcome, EntryPoint, ErrorCode};
use xpanel_db::NewAuditEntry;
use xpanel_db::client::Db;
use xpanel_db::repos::lockouts::LoginSurface;
use xpanel_db::repos::passkeys::{
    MAX_PASSKEYS, NewPasskey, PasskeyMailbox, PasskeyRecord, add_passkey, find_passkey,
    list_passkeys, remove_passkey, use_passkey,
};
use xpanel_db::repos::principals::get_principal;

use crate::AppState;
use crate::auth::{
    MailboxSignIn, check_login_lockout, check_prompt_limit, client_ip_or_loopback,
    confirm_own_password, confirm_own_second_factor, finish_mailbox_sign_in, finish_panel_sign_in,
    panel_second_factor_enrolled, random_token_b64url, record_failed_login, record_failed_prompt,
};
use crate::mailbox_security::own_principal;
use crate::routes::{ApiError, CallerContext, json_response, reject_unknown_keys};
use crate::session::{now_ms, parse_cookies, sha256_hex};

const CEREMONY_TTL_MS: i64 = 5 * 60_000;
const MAX_CEREMONIES: usize = 512;
const ROUTE: &str = "/api/auth/passkeys";
/// Stands in the sign-in history for a passkey nobody here has; no user can have this name.
const UNKNOWN_LOGIN: &str = "(passkey)";

enum Purpose {
    Add {
        principal_id: String,
        session_id: String,
        mailbox: Option<PasskeyMailbox>,
        state: PasskeyRegistration,
    },
    SignIn(DiscoverableAuthentication),
    Confirm {
        principal_id: String,
        session_id: String,
        state: PasskeyAuthentication,
    },
}

struct Ceremony {
    entry_point: Option<EntryPoint>,
    host: String,
    purpose: Purpose,
    expires_at_ms: i64,
}

/// The ceremonies in progress, by the hash of their browser's cookie.
#[derive(Default)]
pub struct Ceremonies(Mutex<HashMap<String, Ceremony>>);

impl std::fmt::Debug for Ceremonies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ceremonies")
    }
}

impl Ceremonies {
    fn insert(&self, key: String, ceremony: Ceremony) {
        let mut open = self.0.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|_, c| c.expires_at_ms > now_ms());
        // A full table drops its oldest ceremony: one client cannot close the sign-in to others.
        if open.len() >= MAX_CEREMONIES
            && let Some(oldest) = open
                .iter()
                .min_by_key(|(_, c)| c.expires_at_ms)
                .map(|(k, _)| k.clone())
        {
            open.remove(&oldest);
        }
        open.insert(key, ceremony);
    }

    fn take(&self, key: &str) -> Option<Ceremony> {
        let mut open = self.0.lock().unwrap_or_else(|e| e.into_inner());
        open.remove(key).filter(|c| c.expires_at_ms > now_ms())
    }
}

fn refused(message: &str) -> ApiError {
    ApiError::unchanged(ErrorCode::Unauthenticated, message)
}

fn expired() -> ApiError {
    refused("the passkey request has expired; try again")
}

fn not_accepted() -> ApiError {
    refused("this passkey was not accepted")
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> xpanel_core::Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "passkey lookup failed"))?
        .map_err(ApiError::from_xpanel)
}

/// The panel's host name; none for an address that browsers offer no passkeys for.
fn panel_host(origin: Option<&str>) -> Option<(Url, String)> {
    let origin = Url::parse(origin?).ok().filter(|o| o.scheme() == "https")?;
    let host = origin.domain()?.to_owned();
    Some((origin, host))
}

/// Whether the sign-in page of this panel can offer passkeys.
pub(crate) fn offered(state: &AppState) -> bool {
    panel_host(state.public_origin()).is_some()
}

fn webauthn(state: &AppState) -> Result<(Webauthn, String), ApiError> {
    let unavailable = || {
        ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "passkeys need the panel to be opened by its name over HTTPS",
        )
    };
    let (origin, host) = panel_host(state.public_origin()).ok_or_else(unavailable)?;
    let built = WebauthnBuilder::new(&host, &origin)
        .and_then(|b| b.rp_name("xPanel").build())
        .map_err(|_| unavailable())?;
    Ok((built, host))
}

fn cookie_name(secure: bool) -> &'static str {
    if secure {
        "__Host-xpanel_passkey"
    } else {
        "xpanel_passkey"
    }
}

/// Keeps a ceremony and answers with its options and the cookie that binds it to this browser.
fn begin(
    state: &AppState,
    headers: &HeaderMap,
    host: String,
    purpose: Purpose,
    options: impl serde::Serialize,
) -> Result<Response, ApiError> {
    let options = serde_json::to_value(options).map_err(|_| {
        ApiError::unchanged(ErrorCode::ServiceUnavailable, "passkey options failed")
    })?;
    let binding = random_token_b64url(32);
    state.auth_cache.passkey_ceremonies.insert(
        sha256_hex(&binding),
        Ceremony {
            entry_point: state.entry_point(),
            host,
            purpose,
            expires_at_ms: now_ms() + CEREMONY_TTL_MS,
        },
    );
    let secure = state.use_secure_cookies(headers, false, false);
    let cookie = format!(
        "{}={binding}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}{}",
        cookie_name(secure),
        CEREMONY_TTL_MS / 1000,
        if secure { "; Secure" } else { "" }
    );
    let mut response = json_response(json!({ "publicKey": options["publicKey"] }));
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// Takes this browser's ceremony, once, on the panel and address it was started on.
fn take(state: &AppState, headers: &HeaderMap, host: &str) -> Result<Purpose, ApiError> {
    let secure = state.use_secure_cookies(headers, false, false);
    parse_cookies(headers.get(header::COOKIE).and_then(|v| v.to_str().ok()))
        .get(cookie_name(secure))
        .and_then(|v| state.auth_cache.passkey_ceremonies.take(&sha256_hex(v)))
        .filter(|c| c.entry_point == state.entry_point() && c.host == host)
        .map(|c| c.purpose)
        .ok_or_else(expired)
}

fn credential<T: DeserializeOwned>(value: Option<&Value>) -> Result<T, ApiError> {
    value
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .ok_or_else(|| {
            ApiError::unchanged(ErrorCode::Validation, "the passkey answer is not complete")
        })
}

fn stored(record: &PasskeyRecord) -> Result<Passkey, ApiError> {
    serde_json::from_str(&record.credential).map_err(|_| {
        ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            "a saved passkey is not readable",
        )
    })
}

fn text_of(key: &Passkey) -> Result<String, ApiError> {
    serde_json::to_string(key).map_err(|_| {
        ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            "the passkey could not be saved",
        )
    })
}

/// Writes down the use of a passkey that was just checked.
async fn used(
    state: &AppState,
    record: PasskeyRecord,
    mut key: Passkey,
    result: &webauthn_rs::prelude::AuthenticationResult,
) -> Result<(), ApiError> {
    key.update_credential(result);
    let (db, text) = (state.require_db()?, text_of(&key)?);
    if blocking(move || use_passkey(&db, &record, &text)).await? {
        Ok(())
    } else {
        Err(not_accepted())
    }
}

/// The signed-in person's own browser session: no team member, hand-over or API token.
async fn own_session(
    state: &AppState,
    headers: &HeaderMap,
    method: &Method,
) -> Result<(CallerContext, String), ApiError> {
    let caller = state.authenticate(headers, method, ROUTE).await?;
    match caller.session_id.clone() {
        Some(session)
            if caller.impersonator.is_none()
                && caller.team.is_none()
                && caller.api_token_id.is_none() =>
        {
            Ok((caller, session))
        }
        _ => Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "principal owner session required",
        )),
    }
}

async fn passkeys_of(state: &AppState, principal: &str) -> Result<Vec<PasskeyRecord>, ApiError> {
    let (db, principal) = (state.require_db()?, principal.to_owned());
    blocking(move || list_passkeys(&db, Some(&principal))).await
}

async fn audit(
    state: &AppState,
    headers: &HeaderMap,
    action: &str,
    caller: &CallerContext,
    name: &str,
) {
    let who = caller.mailbox.as_deref().filter(|_| caller.is_mailbox);
    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: who.unwrap_or(caller.username()).to_owned(),
                action: action.to_owned(),
                target: match who {
                    Some(mailbox) => format!("mailbox:{mailbox}"),
                    None => format!("principal:{}", caller.username()),
                },
                detail: BTreeMap::from([("passkey".to_owned(), json!(name))]),
                outcome: AuditOutcome::Ok,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: Some(client_ip_or_loopback(state, headers)),
            },
            None,
        )
        .await;
}

fn shown(record: &PasskeyRecord) -> Value {
    json!({
        "id": record.id,
        "name": record.name,
        "host": record.host,
        "createdAt": record.created_at,
        "lastUsedAt": record.last_used_at,
    })
}

/// `GET /api/auth/passkeys`: the caller's passkeys, and whether this address can have any.
pub(crate) async fn list_own(state: &AppState, headers: &HeaderMap) -> Result<Response, ApiError> {
    let (caller, _) = own_session(state, headers, &Method::GET).await?;
    let host = panel_host(state.public_origin()).map(|(_, host)| host);
    let mine = passkeys_of(state, caller.principal_id()).await?;
    let principal = own_principal(state, &caller).await?;
    Ok(json_response(json!({
        "available": host.is_some(),
        "secondFactor": panel_second_factor_enrolled(state, &principal),
        "host": host,
        "limit": MAX_PASSKEYS,
        "passkeys": mine.iter().map(shown).collect::<Vec<_>>(),
    })))
}

/// `POST /api/auth/passkeys/start`: exactly `currentPassword`, and `totpCode` or `recoveryCode`
/// where the user signs in with a second factor, which a passkey stands for later.
pub(crate) async fn start_adding(
    state: &AppState,
    headers: &HeaderMap,
    body: &Map<String, Value>,
) -> Result<Response, ApiError> {
    let (caller, session_id) = own_session(state, headers, &Method::POST).await?;
    let keys = ["currentPassword", "totpCode", "recoveryCode"];
    reject_unknown_keys(body, &keys, "a new passkey")?;
    let (webauthn, host) = webauthn(state)?;
    let password = body.get("currentPassword").and_then(Value::as_str);
    let mailbox = if caller.is_mailbox {
        let ctx = state.authorize_mailbox(&caller, &[]).await?;
        let user = crate::mailbox_security::confirm_password(
            state,
            &caller,
            &ctx,
            password,
            "passkey_add",
        )
        .await?;
        let principal = own_principal(state, &caller).await?;
        confirm_own_second_factor(state, &caller, &principal, body).await?;
        Some(PasskeyMailbox {
            address: ctx.mailbox,
            service_user_id: user.id,
            password_digest: sha256_hex(&user.password_hash),
        })
    } else {
        let principal = confirm_own_password(state, &caller, password, "passkey_add").await?;
        confirm_own_second_factor(state, &caller, &principal, body).await?;
        None
    };
    let mine = passkeys_of(state, caller.principal_id()).await?;
    if mine.len() >= MAX_PASSKEYS {
        return Err(ApiError::unchanged(
            ErrorCode::LimitExceeded,
            format!("at most {MAX_PASSKEYS} passkeys can be added"),
        ));
    }
    let known = mine
        .iter()
        .filter(|p| p.host == host)
        .map(|p| stored(p).map(|key| key.cred_id().clone()))
        .collect::<Result<Vec<_>, _>>()?;
    let person = Uuid::parse_str(caller.principal_id()).map_err(|_| {
        ApiError::unchanged(ErrorCode::ServiceUnavailable, "the user has no valid id")
    })?;
    let login = mailbox
        .as_ref()
        .map_or(caller.username(), |m| m.address.as_str());
    let (mut options, registration) = webauthn
        .start_passkey_registration(person, login, login, Some(known))
        .map_err(|_| {
            ApiError::unchanged(ErrorCode::ServiceUnavailable, "passkey options failed")
        })?;
    // The sign-in page asks for no name, so the device has to keep the passkey with its user.
    if let Some(selection) = options.public_key.authenticator_selection.as_mut() {
        selection.resident_key = Some(ResidentKeyRequirement::Required);
        selection.require_resident_key = true;
    }
    let purpose = Purpose::Add {
        principal_id: caller.principal_id().to_owned(),
        session_id,
        mailbox,
        state: registration,
    };
    begin(state, headers, host, purpose, options)
}

/// `POST /api/auth/passkeys/finish`: exactly `name` and `credential`.
pub(crate) async fn finish_adding(
    state: &AppState,
    headers: &HeaderMap,
    body: &Map<String, Value>,
) -> Result<Response, ApiError> {
    let (caller, session) = own_session(state, headers, &Method::POST).await?;
    reject_unknown_keys(body, &["name", "credential"], "a new passkey")?;
    let (webauthn, host) = webauthn(state)?;
    let answer: RegisterPublicKeyCredential = credential(body.get("credential"))?;
    let name = body.get("name").and_then(Value::as_str).unwrap_or_default();
    let Purpose::Add {
        principal_id,
        session_id,
        mailbox,
        state: registration,
    } = take(state, headers, &host)?
    else {
        return Err(expired());
    };
    if principal_id != caller.principal_id() || session_id != session {
        return Err(expired());
    }
    let key = webauthn
        .finish_passkey_registration(&answer, &registration)
        .map_err(|_| not_accepted())?;
    let new = NewPasskey {
        principal_id,
        credential_id: URL_SAFE_NO_PAD.encode(key.cred_id()),
        credential: text_of(&key)?,
        host,
        name: name.to_owned(),
        mailbox,
    };
    let db = state.require_db()?;
    let added = blocking(move || add_passkey(&db, &new)).await?;
    audit(state, headers, "auth.passkey_added", &caller, &added.name).await;
    Ok(json_response(json!({ "passkey": shown(&added) })))
}

/// `DELETE /api/auth/passkeys/{id}`.
pub(crate) async fn remove_own(
    state: &AppState,
    headers: &HeaderMap,
    id: &str,
) -> Result<Response, ApiError> {
    let (caller, _) = own_session(state, headers, &Method::DELETE).await?;
    let db = state.require_db()?;
    let (id, principal) = (id.to_owned(), caller.principal_id().to_owned());
    let removed = blocking(move || remove_passkey(&db, &id, Some(&principal)))
        .await?
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "passkey not found"))?;
    audit(
        state,
        headers,
        "auth.passkey_removed",
        &caller,
        &removed.name,
    )
    .await;
    Ok(json_response(json!({ "ok": true })))
}

/// `POST /api/auth/passkeys/sign-in`: the options of a sign-in, the same for every visitor.
pub(crate) async fn start_sign_in(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let ip = client_ip_or_loopback(state, headers);
    if !state.auth_cache.allow_context_request(&ip).await {
        return Err(ApiError::custom_status(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "RATE_LIMITED",
            "too many authentication context requests",
        ));
    }
    let (webauthn, host) = webauthn(state)?;
    let (options, sign_in) = webauthn.start_discoverable_authentication().map_err(|_| {
        ApiError::unchanged(ErrorCode::ServiceUnavailable, "passkey options failed")
    })?;
    begin(state, headers, host, Purpose::SignIn(sign_in), options)
}

/// `POST /api/auth/login` with `passkey`: opens the session of the passkey's user.
pub(crate) async fn redeem(
    state: &AppState,
    headers: &HeaderMap,
    body: &Map<String, Value>,
) -> Result<Response, ApiError> {
    reject_unknown_keys(body, &["passkey"], "a passkey sign-in")?;
    let (webauthn, host) = webauthn(state)?;
    let answer: PublicKeyCredential = credential(body.get("passkey"))?;
    let Purpose::SignIn(sign_in) = take(state, headers, &host)? else {
        return Err(expired());
    };
    let ip = client_ip_or_loopback(state, headers);
    let surface = match state.entry_point() {
        Some(EntryPoint::Xmail) => LoginSurface::Webmail,
        _ => LoginSurface::Panel,
    };
    let db = state.require_db()?;
    let found = match webauthn.identify_discoverable_authentication(&answer) {
        Ok((person, id)) => {
            let (person, id) = (person.to_string(), URL_SAFE_NO_PAD.encode(id));
            blocking(move || {
                let record = find_passkey(&db, &id)?;
                let Some(record) = record.filter(|p| p.principal_id == person && p.host == host)
                else {
                    return Ok(None);
                };
                Ok(get_principal(&db, &record.principal_id)?.map(|user| (record, user)))
            })
            .await?
        }
        Err(_) => None,
    };
    let Some((record, user)) = found else {
        check_login_lockout(state, UNKNOWN_LOGIN, &ip).await?;
        record_failed_login(state, surface, UNKNOWN_LOGIN, &ip, "unknown_passkey").await;
        return Err(not_accepted());
    };
    let login = match &record.mailbox {
        Some(mailbox) => mailbox.address.clone(),
        None => user.username.to_lowercase(),
    };
    check_login_lockout(state, &login, &ip).await?;
    let key = stored(&record)?;
    let Ok(result) = webauthn.finish_discoverable_authentication_v2(
        &answer,
        sign_in,
        DiscoverableKey::from(&key),
    ) else {
        record_failed_login(state, surface, &login, &ip, "bad_passkey").await;
        return Err(not_accepted());
    };
    let admitted = if user.disabled {
        None
    } else {
        state.admitted(user).await?
    };
    let Some(user) = admitted else {
        record_failed_login(state, surface, &login, &ip, "wrong_entry_point").await;
        return Err(not_accepted());
    };
    let Some(mailbox) = record.mailbox.clone() else {
        used(state, record, key, &result).await?;
        return finish_panel_sign_in(state, headers, &user, &login).await;
    };
    // The mailbox as it is now: the same user with the same password, in an active account.
    let mailbox_user = state
        .find_service_user_by_login(&mailbox.address)
        .await?
        .filter(|u| {
            u.services.email
                && u.id == mailbox.service_user_id
                && sha256_hex(&u.password_hash) == mailbox.password_digest
        });
    let Some(mailbox_user) = mailbox_user else {
        record_failed_login(state, surface, &login, &ip, "outdated_passkey").await;
        return Err(refused(
            "this passkey no longer opens the mailbox, because its password was changed; sign in with the password and add the passkey again",
        ));
    };
    let account = state.read_account_by_id(&mailbox_user.account_id).await?;
    let Some(account) = account.filter(|a| a.status == AccountStatus::Active) else {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "hosting account is suspended or terminating",
        ));
    };
    used(state, record, key, &result).await?;
    finish_mailbox_sign_in(
        state,
        headers,
        &user,
        &MailboxSignIn {
            mailbox: &mailbox.address,
            service_user_id: &mailbox_user.id,
            account_id: &account.id,
            password: None,
            mfa_verified: true,
        },
    )
    .await
}

/// `POST /api/auth/passkeys/confirm`: the options to confirm the signed-in user once more.
pub(crate) async fn start_confirming(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let (caller, session_id) = own_session(state, headers, &Method::POST).await?;
    let (webauthn, host) = webauthn(state)?;
    let keys = passkeys_of(state, caller.principal_id()).await?;
    let keys = keys
        .iter()
        .filter(|p| p.host == host)
        .map(stored)
        .collect::<Result<Vec<_>, _>>()?;
    if keys.is_empty() {
        return Err(ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "you have no passkey for this panel address",
        ));
    }
    let (options, confirmation) = webauthn.start_passkey_authentication(&keys).map_err(|_| {
        ApiError::unchanged(ErrorCode::ServiceUnavailable, "passkey options failed")
    })?;
    let purpose = Purpose::Confirm {
        principal_id: caller.principal_id().to_owned(),
        session_id,
        state: confirmation,
    };
    begin(state, headers, host, purpose, options)
}

/// Checks the answer to [`start_confirming`] in place of the password and the second factor.
pub(crate) async fn confirm_own_passkey(
    state: &AppState,
    headers: &HeaderMap,
    caller: &CallerContext,
    answer: &Value,
    reason: &str,
) -> Result<(), ApiError> {
    check_prompt_limit(state, caller).await?;
    let (webauthn, host) = webauthn(state)?;
    let answer: PublicKeyCredential = credential(Some(answer))?;
    let Purpose::Confirm {
        principal_id,
        session_id,
        state: confirmation,
    } = take(state, headers, &host)?
    else {
        return Err(expired());
    };
    if principal_id != caller.principal_id()
        || Some(session_id.as_str()) != caller.session_id.as_deref()
    {
        return Err(expired());
    }
    let id = URL_SAFE_NO_PAD.encode(answer.get_credential_id());
    let mine = passkeys_of(state, &principal_id).await?;
    let record = mine
        .into_iter()
        .find(|p| p.credential_id == id && p.host == host);
    let result = webauthn.finish_passkey_authentication(&answer, &confirmation);
    let (Some(record), Ok(result)) = (record, result) else {
        record_failed_prompt(state, caller, reason).await;
        return Err(not_accepted());
    };
    let key = stored(&record)?;
    used(state, record, key, &result).await
}

/// Everybody's passkeys, for the administrator.
pub(crate) fn everybody(db: &Db) -> xpanel_core::Result<Value> {
    let mut all = Vec::new();
    for record in list_passkeys(db, None)? {
        let mut row = shown(&record);
        row["username"] = match &record.mailbox {
            Some(mailbox) => json!(mailbox.address),
            None => json!(get_principal(db, &record.principal_id)?.map(|p| p.username)),
        };
        all.push(row);
    }
    Ok(json!({ "passkeys": all }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_name_over_https_can_have_passkeys() {
        let host = |origin| panel_host(origin).map(|(_, host)| host);
        assert_eq!(
            host(Some("https://panel.example.test:2087")),
            Some("panel.example.test".to_owned())
        );
        assert_eq!(host(Some("http://panel.example.test:2087")), None);
        assert_eq!(host(Some("https://192.0.2.4:2087")), None);
        assert_eq!(host(Some("https://[2001:db8::4]:2087")), None);
        assert_eq!(host(None), None);
    }

    #[test]
    fn a_ceremony_is_taken_once_and_a_full_table_drops_the_oldest() {
        let origin = Url::parse("https://panel.example.test").unwrap();
        let webauthn = WebauthnBuilder::new("panel.example.test", &origin)
            .and_then(WebauthnBuilder::build)
            .unwrap();
        let ceremony = |expires_at_ms| Ceremony {
            entry_point: None,
            host: "panel.example.test".to_owned(),
            purpose: Purpose::SignIn(webauthn.start_discoverable_authentication().unwrap().1),
            expires_at_ms,
        };
        let open = Ceremonies::default();
        let soon = now_ms() + 60_000;
        open.insert("late".to_owned(), ceremony(now_ms() - 1));
        assert!(open.take("late").is_none());
        for n in 0..=MAX_CEREMONIES as i64 {
            open.insert(n.to_string(), ceremony(soon + n));
        }
        assert!(open.take("0").is_none(), "the oldest made room");
        assert!(open.take("1").is_some());
        assert!(open.take("1").is_none(), "a ceremony counts once");
    }
}
