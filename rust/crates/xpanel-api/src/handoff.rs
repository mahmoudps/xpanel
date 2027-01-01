//! Cross-panel one-time handoffs (`xWHM -> xPanel`, `xPanel -> xMail`) and temporary xWHM read-only sign-in links.

use std::collections::BTreeMap;

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use xpanel_core::authz::{ResellerAcl, team_route_allowed};
use xpanel_core::i18n::msgid;
use xpanel_core::{Account, AccountStatus, AuditOutcome, EntryPoint, ErrorCode, Principal};
use xpanel_db::NewAuditEntry;
use xpanel_db::repos::{
    mailbox_sessions::save_handoff_mailbox_session,
    panel_handoffs::{
        ConsumePanelHandoffResult, IssuePanelHandoffInput, PanelHandoffAudience,
        PanelHandoffIssuer, PanelHandoffIssuerEntryPoint, PanelHandoffLanding, PanelHandoffRecord,
        PanelHandoffTarget, consume_panel_handoff, issue_panel_handoff,
    },
    principals::{
        PrincipalKind, PrincipalRecord, find_principal_by_username, get_principal,
        mailbox_principal,
    },
    sessions::{
        AuthenticatedSessionInput, NewSession, SessionImpersonator, create_authenticated_session,
    },
};

use xpanel_os::pages::{self, Symbol};
use xpanel_state::{PanelTemporaryLogin, PanelTemporaryLogins};

use crate::AppState;
use crate::auth::random_token_b64url;
use crate::ingress_gate::issue_gate_cookie_for_xwhm;
use crate::routes::{ApiError, AuditScope, CallerContext, json_status, reader_locale};
use crate::session::{
    HANDOFF_SESSION_TTL_MS, format_ms_iso, format_session_cookie, now_ms, parse_iso_ms,
    session_token_hash,
};
use crate::token_access::member_admitted;

pub const HANDOFF_FORM_MAX_BYTES: usize = 4096;
const TEMP_MARK: &str = "temporary:";

pub fn is_temporary_login(login: Option<&str>) -> bool {
    login.map(|s| s.starts_with(TEMP_MARK)).unwrap_or(false)
}

pub fn temporary_actor(id: &str) -> String {
    format!("{TEMP_MARK}{id}")
}

pub fn handoff_token_hash(raw_token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"xpanel-handoff:v1\0");
    hasher.update(raw_token.as_bytes());
    hex::encode(hasher.finalize())
}

pub fn temporary_login_token_hash(raw_token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"xpanel-temporary-login:v1\0");
    hasher.update(raw_token.as_bytes());
    hex::encode(hasher.finalize())
}

pub fn handoff_landing_path(
    audience: PanelHandoffAudience,
    landing: PanelHandoffLanding,
) -> &'static str {
    match audience {
        PanelHandoffAudience::Xpanel => "/",
        PanelHandoffAudience::Xmail => match landing {
            PanelHandoffLanding::Home => "/",
            PanelHandoffLanding::Calendar => "/?view=calendar",
            PanelHandoffLanding::Contacts => "/?view=contacts",
        },
    }
}

pub fn parse_handoff_form(content_type: Option<&str>, body: &[u8]) -> Option<String> {
    if body.len() > HANDOFF_FORM_MAX_BYTES {
        return None;
    }
    let ct = content_type?.split(';').next()?.trim().to_ascii_lowercase();
    if ct != "application/x-www-form-urlencoded" {
        return None;
    }
    let text = std::str::from_utf8(body).ok()?;
    let mut found: Option<String> = None;
    for (k, v) in url::form_urlencoded::parse(text.as_bytes()) {
        if k != "token" || found.is_some() {
            return None;
        }
        let valid_tok = (32..=128).contains(&v.len())
            && v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if !valid_tok {
            return None;
        }
        found = Some(v.into_owned());
    }
    found
}

fn assert_first_hand_session(caller: &CallerContext) -> Result<(), ApiError> {
    if caller.session_id.is_none() || caller.api_token_id.is_some() || !caller.mfa_verified {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "an interactive signed-in session is required",
        ));
    }
    if caller.impersonator.is_some() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "an impersonated session cannot open another panel",
        ));
    }
    Ok(())
}

pub async fn issue_xpanel_handoff(
    state: &AppState,
    headers: &HeaderMap,
    body: Option<&Value>,
) -> Result<Response, ApiError> {
    if state.entry_point() != Some(EntryPoint::Xwhm) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "route is unavailable on this entry point",
        ));
    }
    let caller = state
        .authenticate(headers, &axum::http::Method::POST, "/api/handoff/xpanel")
        .await?;
    assert_first_hand_session(&caller)?;
    if !caller.is_root() && !caller.is_reseller() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "a server administrator or reseller is required",
        ));
    }
    let obj = body
        .and_then(Value::as_object)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "request body must be JSON"))?;
    if obj.len() != 1 || !obj.contains_key("accountId") {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "only accountId may be supplied",
        ));
    }
    let account_id = obj
        .get("accountId")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            ApiError::unchanged(ErrorCode::Validation, "accountId must be an account id")
        })?;
    let account = state
        .assert_can_access_account(&caller, account_id, "handoff.issue", false)
        .await?;
    let grant = issue_owner_handoff(
        state,
        account,
        caller.principal_id(),
        caller.username(),
        state.extract_client_ip(headers),
    )
    .await?;
    Ok(handoff_grant_response(
        &grant.origin,
        "xpanel",
        &grant.token,
        &grant.expires_at,
    ))
}

/// A single-use sign-in of an account's owner, for the page that sends the browser on with it.
pub(crate) struct OwnerHandoff {
    pub origin: String,
    pub token: String,
    pub expires_at: String,
}

/// Issues the sign-in of the account's owner in the name of `issuer_login`, a root administrator
/// or the reseller of the account.
pub(crate) async fn issue_owner_handoff(
    state: &AppState,
    account: Account,
    issuer_id: &str,
    issuer_login: &str,
    ip: Option<String>,
) -> Result<OwnerHandoff, ApiError> {
    if account.status != AccountStatus::Active {
        let mut detail = BTreeMap::new();
        detail.insert("stateChanged".to_owned(), Value::Bool(false));
        detail.insert(
            "accountStatus".to_owned(),
            serde_json::to_value(account.status).unwrap_or(Value::Null),
        );
        return Err(ApiError::with_detail(
            ErrorCode::Conflict,
            "the account is not active",
            detail,
        ));
    }

    let db = state.require_db()?;
    let uname = account.username.clone();
    let owner = tokio::task::spawn_blocking({
        let db = db.clone();
        move || find_principal_by_username(&db, &uname)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "owner lookup failed"))?
    .map_err(ApiError::from_xpanel)?
    .filter(|p| {
        p.kind == PrincipalKind::User
            && p.account_id.as_deref() == Some(account.id.as_str())
            && !p.disabled
    })
    .ok_or_else(|| {
        ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "the account owner sign-in is unavailable",
        )
    })?;

    if owner.force_password_change {
        return Err(ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "the account owner must change the password first",
        ));
    }
    let target_origin = state.target_origin().ok_or_else(|| {
        ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "the xPanel address is not configured",
        )
    })?;

    let token = random_token_b64url(32);
    let record = tokio::task::spawn_blocking({
        let db = db.clone();
        let th = handoff_token_hash(&token);
        let aid = account.id.clone();
        let pid = owner.id.clone();
        let issuer_pid = issuer_id.to_owned();
        let issuer_login = issuer_login.to_owned();
        move || {
            issue_panel_handoff(
                &db,
                &IssuePanelHandoffInput {
                    token_hash: th,
                    audience: PanelHandoffAudience::Xpanel,
                    target: PanelHandoffTarget::AccountOwner {
                        account_id: aid,
                        principal_id: pid,
                    },
                    landing: PanelHandoffLanding::Home,
                    issuer: PanelHandoffIssuer {
                        principal_id: issuer_pid,
                        entry_point: PanelHandoffIssuerEntryPoint::Xwhm,
                        login: issuer_login,
                        team_member_id: None,
                    },
                },
                None,
            )
        }
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "handoff issuance failed"))?
    .map_err(ApiError::from_xpanel)?;

    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: issuer_login.to_owned(),
                action: "handoff.issued".to_owned(),
                target: format!("account:{}", account.username),
                detail: BTreeMap::from([
                    ("audience".to_owned(), Value::String("xpanel".to_owned())),
                    (
                        "targetKind".to_owned(),
                        Value::String("account-owner".to_owned()),
                    ),
                    ("targetPrincipalId".to_owned(), Value::String(owner.id)),
                    ("accountId".to_owned(), Value::String(account.id.clone())),
                    (
                        "expiresAt".to_owned(),
                        Value::String(record.expires_at.clone()),
                    ),
                ]),
                outcome: AuditOutcome::Ok,
                principal_id: Some(issuer_id.to_owned()),
                ip,
            },
            Some(AuditScope {
                account_id: Some(account.id),
                reseller_id: account.owner_id,
            }),
        )
        .await;

    Ok(OwnerHandoff {
        origin: target_origin.to_owned(),
        token,
        expires_at: record.expires_at,
    })
}

pub async fn issue_xmail_handoff(
    state: &AppState,
    headers: &HeaderMap,
    body: Option<&Value>,
) -> Result<Response, ApiError> {
    if state.entry_point() != Some(EntryPoint::Xpanel) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "route is unavailable on this entry point",
        ));
    }
    let caller = state
        .authenticate(headers, &axum::http::Method::POST, "/api/handoff/xmail")
        .await?;
    assert_first_hand_session(&caller)?;
    if !caller.is_user() || caller.is_mailbox {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "the hosting account owner or a team member with email access is required",
        ));
    }
    let obj = body
        .and_then(Value::as_object)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "request body must be JSON"))?;
    if obj.keys().any(|k| k != "mailbox" && k != "landing") {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "only mailbox and landing may be supplied",
        ));
    }
    let mailbox_raw = obj
        .get("mailbox")
        .and_then(Value::as_str)
        .filter(|s| s.len() <= 254)
        .ok_or_else(|| {
            ApiError::unchanged(ErrorCode::Validation, "mailbox must be an email address")
        })?;
    let mailbox = mailbox_raw.trim().to_ascii_lowercase();
    if !mailbox.contains('@') {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "mailbox must be an email address",
        ));
    }
    let landing = match obj.get("landing").and_then(Value::as_str) {
        None | Some("home") => PanelHandoffLanding::Home,
        Some("calendar") => PanelHandoffLanding::Calendar,
        Some("contacts") => PanelHandoffLanding::Contacts,
        _ => {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "landing must be home, calendar, or contacts",
            ));
        }
    };

    let account_id = caller
        .account_id()
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Forbidden, "hosting account unavailable"))?;
    let account = state
        .assert_can_access_account(&caller, account_id, "handoff.issue", true)
        .await?;
    if account.status != AccountStatus::Active {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "the hosting account is suspended or terminating",
        ));
    }
    state
        .assert_account_features(&caller, &account, &["email-accounts"])
        .await?;
    let su = state
        .find_service_user_by_login(&mailbox)
        .await?
        .filter(|s| s.account_id == account.id && s.services.email)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "mailbox not found"))?;
    let target_origin = state.target_origin().ok_or_else(|| {
        ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "the xMail address is not configured",
        )
    })?;

    let issuer_login = caller
        .team
        .as_ref()
        .map(|t| t.login.clone())
        .unwrap_or_else(|| caller.username().to_owned());
    let team_member_id = caller.team.as_ref().map(|t| t.id.clone());
    let token = random_token_b64url(32);
    let db = state.require_db()?;
    let record = tokio::task::spawn_blocking({
        let db = db.clone();
        let th = handoff_token_hash(&token);
        let aid = account.id.clone();
        let suid = su.id.clone();
        let mbx = mailbox.clone();
        let issuer_pid = caller.principal_id().to_owned();
        let il = issuer_login.clone();
        let tmid = team_member_id.clone();
        move || {
            issue_panel_handoff(
                &db,
                &IssuePanelHandoffInput {
                    token_hash: th,
                    audience: PanelHandoffAudience::Xmail,
                    target: PanelHandoffTarget::Mailbox {
                        account_id: aid,
                        service_user_id: suid,
                        mailbox: mbx,
                    },
                    landing,
                    issuer: PanelHandoffIssuer {
                        principal_id: issuer_pid,
                        entry_point: PanelHandoffIssuerEntryPoint::Xpanel,
                        login: il,
                        team_member_id: tmid,
                    },
                },
                None,
            )
        }
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "handoff issuance failed"))?
    .map_err(ApiError::from_xpanel)?;

    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: issuer_login,
                action: "handoff.issued".to_owned(),
                target: format!("mailbox:{mailbox}"),
                detail: BTreeMap::from([
                    ("audience".to_owned(), Value::String("xmail".to_owned())),
                    ("targetKind".to_owned(), Value::String("mailbox".to_owned())),
                    ("serviceUserId".to_owned(), Value::String(su.id)),
                    ("accountId".to_owned(), Value::String(account.id.clone())),
                    (
                        "expiresAt".to_owned(),
                        Value::String(record.expires_at.clone()),
                    ),
                ]),
                outcome: AuditOutcome::Ok,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: state.extract_client_ip(headers),
            },
            Some(AuditScope {
                account_id: Some(account.id),
                reseller_id: None,
            }),
        )
        .await;

    Ok(handoff_grant_response(
        target_origin,
        "xmail",
        &token,
        &record.expires_at,
    ))
}

fn handoff_grant_response(
    target_origin: &str,
    audience: &str,
    token: &str,
    expires_at: &str,
) -> Response {
    let mut resp = json_status(
        json!({
            "action": format!("{target_origin}/login/handoff"),
            "token": token,
            "expiresAt": expires_at,
            "audience": audience,
        }),
        StatusCode::CREATED,
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    resp
}

pub async fn consume_panel_handoff_login(
    state: &AppState,
    headers: &HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let ep = state.entry_point();
    let audience = match ep {
        Some(EntryPoint::Xpanel) => PanelHandoffAudience::Xpanel,
        Some(EntryPoint::Xmail) => PanelHandoffAudience::Xmail,
        _ => {
            return Err(ApiError::unchanged(
                ErrorCode::NotFound,
                "handoff login is unavailable on this entry point",
            ));
        }
    };
    let ip = state.extract_client_ip(headers);
    let refuse = |reason: &str, record: Option<&PanelHandoffRecord>| {
        let mut detail = BTreeMap::from([("reason".to_owned(), Value::String(reason.to_owned()))]);
        if let Some(rec) = record {
            detail.insert(
                "issuerPrincipalId".to_owned(),
                Value::String(rec.issuer.principal_id.clone()),
            );
            let aid = match &rec.target {
                PanelHandoffTarget::AccountOwner { account_id, .. }
                | PanelHandoffTarget::Mailbox { account_id, .. } => account_id.clone(),
            };
            detail.insert("accountId".to_owned(), Value::String(aid));
        }
        let state_c = state.clone();
        let ip_c = ip.clone();
        let aud_str = audience.as_str().to_owned();
        async move {
            let _ = state_c
                .emit_audit(
                    NewAuditEntry {
                        actor: "anonymous".to_owned(),
                        action: "handoff.refused".to_owned(),
                        target: format!("handoff:{aud_str}"),
                        detail,
                        outcome: AuditOutcome::Denied,
                        principal_id: None,
                        ip: ip_c,
                    },
                    None,
                )
                .await;
            Ok::<Response, ApiError>(
                (
                    StatusCode::SEE_OTHER,
                    [
                        (header::LOCATION, "/login?handoff=failed".to_owned()),
                        (header::CACHE_CONTROL, "no-store".to_owned()),
                        (header::REFERRER_POLICY, "no-referrer".to_owned()),
                    ],
                )
                    .into_response(),
            )
        }
    };

    let origin = headers
        .get("origin")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    // The page `/login/open` of xPanel posts the token a billing program's link carried.
    let own_page =
        audience == PanelHandoffAudience::Xpanel && state.public_origin() == Some(origin);
    if state.issuer_origin() != Some(origin) && !own_page {
        return refuse("origin", None).await;
    }
    let ct = headers.get("content-type").and_then(|v| v.to_str().ok());
    let Some(token) = parse_handoff_form(ct, &body) else {
        return refuse("malformed", None).await;
    };

    let db = state.require_db()?;
    let th = handoff_token_hash(&token);
    let consumed = tokio::task::spawn_blocking({
        let db = db.clone();
        move || consume_panel_handoff(&db, &th, audience, None)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "handoff consume failed"))?
    .map_err(ApiError::from_xpanel)?;

    let record = match consumed {
        ConsumePanelHandoffResult::Consumed(rec) => *rec,
        ConsumePanelHandoffResult::Refused(why) => {
            let reason = match why {
                xpanel_db::repos::panel_handoffs::PanelHandoffRefusal::Unknown => "unknown",
                xpanel_db::repos::panel_handoffs::PanelHandoffRefusal::Expired => "expired",
                xpanel_db::repos::panel_handoffs::PanelHandoffRefusal::Consumed => "consumed",
                xpanel_db::repos::panel_handoffs::PanelHandoffRefusal::Audience => "audience",
            };
            return refuse(reason, None).await;
        }
    };

    if !verify_handoff_record_authority(state, &db, &record).await {
        return refuse("authority", Some(&record)).await;
    }

    let raw_token = random_token_b64url(32);
    let ua = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .unwrap_or_else(|| "xpanel-client".to_owned());
    let expires_at = format_ms_iso(now_ms() + HANDOFF_SESSION_TTL_MS);
    let impersonator = SessionImpersonator {
        principal_id: record.issuer.principal_id.clone(),
        login: record.issuer.login.clone(),
        team_member_id: record.issuer.team_member_id.clone(),
    };

    let (session_id, target_pid, account_id, actor_label, target_label) = match &record.target {
        PanelHandoffTarget::AccountOwner {
            account_id,
            principal_id,
        } => {
            let owner = tokio::task::spawn_blocking({
                let db = db.clone();
                let pid = principal_id.clone();
                move || get_principal(&db, &pid)
            })
            .await
            .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "owner read failed"))?
            .map_err(ApiError::from_xpanel)?;
            let Some(owner) = owner else {
                return refuse("target", Some(&record)).await;
            };
            let sess = tokio::task::spawn_blocking({
                let db = db.clone();
                let th = session_token_hash(&raw_token, ep);
                let exp = expires_at.clone();
                let ip_c = ip.clone();
                let ua_c = ua.clone();
                let imp = impersonator.clone();
                let p = owner.clone();
                move || {
                    create_authenticated_session(
                        &db,
                        &AuthenticatedSessionInput {
                            session: NewSession {
                                principal_id: p.id,
                                token_hash: th,
                                expires_at: exp,
                                ip: ip_c,
                                user_agent: Some(ua_c),
                                mfa_verified: true,
                                impersonator: Some(imp),
                            },
                            expected_password_hash: p.password_hash,
                            expected_totp_enabled: p.totp_enabled,
                            expected_sealed_secret: p.totp_secret_enc,
                        },
                    )
                }
            })
            .await
            .map_err(|_| {
                ApiError::unchanged(ErrorCode::ServiceUnavailable, "session create failed")
            })?
            .map_err(ApiError::from_xpanel)?;
            let Some(sess) = sess else {
                return refuse("target", Some(&record)).await;
            };
            (
                sess.id,
                owner.id,
                account_id.clone(),
                owner.username.clone(),
                format!("principal:{}", owner.username),
            )
        }
        PanelHandoffTarget::Mailbox {
            account_id,
            service_user_id,
            mailbox,
        } => {
            let mbx_username = crate::session::mailbox_principal_username(mailbox);
            let p = tokio::task::spawn_blocking({
                let db = db.clone();
                let aid = account_id.clone();
                move || {
                    mailbox_principal(&db, &mbx_username, crate::auth::DUMMY_PASSWORD_HASH, &aid)
                }
            })
            .await
            .map_err(|_| {
                ApiError::unchanged(ErrorCode::ServiceUnavailable, "mailbox principal failed")
            })?
            .map_err(ApiError::from_xpanel)?;
            let sess = tokio::task::spawn_blocking({
                let db = db.clone();
                let th = session_token_hash(&raw_token, ep);
                let exp = expires_at.clone();
                let ip_c = ip.clone();
                let ua_c = ua.clone();
                let imp = impersonator.clone();
                let p_c = p.clone();
                move || {
                    create_authenticated_session(
                        &db,
                        &AuthenticatedSessionInput {
                            session: NewSession {
                                principal_id: p_c.id,
                                token_hash: th,
                                expires_at: exp,
                                ip: ip_c,
                                user_agent: Some(ua_c),
                                mfa_verified: true,
                                impersonator: Some(imp),
                            },
                            expected_password_hash: p_c.password_hash,
                            expected_totp_enabled: p_c.totp_enabled,
                            expected_sealed_secret: p_c.totp_secret_enc,
                        },
                    )
                }
            })
            .await
            .map_err(|_| {
                ApiError::unchanged(ErrorCode::ServiceUnavailable, "handoff session failed")
            })?
            .map_err(ApiError::from_xpanel)?;
            let Some(sess) = sess else {
                return refuse("target", Some(&record)).await;
            };
            let sid_c = sess.id.clone();
            let mbx_c = mailbox.clone();
            let suid_c = service_user_id.clone();
            let aid_c = account_id.clone();
            tokio::task::spawn_blocking({
                let db = db.clone();
                move || save_handoff_mailbox_session(&db, &sid_c, &mbx_c, &suid_c, &aid_c)
            })
            .await
            .map_err(|_| {
                ApiError::unchanged(ErrorCode::ServiceUnavailable, "handoff mailbox failed")
            })?
            .map_err(ApiError::from_xpanel)?;
            (
                sess.id,
                p.id,
                account_id.clone(),
                mailbox.clone(),
                format!("mailbox:{mailbox}"),
            )
        }
    };

    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: actor_label,
                action: "handoff.consumed".to_owned(),
                target: target_label,
                detail: BTreeMap::from([
                    (
                        "audience".to_owned(),
                        Value::String(audience.as_str().to_owned()),
                    ),
                    ("sessionId".to_owned(), Value::String(session_id)),
                ]),
                outcome: AuditOutcome::Ok,
                principal_id: Some(target_pid),
                ip,
            },
            Some(AuditScope {
                account_id: Some(account_id),
                reseller_id: None,
            }),
        )
        .await;

    let cookie = format_session_cookie(
        &raw_token,
        ep,
        state.use_secure_cookies(headers, false, false),
        (HANDOFF_SESSION_TTL_MS / 1000) as u64,
    );
    let loc = handoff_landing_path(audience, record.landing);
    let mut resp = (
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, loc.to_owned()),
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (header::REFERRER_POLICY, "no-referrer".to_owned()),
        ],
    )
        .into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    Ok(resp)
}

/// Whether whoever issued a sign-in still may. The billing program signs in with a token of its own,
/// in the name of the administrator: a password the administrator has yet to change does not close
/// the customers' links.
fn may_open_accounts(issuer: &PrincipalRecord, login: &str) -> bool {
    let billing = issuer.kind == PrincipalKind::Root && login == crate::billing::ACTOR;
    !issuer.disabled && (billing || !issuer.force_password_change)
}

async fn verify_handoff_record_authority(
    state: &AppState,
    db: &xpanel_db::client::Db,
    record: &PanelHandoffRecord,
) -> bool {
    let issuer_pid = record.issuer.principal_id.clone();
    let Ok(Ok(Some(issuer))) = tokio::task::spawn_blocking({
        let db = db.clone();
        move || get_principal(&db, &issuer_pid)
    })
    .await
    else {
        return false;
    };
    if !may_open_accounts(&issuer, &record.issuer.login) {
        return false;
    }
    match &record.target {
        PanelHandoffTarget::AccountOwner {
            account_id,
            principal_id,
        } => {
            let Ok(Some(acct)) = state.read_account_by_id(account_id).await else {
                return false;
            };
            if acct.status != AccountStatus::Active {
                return false;
            }
            if issuer.kind != PrincipalKind::Root
                && !resells_account(state, &issuer, acct.owner_id.as_deref()).await
            {
                return false;
            }
            let target_pid = principal_id.clone();
            let Ok(Ok(Some(target))) = tokio::task::spawn_blocking({
                let db = db.clone();
                move || get_principal(&db, &target_pid)
            })
            .await
            else {
                return false;
            };
            !target.disabled
                && !target.force_password_change
                && target.account_id.as_deref() == Some(acct.id.as_str())
        }
        PanelHandoffTarget::Mailbox {
            account_id,
            mailbox,
            ..
        } => {
            if issuer.kind != PrincipalKind::User
                || issuer.account_id.as_deref() != Some(account_id.as_str())
                || !member_opens_mail(state, account_id, record.issuer.team_member_id.as_deref())
                    .await
            {
                return false;
            }
            let Ok(Some(acct)) = state.read_account_by_id(account_id).await else {
                return false;
            };
            if acct.status != AccountStatus::Active {
                return false;
            }
            state
                .find_service_user_by_login(mailbox)
                .await
                .ok()
                .flatten()
                .map(|su| su.account_id == acct.id && su.services.email)
                .unwrap_or(false)
        }
    }
}

pub async fn verify_live_impersonation_authority(
    state: &AppState,
    db: &xpanel_db::client::Db,
    impersonator: &SessionImpersonator,
    target_principal: &PrincipalRecord,
) -> bool {
    if is_temporary_login(Some(&impersonator.login)) {
        return temporary_login_active(state, &impersonator.login).await;
    }
    let pid = impersonator.principal_id.clone();
    let Ok(Ok(Some(issuer))) = tokio::task::spawn_blocking({
        let db = db.clone();
        move || get_principal(&db, &pid)
    })
    .await
    else {
        return false;
    };
    if !may_open_accounts(&issuer, &impersonator.login) {
        return false;
    }
    let Some(aid) = target_principal.account_id.as_deref() else {
        return false;
    };
    let Ok(Some(acct)) = state.read_account_by_id(aid).await else {
        return false;
    };
    if acct.status != AccountStatus::Active {
        return false;
    }
    if issuer.account_id.as_deref() == Some(acct.id.as_str()) {
        return member_opens_mail(state, &acct.id, impersonator.team_member_id.as_deref()).await;
    }
    issuer.kind == PrincipalKind::Root
        || resells_account(state, &issuer, acct.owner_id.as_deref()).await
}

/// Whether the team member that opened a mailbox is still admitted with a role that opens one.
/// Without a member the account's owner opened it.
async fn member_opens_mail(state: &AppState, account_id: &str, member_id: Option<&str>) -> bool {
    let Some(member_id) = member_id else {
        return true;
    };
    let (store, account_id) = (state.store.clone(), account_id.to_owned());
    let team = tokio::task::spawn_blocking(move || store.get_account_team(&account_id)).await;
    team.is_ok_and(|team| {
        team.is_ok_and(|team| {
            team.members.iter().any(|m| {
                m.id == member_id
                    && member_admitted(m)
                    && team_route_allowed(&m.roles, "/api/handoff/xmail", "POST")
            })
        })
    })
}

/// Whether the sign-in is the reseller that owns the account, by its own login or by the login
/// of an account with reseller access, and still holds the privilege to open it.
async fn resells_account(state: &AppState, issuer: &PrincipalRecord, owner: Option<&str>) -> bool {
    let reseller = Principal::Reseller {
        id: issuer.id.clone(),
        username: issuer.username.clone(),
        account_id: issuer.account_id.clone(),
    };
    owner == Some(issuer.id.as_str())
        && (issuer.kind == PrincipalKind::Reseller || state.resells(issuer).await.unwrap_or(false))
        && state
            .assert_reseller_privilege(&reseller, Some(ResellerAcl::EditAccount))
            .await
            .is_ok()
}

async fn read_temporary_logins(state: &AppState) -> Result<PanelTemporaryLogins, ApiError> {
    let store = state.store.clone();
    tokio::task::spawn_blocking(move || store.get_panel_temporary_logins())
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "state read failed"))?
        .map_err(ApiError::from_xpanel)
}

async fn temporary_login_active(state: &AppState, login: &str) -> bool {
    let id = &login[TEMP_MARK.len()..];
    let now = format_ms_iso(now_ms());
    read_temporary_logins(state).await.is_ok_and(|saved| {
        let mut links = saved.logins.iter();
        links.any(|l| l.id == id && l.revoked_at.is_none() && l.expires_at > now)
    })
}

/// The link of a token while it still opens a session, or why it does not.
fn unused_link<'a>(
    saved: &'a mut PanelTemporaryLogins,
    token_hash: &str,
    now: &str,
) -> Result<&'a mut PanelTemporaryLogin, LinkRefused> {
    let link = saved
        .logins
        .iter_mut()
        .find(|l| l.token_hash == token_hash)
        .ok_or(LINK_UNKNOWN)?;
    let ended = |why| Err((StatusCode::UNAUTHORIZED, why));
    if link.revoked_at.is_some() {
        ended(msgid("This sign-in link was revoked. Ask for a new one."))
    } else if link.used_at.is_some() {
        ended(msgid(
            "This sign-in link was already used. Ask for a new one.",
        ))
    } else if link.expires_at.as_str() <= now {
        ended(msgid("This sign-in link has expired. Ask for a new one."))
    } else {
        Ok(link)
    }
}

type LinkRefused = (StatusCode, &'static str);

const LINK_UNKNOWN: LinkRefused = (
    StatusCode::NOT_FOUND,
    msgid("This sign-in link does not exist. Check that the whole address was copied."),
);

/// The page of a link in the reader's language, with the button that opens the session when it can.
fn link_page(headers: &HeaderMap, (status, text): LinkRefused) -> Response {
    let ready = status == StatusCode::OK;
    let (symbol, title) = if ready {
        (Symbol::Ready, msgid("Your sign-in link is ready"))
    } else {
        (Symbol::Locked, msgid("This sign-in link does not open"))
    };
    let html = pages::link_page(
        symbol,
        (!ready).then_some(status.as_u16()),
        reader_locale(headers),
        title,
        Some(text),
        ready.then_some(msgid("Open the session")),
    );
    (
        status,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "same-origin"),
            (header::CONTENT_SECURITY_POLICY, pages::PAGE_CSP),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        html,
    )
        .into_response()
}

pub async fn handle_temporary_login(
    state: &AppState,
    headers: &HeaderMap,
    token: &str,
    is_post: bool,
) -> Result<Response, ApiError> {
    if state.entry_point() != Some(EntryPoint::Xwhm) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "temporary login is only available on xWHM",
        ));
    }
    if token.len() != 43
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Ok(link_page(headers, LINK_UNKNOWN));
    }

    let hash = temporary_login_token_hash(token);
    let now = now_ms();
    let link = match unused_link(
        &mut read_temporary_logins(state).await?,
        &hash,
        &format_ms_iso(now),
    ) {
        Ok(link) => link.clone(),
        Err(why) => return Ok(link_page(headers, why)),
    };

    let db = state.require_db()?;
    let issuer_id = link.issuer_id.clone();
    let issuer = tokio::task::spawn_blocking({
        let db = db.clone();
        move || get_principal(&db, &issuer_id)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "issuer lookup failed"))?
    .map_err(ApiError::from_xpanel)?;
    let Some(issuer) =
        issuer.filter(|p| p.kind == PrincipalKind::Root && !p.disabled && !p.force_password_change)
    else {
        let why = msgid(
            "This sign-in link does not work: its administrator is disabled or must set a new password first.",
        );
        return Ok(link_page(headers, (StatusCode::FORBIDDEN, why)));
    };

    if !is_post {
        let what = msgid("This link opens a read-only session of xWHM for a limited time.");
        return Ok(link_page(headers, (StatusCode::OK, what)));
    }

    if let Some(public_origin) = state.public_origin() {
        let origin = headers.get("origin").and_then(|v| v.to_str().ok());
        if origin != Some(public_origin) {
            let why = msgid("Open this sign-in link at the address it was sent with.");
            return Ok(link_page(headers, (StatusCode::FORBIDDEN, why)));
        }
    }

    // One step decides which of two uses opens the session.
    let store = state.store.clone();
    let refused = tokio::task::spawn_blocking(move || {
        let used_at = format_ms_iso(now_ms());
        let mut refused = None;
        store
            .change_panel_temporary_logins(|saved| match unused_link(saved, &hash, &used_at) {
                Ok(link) => {
                    link.used_at = Some(used_at.clone());
                    Some(())
                }
                Err(why) => {
                    refused = Some(why);
                    None
                }
            })
            .map(|_| refused)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "state write failed"))?
    .map_err(ApiError::from_xpanel)?;
    if let Some(why) = refused {
        return Ok(link_page(headers, why));
    }

    let raw_token = random_token_b64url(32);
    let ip = state.extract_client_ip(headers);
    let ua = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .unwrap_or_else(|| "xpanel-client".to_owned());
    let actor = temporary_actor(&link.id);
    let session = tokio::task::spawn_blocking({
        let db = db.clone();
        let th = session_token_hash(&raw_token, Some(EntryPoint::Xwhm));
        let exp = link.expires_at.clone();
        let ip_c = ip.clone();
        let act_c = actor.clone();
        let p = issuer.clone();
        move || {
            create_authenticated_session(
                &db,
                &AuthenticatedSessionInput {
                    session: NewSession {
                        principal_id: p.id.clone(),
                        token_hash: th,
                        expires_at: exp,
                        ip: ip_c,
                        user_agent: Some(ua),
                        mfa_verified: true,
                        impersonator: Some(SessionImpersonator {
                            principal_id: p.id,
                            login: act_c,
                            team_member_id: None,
                        }),
                    },
                    expected_password_hash: p.password_hash,
                    expected_totp_enabled: p.totp_enabled,
                    expected_sealed_secret: p.totp_secret_enc,
                },
            )
        }
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "session creation failed"))?
    .map_err(ApiError::from_xpanel)?
    .ok_or_else(|| ApiError::unchanged(ErrorCode::Forbidden, "session creation rejected"))?;

    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor,
                action: "temporary_login.opened".to_owned(),
                target: format!("temporary-login:{}", link.id),
                detail: BTreeMap::from([
                    ("sessionId".to_owned(), Value::String(session.id)),
                    (
                        "expiresAt".to_owned(),
                        Value::String(link.expires_at.clone()),
                    ),
                ]),
                outcome: AuditOutcome::Ok,
                principal_id: Some(issuer.id),
                ip,
            },
            None,
        )
        .await;

    let secure = state.use_secure_cookies(headers, false, false);
    let max_age_sec = parse_iso_ms(&link.expires_at)
        .map(|exp| ((exp - now).max(1000) / 1000) as u64)
        .unwrap_or(1800);
    let session_cookie =
        format_session_cookie(&raw_token, Some(EntryPoint::Xwhm), secure, max_age_sec);
    let mut resp = (
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, "/whm".to_owned()),
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (header::REFERRER_POLICY, "no-referrer".to_owned()),
        ],
    )
        .into_response();
    if let Ok(val) = HeaderValue::from_str(&session_cookie) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    if let Some(gate_cookie) = issue_gate_cookie_for_xwhm(state, secure).await
        && let Ok(val) = HeaderValue::from_str(&gate_cookie)
    {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    Ok(resp)
}
