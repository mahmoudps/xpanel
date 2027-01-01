//! xMail mailbox security (`/api/webmail/security*`): the signed-in mailbox's own password and
//! authenticator, and the passwords of its devices. The second factor guards xMail sign-in only;
//! IMAP, POP3 and SMTP take the password or a device password, and the device passwords
//! alone when the mailbox says so (`mailbox_access`). The password is the mailbox
//! service user's, saved and applied to Dovecot through `service_users.update`; the authenticator
//! is the mailbox principal's TOTP, checked at `/api/auth/login` on the xMail entry point.

use std::collections::BTreeMap;

use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::Response;
use serde_json::{Map, Value, json};
use xpanel_core::ErrorCode;
use xpanel_db::repos::mailbox_sessions::delete_mailbox_session;
use xpanel_db::repos::principals::{
    PrincipalRecord, complete_totp_enrollment, disable_totp_for_session,
    get_pending_totp_enrollment, get_principal, start_totp_enrollment,
};
use xpanel_db::repos::sessions::{list_sessions_for_principal, revoke_all_sessions_for_principal};
use xpanel_state::{PasswordStrengthPolicy, ServiceUserServices, StoredServiceUser};

use crate::AppState;
use crate::auth::{
    build_totp, check_prompt_limit, consume_second_factor, generate_totp_secret,
    is_password_allowed, new_recovery_codes, record_failed_prompt, render_otpauth_qr_svg,
    seal_totp_secret, unseal_totp_secret, verify_service_password, verify_totp_step,
};
use crate::mailbox_access;
use crate::routes::{ApiError, CallerContext, MailboxContext, json_response};
use crate::session::{clear_session_cookie, now_ms};

fn scope() -> Value {
    json!({ "protects": "xmail-sign-in", "mailProtocols": "password", "appPasswords": true })
}

fn unchanged_with(code: ErrorCode, message: &str, extra: &[(&str, Value)]) -> ApiError {
    let mut detail = BTreeMap::from([("stateChanged".to_owned(), Value::Bool(false))]);
    for (k, v) in extra {
        detail.insert((*k).to_owned(), v.clone());
    }
    ApiError::with_detail(code, message, detail)
}

/// A handed-off session opened the mailbox without its password, and an API token is no
/// interactive sign-in: neither manages the mailbox's own credentials.
fn interactive_session(caller: &CallerContext) -> Result<&str, ApiError> {
    if caller.impersonator.is_some() {
        return Err(unchanged_with(
            ErrorCode::Forbidden,
            "a handed-off session cannot manage mailbox credentials",
            &[("reason", json!("handoff_session"))],
        ));
    }
    match (caller.session_id.as_deref(), &caller.api_token_id) {
        (Some(sid), None) => Ok(sid),
        _ => Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "mailbox security changes require an interactive mailbox session",
        )),
    }
}

fn require_mfa_changes(state: &AppState) -> Result<(), ApiError> {
    if state.mfa_mode() == "disabled" {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "two-factor changes are disabled in development",
        ));
    }
    Ok(())
}

async fn blocking<T: Send + 'static>(
    what: &'static str,
    run: impl FnOnce() -> xpanel_core::Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(run)
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, what))?
        .map_err(ApiError::from_xpanel)
}

/// The panel record of the signed-in user, a mailbox or not.
pub(crate) async fn own_principal(
    state: &AppState,
    caller: &CallerContext,
) -> Result<PrincipalRecord, ApiError> {
    let db = state.require_db()?;
    let pid = caller.principal_id().to_owned();
    blocking("principal lookup failed", move || get_principal(&db, &pid))
        .await?
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Unauthenticated, "principal unavailable"))
}

fn text<'a>(body: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    body.get(key).and_then(Value::as_str)
}

/// Checks the mailbox's current password; a session that is wrong too often is refused for a while.
/// Returns the mailbox's service user.
pub(crate) async fn confirm_password(
    state: &AppState,
    caller: &CallerContext,
    ctx: &MailboxContext,
    password: Option<&str>,
    reason: &str,
) -> Result<StoredServiceUser, ApiError> {
    check_prompt_limit(state, caller).await?;
    let password = password.filter(|p| !p.is_empty()).ok_or_else(|| {
        ApiError::unchanged(
            ErrorCode::Validation,
            "the current mailbox password is required",
        )
    })?;
    let su = state
        .find_service_user_by_login(&ctx.mailbox)
        .await?
        .filter(|su| {
            su.id == ctx.service_user_id && su.account_id == ctx.account_id && su.services.email
        })
        .ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::Forbidden,
                "mailbox identity changed; sign in again",
            )
        })?;
    if !verify_service_password(password, &su.password_hash).await? {
        record_failed_prompt(state, caller, reason).await;
        return Err(ApiError::unchanged(
            ErrorCode::Unauthenticated,
            "the current mailbox password is incorrect",
        ));
    }
    Ok(su)
}

/// Entropy estimate in bits capped at 100: length (a repeat of the previous character adds
/// nothing) times log2 of the character classes used. Same rule as the panel's strength meter.
pub(crate) fn password_strength(password: &str) -> u8 {
    let has = |class: fn(&char) -> bool| password.chars().any(|c| class(&c));
    let pool: u32 = [
        (has(char::is_ascii_lowercase), 26),
        (has(char::is_ascii_uppercase), 26),
        (has(char::is_ascii_digit), 10),
        (
            has(|c| matches!(*c, ' '..='/' | ':'..='@' | '['..='`' | '{'..='~')),
            33,
        ),
        (has(|c| !c.is_ascii()), 100),
    ]
    .iter()
    .filter(|(used, _)| *used)
    .map(|(_, size)| size)
    .sum();
    let mut previous = None;
    let length = password
        .chars()
        .filter(|c| previous.replace(*c) != Some(*c))
        .count();
    if pool == 0 {
        return 0;
    }
    ((length as f64) * f64::from(pool).log2())
        .floor()
        .min(100.0) as u8
}

/// The strongest rule among the services this login signs in to (Password Strength
/// Configuration); a service without its own rule uses the default.
fn required_strength(policy: &PasswordStrengthPolicy, services: &ServiceUserServices) -> u8 {
    let per = &policy.per_service;
    [
        (services.email, per.email),
        (services.ftp, per.ftp),
        (services.webdisk, None),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .map(|(_, rule)| rule.unwrap_or(policy.default))
    .max()
    .unwrap_or(policy.default)
}

/// Refuses a password below the strength that `rule` reads from the saved policy.
pub(crate) async fn assert_strength(
    state: &AppState,
    password: &str,
    rule: impl FnOnce(&PasswordStrengthPolicy) -> u8,
) -> Result<(), ApiError> {
    is_password_allowed(password)?;
    let store = state.store.clone();
    let view = blocking("the password policy could not be read", move || {
        store.get_sign_in_policy()
    })
    .await?;
    let required = rule(&view.policy.unwrap_or_default().password_strength);
    let strength = password_strength(password);
    if strength < required {
        return Err(unchanged_with(
            ErrorCode::Validation,
            &format!("password strength {strength} is below the required {required}"),
            &[
                ("reason", json!("weak_password")),
                ("strength", json!(strength)),
                ("required", json!(required)),
            ],
        ));
    }
    Ok(())
}

/// `GET /api/webmail/security`: the mailbox, the runtime MFA mode and its enrollment.
pub(crate) async fn view(
    state: &AppState,
    caller: &CallerContext,
    ctx: &MailboxContext,
) -> Result<Value, ApiError> {
    let principal = own_principal(state, caller).await?;
    let mfa_mode = state.mfa_mode();
    Ok(json!({
        "mailbox": ctx.mailbox,
        "mfaMode": mfa_mode,
        "totpEnabled": mfa_mode != "disabled" && principal.totp_enabled,
        "enrolled": principal.totp_enabled,
        "secondFactor": scope(),
    }))
}

/// `POST /api/webmail/security/password`: saves the new mailbox password, applies it to the mail
/// server, then ends every session of the mailbox, since each holds the old password for IMAP.
pub(crate) async fn change_password(
    state: &AppState,
    headers: &HeaderMap,
    caller: &CallerContext,
    ctx: &MailboxContext,
    body: &Map<String, Value>,
) -> Result<Response, ApiError> {
    interactive_session(caller)?;
    let next = text(body, "newPassword")
        .filter(|next| Some(*next) != text(body, "currentPassword"))
        .ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::Validation,
                "a new password different from the current one is required",
            )
        })?;
    let su = confirm_password(
        state,
        caller,
        ctx,
        text(body, "currentPassword"),
        "invalid_password_change_reauthentication",
    )
    .await?;
    assert_strength(state, next, |p| required_strength(p, &su.services)).await?;
    if let Err(err) = state
        .store_mutate(
            caller,
            "service_users.update",
            json!({ "id": su.id, "body": { "password": next } }),
        )
        .await
    {
        if err.detail.get("stateChanged") != Some(&Value::Bool(true)) {
            return Err(err);
        }
        let detail = BTreeMap::from([
            ("stateChanged".to_owned(), Value::Bool(true)),
            ("verificationRequired".to_owned(), Value::Bool(true)),
            ("unknownOutcome".to_owned(), Value::Bool(true)),
        ]);
        return Err(ApiError::with_detail(
            ErrorCode::ServiceUnavailable,
            "the new password was saved; its use by the mail server is unverified, so sign in with either password and check again",
            detail,
        ));
    }
    mailbox_access::end_open(state, caller, &ctx.account_id, vec![su.login.clone()]).await;
    let db = state.require_db()?;
    let pid = caller.principal_id().to_owned();
    blocking("the mailbox sessions could not be ended", move || {
        for session in list_sessions_for_principal(&db, &pid)? {
            delete_mailbox_session(&db, &session.id)?;
        }
        revoke_all_sessions_for_principal(&db, &pid)
    })
    .await?;
    let mut resp =
        json_response(json!({ "ok": true, "reauthenticationRequired": true, "scope": scope() }));
    let cookie = clear_session_cookie(
        state.entry_point(),
        state.use_secure_cookies(headers, false, false),
    );
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(header::SET_COOKIE, value);
    }
    Ok(resp)
}

/// `/api/webmail/security/app-passwords`: the passwords of this mailbox's own devices. Making one
/// or changing which passwords mail programs may use asks for the mailbox password; taking one
/// away does not, because it only closes a door.
pub(crate) async fn app_passwords(
    state: &AppState,
    caller: &CallerContext,
    ctx: &MailboxContext,
    change: AppPasswordChange<'_>,
) -> Result<Value, ApiError> {
    interactive_session(caller)?;
    let (account, id) = (&ctx.account_id, &ctx.service_user_id);
    let confirm = |body: &Map<String, Value>| {
        let password = text(body, "password").map(str::to_owned);
        async move {
            let reason = "invalid_app_password_reauthentication";
            confirm_password(state, caller, ctx, password.as_deref(), reason).await
        }
    };
    match change {
        AppPasswordChange::Add(body) => {
            confirm(body).await?;
            mailbox_access::add_password(state, caller, account, id, body).await
        }
        AppPasswordChange::Only(body) => {
            confirm(body).await?;
            mailbox_access::set_only(state, caller, account, id, body).await
        }
        AppPasswordChange::Remove(password_id) => {
            mailbox_access::remove_password(state, caller, account, id, password_id).await
        }
    }
}

pub(crate) enum AppPasswordChange<'a> {
    Add(&'a Map<String, Value>),
    Only(&'a Map<String, Value>),
    Remove(&'a str),
}

/// `POST /api/webmail/security/2fa/setup`: a pending authenticator for this session.
pub(crate) async fn setup(
    state: &AppState,
    caller: &CallerContext,
    ctx: &MailboxContext,
    body: &Map<String, Value>,
) -> Result<Value, ApiError> {
    let sid = interactive_session(caller)?.to_owned();
    require_mfa_changes(state)?;
    let principal = own_principal(state, caller).await?;
    if principal.totp_enabled {
        return Err(ApiError::unchanged(
            ErrorCode::Conflict,
            "two-factor authentication is already enabled",
        ));
    }
    confirm_password(
        state,
        caller,
        ctx,
        text(body, "password"),
        "invalid_two_factor_reauthentication",
    )
    .await?;
    let secret = generate_totp_secret();
    let sealed = seal_totp_secret(&secret, state.server_secret())?;
    let (recovery_codes, recovery_hashes) = new_recovery_codes();
    let db = state.require_db()?;
    let enrollment = blocking("two-factor setup failed", move || {
        start_totp_enrollment(
            &db,
            &principal.id,
            &sid,
            &sealed,
            &recovery_hashes,
            &principal.password_hash,
            None,
        )
    })
    .await?;
    let otpauth_url = build_totp(&secret, &ctx.mailbox, "xMail")?
        .to_url()
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "invalid TOTP URI"))?;
    Ok(json!({
        "secret": secret,
        "qrCodeSvg": render_otpauth_qr_svg(&otpauth_url),
        "otpauthUrl": otpauth_url,
        "recoveryCodes": recovery_codes,
        "expiresAt": enrollment.expires_at,
    }))
}

/// `POST /api/webmail/security/2fa/enable`: one code from the pending authenticator turns it on.
pub(crate) async fn enable(
    state: &AppState,
    caller: &CallerContext,
    body: &Map<String, Value>,
) -> Result<Value, ApiError> {
    let sid = interactive_session(caller)?.to_owned();
    require_mfa_changes(state)?;
    let db = state.require_db()?;
    let pid = caller.principal_id().to_owned();
    let pending = blocking("two-factor lookup failed", {
        let (db, pid, sid) = (db.clone(), pid.clone(), sid.clone());
        move || get_pending_totp_enrollment(&db, &pid, &sid, None)
    })
    .await?
    .ok_or_else(|| {
        ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "2FA setup must be initiated before enabling",
        )
    })?;
    let secret = unseal_totp_secret(&pending.sealed_secret, state.server_secret())?;
    let now_sec = (now_ms() / 1000).max(0) as u64;
    let step =
        verify_totp_step(&secret, text(body, "code").unwrap_or(""), now_sec).ok_or_else(|| {
            ApiError::unchanged(ErrorCode::Validation, "invalid TOTP verification code")
        })?;
    let enabled = blocking("two-factor enable failed", move || {
        complete_totp_enrollment(&db, &pid, &sid, &pending.enrollment_id, step, None)
    })
    .await?;
    if !enabled {
        return Err(ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "two-factor enrollment expired or changed",
        ));
    }
    Ok(json!({ "ok": true, "totpEnabled": true, "scope": scope() }))
}

/// `POST /api/webmail/security/2fa/disable`: the password plus a fresh code or one recovery code.
pub(crate) async fn disable(
    state: &AppState,
    caller: &CallerContext,
    ctx: &MailboxContext,
    body: &Map<String, Value>,
) -> Result<Value, ApiError> {
    let sid = interactive_session(caller)?.to_owned();
    require_mfa_changes(state)?;
    let principal = own_principal(state, caller).await?;
    let sealed = principal
        .totp_secret_enc
        .clone()
        .filter(|_| principal.totp_enabled)
        .ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::PreconditionFailed,
                "two-factor authentication is not enabled",
            )
        })?;
    confirm_password(
        state,
        caller,
        ctx,
        text(body, "password"),
        "invalid_two_factor_reauthentication",
    )
    .await?;
    let db = state.require_db()?;
    let proven = consume_second_factor(
        state,
        &db,
        &principal.id,
        &sealed,
        text(body, "code"),
        text(body, "recoveryCode"),
    )
    .await?;
    if !proven {
        record_failed_prompt(state, caller, "invalid_two_factor_code").await;
        return Err(ApiError::unchanged(
            ErrorCode::Unauthenticated,
            "a fresh two-factor code is required",
        ));
    }
    let disabled = blocking("two-factor disable failed", move || {
        disable_totp_for_session(&db, &principal.id, &sid, &sealed, &principal.password_hash)
    })
    .await?;
    if !disabled {
        return Err(ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "two-factor state changed; authenticate again",
        ));
    }
    Ok(json!({ "ok": true, "totpEnabled": false, "scope": scope() }))
}

#[cfg(test)]
mod tests {
    use super::{password_strength, required_strength};
    use xpanel_state::{PasswordStrengthPerService, PasswordStrengthPolicy, ServiceUserServices};

    #[test]
    fn strength_scores_length_and_character_classes_like_the_panel_meter() {
        assert_eq!(password_strength(""), 0);
        // 8 lowercase letters, "ss" counted once: floor(7 * log2(26)) = 32.
        assert_eq!(password_strength("password"), 32);
        // A repeated character adds nothing.
        assert_eq!(password_strength("aaaaaaaa"), 4);
        // 12 characters from all four ASCII classes: floor(12 * log2(95)) = 78.
        assert_eq!(password_strength("Tr0ub4dor&3x"), 78);
        assert_eq!(password_strength("CorrectHorseBatteryStaple1!"), 100);
        // Non-ASCII adds its own pool of 100.
        assert_eq!(password_strength("كلمةسرية"), 53);
    }

    #[test]
    fn required_strength_is_the_strictest_rule_of_the_signed_in_services() {
        let policy = PasswordStrengthPolicy {
            default: 40,
            per_service: PasswordStrengthPerService {
                panel: None,
                ssh: None,
                email: Some(60),
                ftp: Some(80),
                database: None,
            },
        };
        let mail = ServiceUserServices {
            email: true,
            ftp: false,
            webdisk: false,
        };
        assert_eq!(required_strength(&policy, &mail), 60);
        let mail_ftp = ServiceUserServices { ftp: true, ..mail };
        assert_eq!(required_strength(&policy, &mail_ftp), 80);
        let webdisk = ServiceUserServices {
            email: false,
            ftp: false,
            webdisk: true,
        };
        assert_eq!(required_strength(&policy, &webdisk), 40);
    }
}
