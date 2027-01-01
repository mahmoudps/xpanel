//! xMail (`:12096`) sealed mailbox `/api/webmail/*` route handlers.
//!
//! Covers:
//! - `/api/webmail/context` & `/api/webmail/compose-draft`
//! - `/api/webmail/inbox*`, `/api/webmail/messages*`,
//!   `/api/webmail/attachment-workspace`, `/api/webmail/attachment-download/{token}`
//! - `/api/webmail/drafts`, `/api/webmail/send`, `/api/webmail/search*`,
//!   `/api/webmail/track-delivery`
//! - `/api/webmail/folders*`, `/api/webmail/disk-usage*`,
//!   `/api/webmail/connect-devices*`, `/api/webmail/dav-config*`
//! - `/api/webmail/forwarders`, `/api/webmail/spam-preferences`,
//!   `/api/webmail/mailing-lists*`, `/api/webmail/boxtrapper*`
//! - `/api/webmail/security/*`, `/api/webmail/preferences`, `/api/webmail/mailbox-settings`
//! - `/api/webmail/identities*`, `/api/webmail/vacation`, `/api/webmail/autoresponder`,
//!   `/api/webmail/filters*`, `/api/webmail/contacts*`, `/api/webmail/contact-groups`,
//!   `/api/webmail/calendars*`

use super::{
    ApiError, AuditScope, CallerContext, MailboxContext, ensure_allowed_single_query,
    ensure_no_query, is_canonical_uuid, is_safe_bounded_text, json_response, json_status,
    parse_json_object, parse_json_value, parse_query_pairs, reject_unknown_keys,
    require_entry_point,
};
use crate::AppState;
use crate::mailbox_security::AppPasswordChange;
use crate::session::RequestMeta;
use axum::Extension;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{OriginalUri, Path, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use axum::routing::{delete, get, post, put};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use xpanel_core::{AuditOutcome, EntryPoint, ErrorCode};
use xpanel_db::NewAuditEntry;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/webmail/developer/openapi", get(mailbox_openapi))
        // Context & compose draft
        .route("/api/webmail/context", get(webmail_context))
        .route("/api/webmail/compose-draft", get(webmail_compose_draft))
        // Inbox, messages, attachments, drafts & delivery tracking
        .route("/api/webmail/inbox", get(webmail_inbox_list))
        .route(
            "/api/webmail/inbox/{uid}",
            get(webmail_inbox_read).delete(webmail_inbox_delete),
        )
        .route("/api/webmail/inbox/{uid}/move", post(webmail_inbox_move))
        .route(
            "/api/webmail/inbox/{uid}/flag",
            post(webmail_inbox_flag).patch(webmail_inbox_flag),
        )
        .route(
            "/api/webmail/inbox/{uid}/report",
            post(webmail_inbox_report),
        )
        .route(
            "/api/webmail/messages",
            get(webmail_messages_collection).post(webmail_messages_collection),
        )
        .route(
            "/api/webmail/messages/{id}",
            get(webmail_message_item).delete(webmail_message_item),
        )
        .route(
            "/api/webmail/attachment-workspace",
            get(webmail_attachment_workspace),
        )
        .route(
            "/api/webmail/attachment-download/{token}",
            get(webmail_attachment_download),
        )
        .route("/api/webmail/drafts", post(webmail_drafts))
        .route("/api/webmail/send", post(webmail_send))
        .route("/api/webmail/search", get(webmail_search))
        .route("/api/webmail/search-message", get(webmail_search_message))
        .route(
            "/api/webmail/search-index",
            get(webmail_search_index).post(webmail_search_index),
        )
        .route("/api/webmail/track-delivery", get(webmail_track_delivery))
        // Folders & disk usage
        .route(
            "/api/webmail/folders",
            get(webmail_folders).post(webmail_folders),
        )
        .route("/api/webmail/folders/rename", post(webmail_folders_rename))
        .route("/api/webmail/folders/delete", post(webmail_folders_delete))
        .route(
            "/api/webmail/folders/subscription",
            post(webmail_folders_subscription),
        )
        .route(
            "/api/webmail/import-mail",
            get(crate::mail_pull::own_status)
                .post(crate::mail_pull::own_start)
                .delete(crate::mail_pull::own_stop),
        )
        .route(
            "/api/webmail/import-mail/check",
            post(crate::mail_pull::own_check),
        )
        .route("/api/webmail/disk-usage", get(webmail_disk_usage))
        .route(
            "/api/webmail/disk-usage/preview",
            get(webmail_disk_usage_preview_get).post(webmail_disk_usage_preview),
        )
        .route(
            "/api/webmail/disk-usage/cleanup",
            post(webmail_disk_usage_cleanup),
        )
        .route(
            "/api/webmail/disk-usage/purge",
            post(webmail_disk_usage_purge),
        )
        // Client configuration & DAV profiles
        .route("/api/webmail/connect-devices", get(webmail_connect_devices))
        .route(
            "/api/webmail/connect-devices/autoconfig.xml",
            get(webmail_connect_devices_autoconfig),
        )
        .route(
            "/api/webmail/connect-devices/apple.mobileconfig",
            get(webmail_connect_devices_mobileconfig),
        )
        .route(
            "/api/webmail/connect-devices/send-instructions",
            post(webmail_connect_devices_send_instructions),
        )
        .route("/api/webmail/dav-config", get(webmail_dav_config))
        .route(
            "/api/webmail/dav-config/apple.mobileconfig",
            get(webmail_dav_mobileconfig),
        )
        // Mailbox forwarding, spam, mailing lists & BoxTrapper
        .route(
            "/api/webmail/forwarders",
            get(webmail_forwarders).put(webmail_forwarders),
        )
        .route(
            "/api/webmail/spam-preferences",
            get(webmail_spam_preferences).put(webmail_spam_preferences),
        )
        .route("/api/webmail/mailing-lists", get(webmail_mailing_lists))
        .route(
            "/api/webmail/mailing-lists/admin",
            post(webmail_mailing_lists_admin),
        )
        .route(
            "/api/webmail/mailing-lists/moderation",
            get(webmail_mailing_lists_moderation).post(webmail_mailing_lists_moderation),
        )
        .route(
            "/api/webmail/mailing-lists/{id}/subscription",
            put(webmail_mailing_list_subscription),
        )
        .route(
            "/api/webmail/boxtrapper",
            get(webmail_boxtrapper).put(webmail_boxtrapper),
        )
        .route(
            "/api/webmail/boxtrapper/queue",
            post(webmail_boxtrapper_queue),
        )
        // Mailbox security, preferences, identities, vacation/autoresponder & filters
        .route("/api/webmail/security", get(webmail_security_get))
        .route(
            "/api/webmail/security/password",
            post(webmail_security_password),
        )
        .route(
            "/api/webmail/security/app-passwords",
            get(webmail_app_passwords_get)
                .post(webmail_app_passwords_add)
                .put(webmail_app_passwords_only),
        )
        .route(
            "/api/webmail/security/app-passwords/{passwordId}",
            delete(webmail_app_passwords_remove),
        )
        .route(
            "/api/webmail/security/2fa/setup",
            post(webmail_security_2fa_setup),
        )
        .route(
            "/api/webmail/security/2fa/enable",
            post(webmail_security_2fa_enable),
        )
        .route(
            "/api/webmail/security/2fa/disable",
            post(webmail_security_2fa_disable),
        )
        .route(
            "/api/webmail/preferences",
            get(webmail_preferences).put(webmail_preferences),
        )
        .route(
            "/api/webmail/mailbox-settings",
            get(webmail_mailbox_settings).put(webmail_mailbox_settings),
        )
        .route(
            "/api/webmail/identities",
            get(webmail_identities).post(webmail_identities),
        )
        .route(
            "/api/webmail/identities/{id}",
            axum::routing::patch(webmail_identity_item)
                .put(webmail_identity_item)
                .delete(webmail_identity_item),
        )
        .route(
            "/api/webmail/vacation",
            get(webmail_vacation).put(webmail_vacation),
        )
        .route(
            "/api/webmail/autoresponder",
            get(webmail_autoresponder).put(webmail_autoresponder),
        )
        .route(
            "/api/webmail/filters",
            get(webmail_filters).post(webmail_filters),
        )
        .route(
            "/api/webmail/filters/reorder",
            post(webmail_filters_reorder),
        )
        .route("/api/webmail/filters/test", post(webmail_filters_test))
        .route(
            "/api/webmail/filters/{id}",
            axum::routing::patch(webmail_filter_item).delete(webmail_filter_item),
        )
        // Contacts & calendars
        .route(
            "/api/webmail/contacts",
            get(webmail_contacts).post(webmail_contacts),
        )
        .route("/api/webmail/contacts/export", get(webmail_contacts_export))
        .route(
            "/api/webmail/contacts/import",
            post(webmail_contacts_import),
        )
        .route(
            "/api/webmail/contacts/{id}",
            get(webmail_contact_item)
                .patch(webmail_contact_item)
                .put(webmail_contact_item)
                .delete(webmail_contact_item),
        )
        .route(
            "/api/webmail/contacts/{id}/export",
            get(webmail_contact_item_export),
        )
        .route(
            "/api/webmail/contacts/{id}/share",
            post(webmail_contact_item_share).delete(webmail_contact_item_share),
        )
        .route(
            "/api/webmail/contacts/{id}/groups",
            put(webmail_contact_item_groups_put),
        )
        .route(
            "/api/webmail/contact-groups",
            get(webmail_contact_groups)
                .post(webmail_contact_groups)
                .put(webmail_contact_groups)
                .delete(webmail_contact_groups),
        )
        .route(
            "/api/webmail/contact-groups/{name}",
            axum::routing::patch(webmail_contact_group_item).delete(webmail_contact_group_item),
        )
        .route(
            "/api/webmail/calendars",
            get(webmail_calendars).post(webmail_calendars),
        )
        .route(
            "/api/webmail/calendars/{id}",
            get(webmail_calendar_item)
                .patch(webmail_calendar_item)
                .put(webmail_calendar_item)
                .delete(webmail_calendar_item),
        )
        .route(
            "/api/webmail/calendars/{id}/share",
            post(webmail_calendar_share).delete(webmail_calendar_share),
        )
        .route(
            "/api/webmail/calendars/{id}/import",
            post(webmail_calendar_import),
        )
        .route(
            "/api/webmail/calendars/{id}/export",
            get(webmail_calendar_export),
        )
        .route("/api/webmail/calendars/{id}/ics", get(webmail_calendar_ics))
        .route(
            "/api/webmail/calendars/{id}/events",
            get(webmail_calendar_events).post(webmail_calendar_events),
        )
        .route(
            "/api/webmail/calendars/{id}/events/{event_id}",
            axum::routing::patch(webmail_calendar_event_item)
                .put(webmail_calendar_event_item)
                .delete(webmail_calendar_event_item),
        )
}

async fn require_mailbox(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    _method: &Method,
    _path: &str,
    tool_ids: &[&str],
) -> Result<(CallerContext, MailboxContext), ApiError> {
    require_entry_point(state, EntryPoint::Xmail)?;
    let caller = state.authenticate_request(headers, meta).await?;
    let ctx = state.authorize_mailbox(&caller, tool_ids).await?;
    Ok((caller, ctx))
}

fn query_map_json(raw_query: Option<&str>) -> Map<String, Value> {
    let mut map = Map::new();
    for (k, v) in parse_query_pairs(raw_query) {
        map.insert(k, Value::String(v));
    }
    map
}

fn parse_positive_uid(uid_raw: &str) -> Result<u64, ApiError> {
    if uid_raw.is_empty() || !uid_raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "uid must be a positive integer",
        ));
    }
    let parsed: u64 = uid_raw.parse().map_err(|_| {
        ApiError::unchanged(ErrorCode::Validation, "uid must be a positive integer")
    })?;
    if parsed == 0 {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "uid must be a positive integer",
        ));
    }
    Ok(parsed)
}

/// The host state of the mailbox's routing records, read off the request thread.
async fn routing_application(
    state: &AppState,
    pick: impl Fn(&xpanel_state::MailRoutingState) -> Value + Send + 'static,
) -> Result<Value, ApiError> {
    let store = state.store.clone();
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        crate::mail_routing::routing_application(&store, db.as_deref(), pick)
    })
    .await
    .map_err(|_| {
        ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            "the mail routing state could not be read",
        )
    })?
    .map_err(ApiError::from)
}

fn validate_safe_folder_name(folder: &str) -> Result<(), ApiError> {
    let trimmed = folder.trim();
    if trimmed.is_empty()
        || trimmed.len() > 256
        || trimmed.contains("..")
        || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "folder must be a valid non-empty mailbox folder path",
        ));
    }
    Ok(())
}

fn validate_resource_id(id: &str, what: &str) -> Result<(), ApiError> {
    if !is_safe_bounded_text(id, 128) || id.contains('/') || id.contains('\\') || id.contains("..")
    {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            format!("{what} identifier is invalid"),
        ));
    }
    Ok(())
}

fn mailbox_scope(ctx: &MailboxContext) -> Option<AuditScope> {
    Some(AuditScope {
        account_id: Some(ctx.account_id.clone()),
        reseller_id: ctx.account.owner_id.clone(),
    })
}

async fn emit_mailbox_audit(
    state: &AppState,
    caller: &CallerContext,
    ctx: &MailboxContext,
    action: &str,
    target: &str,
    outcome: &str,
    detail: Option<Value>,
) -> Result<(), ApiError> {
    let detail_map = match detail {
        Some(Value::Object(map)) => map.into_iter().collect(),
        Some(other) => {
            let mut map = BTreeMap::new();
            map.insert("value".to_owned(), other);
            map
        }
        None => BTreeMap::new(),
    };
    let parsed_outcome = match outcome {
        "denied" => AuditOutcome::Denied,
        "failed" => AuditOutcome::Failed,
        _ => AuditOutcome::Ok,
    };
    state
        .emit_audit(
            NewAuditEntry {
                actor: ctx.mailbox.clone(),
                action: action.to_owned(),
                target: target.to_owned(),
                detail: detail_map,
                outcome: parsed_outcome,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            mailbox_scope(ctx),
        )
        .await
}

// ============================================================================
// Context & Compose Draft (`apps/api/src/mail/context-routes.ts`)
// ============================================================================

async fn mailbox_openapi(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/webmail/developer/openapi",
        &["api-tokens"],
    )
    .await?;
    Ok(json_response(xpanel_contract::openapi::document(
        xpanel_contract::Surface::Mailbox,
    )))
}

async fn webmail_context(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/webmail/context",
        &[],
    )
    .await?;
    let query = ensure_allowed_single_query(
        uri.query(),
        &["lang"],
        "webmail context accepts only an optional lang query parameter",
    )?;
    if let Some(lang) = query.get("lang")
        && lang != "en"
        && lang != "ar"
    {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "lang must be 'en' or 'ar'",
        ));
    }
    let mut result = state
        .mailbox_op(
            Some(&caller),
            "webmail.context",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "serviceUserId": ctx.service_user_id,
                "lang": query.get("lang"),
            }),
        )
        .await?;
    // The mailbox's own saved filters; null when they cannot be read.
    result["sieveRules"] = state
        .store_read("mail.filters.list", json!({ "caller": caller }))
        .await
        .map_or(Value::Null, |list| list["filters"].clone());
    Ok(json_response(result))
}

async fn webmail_compose_draft(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/webmail/compose-draft",
        &["webmail-read", "webmail-send"],
    )
    .await?;
    let query = ensure_allowed_single_query(
        uri.query(),
        &["mode", "uid", "folder"],
        "compose-draft accepts only mode, uid, and optional folder",
    )?;
    let mode = query
        .get("mode")
        .map(String::as_str)
        .filter(|m| matches!(*m, "reply" | "reply-all" | "forward"))
        .ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::Validation,
                "mode must be reply, reply-all, or forward",
            )
        })?;
    let uid_raw = query.get("uid").ok_or_else(|| {
        ApiError::unchanged(ErrorCode::Validation, "uid must be a positive integer")
    })?;
    let uid = parse_positive_uid(uid_raw)?;
    let folder = query.get("folder").map(String::as_str).unwrap_or("INBOX");
    validate_safe_folder_name(folder)?;

    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.compose_draft",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "mode": mode,
                "uid": uid,
                "folder": folder,
            }),
        )
        .await?;
    Ok(json_response(result))
}

// ============================================================================
// Inbox, Messages, Attachments, Drafts, Send, Search & Track Delivery
// ============================================================================

async fn webmail_inbox_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/webmail/inbox",
        &["webmail-read"],
    )
    .await?;
    let query = ensure_allowed_single_query(
        uri.query(),
        &["folder", "offset", "limit"],
        "inbox accepts only folder, offset, and limit query parameters",
    )?;
    if let Some(folder) = query.get("folder") {
        validate_safe_folder_name(folder)?;
    }
    if let Some(offset) = query.get("offset")
        && (offset.is_empty() || !offset.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "offset must be a non-negative integer",
        ));
    }
    if let Some(limit) = query.get("limit") {
        let parsed: usize = limit.parse().map_err(|_| {
            ApiError::unchanged(ErrorCode::Validation, "limit must be between 1 and 200")
        })?;
        if parsed == 0 || parsed > 200 {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "limit must be between 1 and 200",
            ));
        }
    }
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.inbox.list",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "query": query,
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_inbox_read(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    Path(uid_raw): Path<String>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/inbox/{uid_raw}");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &path,
        &["webmail-read"],
    )
    .await?;
    let uid = parse_positive_uid(&uid_raw)?;
    let query = ensure_allowed_single_query(
        uri.query(),
        &["folder", "remoteImages"],
        "inbox message read accepts only optional folder and remoteImages parameters",
    )?;
    if let Some(folder) = query.get("folder") {
        validate_safe_folder_name(folder)?;
    }
    let remote_images = query
        .get("remoteImages")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.inbox.read",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "uid": uid,
                "folder": query.get("folder"),
                "remoteImages": remote_images,
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_inbox_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    Path(uid_raw): Path<String>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/inbox/{uid_raw}");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &path,
        &["webmail-read"],
    )
    .await?;
    let uid = parse_positive_uid(&uid_raw)?;
    let mut query = ensure_allowed_single_query(
        uri.query(),
        &["folder", "uidValidity", "permanent"],
        "inbox delete accepts only folder, uidValidity and permanent",
    )?;
    if let Some(folder) = query.get("folder") {
        validate_safe_folder_name(folder)?;
    }
    let body_map = if body.is_empty() {
        serde_json::Map::new()
    } else {
        let m = parse_json_object(&body)?;
        reject_unknown_keys(
            &m,
            &["folder", "uidValidity", "permanent"],
            "webmail inbox delete",
        )?;
        m
    };
    if let Some(folder) = body_map.get("folder").and_then(Value::as_str) {
        validate_safe_folder_name(folder)?;
        query
            .entry("folder".to_owned())
            .or_insert_with(|| folder.to_owned());
    }
    let uid_validity_str = if let Some(uv) = query.get("uidValidity") {
        uv.clone()
    } else if let Some(v) = body_map.get("uidValidity") {
        if let Some(n) = v.as_u64() {
            n.to_string()
        } else if let Some(s) = v.as_str() {
            s.to_owned()
        } else {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "uidValidity must be a positive integer",
            ));
        }
    } else {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "uidValidity is required",
        ));
    };
    let _ = parse_positive_uid(&uid_validity_str).map_err(|_| {
        ApiError::unchanged(
            ErrorCode::Validation,
            "uidValidity must be a positive integer",
        )
    })?;
    query
        .entry("uidValidity".to_owned())
        .or_insert(uid_validity_str);
    if !query.contains_key("permanent")
        && let Some(permanent) = body_map.get("permanent").and_then(Value::as_bool)
    {
        query.insert("permanent".to_owned(), permanent.to_string());
    }
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.inbox.delete",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "uid": uid,
                "query": query,
            }),
        )
        .await?;
    emit_mailbox_audit(
        &state,
        &caller,
        &ctx,
        "webmail.inbox.delete",
        &ctx.mailbox,
        "ok",
        Some(json!({ "uid": uid })),
    )
    .await?;
    Ok(json_response(result))
}

async fn webmail_inbox_move(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    Path(uid_raw): Path<String>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/inbox/{uid_raw}/move");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &path,
        &["webmail-read"],
    )
    .await?;
    ensure_no_query(
        uri.query(),
        "inbox move endpoint accepts no query parameters",
    )?;
    let uid = parse_positive_uid(&uid_raw)?;
    let mut map = parse_json_object(&body)?;
    reject_unknown_keys(
        &map,
        &["from", "folder", "targetFolder", "uidValidity"],
        "webmail inbox move",
    )?;
    let (source_opt, target) = if let Some(tf) = map.get("targetFolder").and_then(Value::as_str) {
        let src = map
            .get("folder")
            .or_else(|| map.get("from"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        (src, tf.to_owned())
    } else if let Some(from) = map.get("from").and_then(Value::as_str) {
        let dst = map
            .get("folder")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ApiError::unchanged(ErrorCode::Validation, "targetFolder or folder is required")
            })?
            .to_owned();
        (Some(from.to_owned()), dst)
    } else {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "targetFolder is required",
        ));
    };
    if let Some(ref src) = source_opt {
        validate_safe_folder_name(src)?;
    }
    validate_safe_folder_name(&target)?;
    if let Some(src) = source_opt {
        map.insert("folder".to_owned(), Value::String(src));
    } else {
        map.remove("folder");
    }
    map.insert("targetFolder".to_owned(), Value::String(target));
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.inbox.move",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "uid": uid,
                "body": Value::Object(map),
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_inbox_flag(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    Path(uid_raw): Path<String>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/inbox/{uid_raw}/flag");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        &path,
        &["webmail-read"],
    )
    .await?;
    ensure_no_query(
        uri.query(),
        "inbox flag endpoint accepts no query parameters",
    )?;
    let uid = parse_positive_uid(&uid_raw)?;
    let map = parse_json_object(&body)?;
    reject_unknown_keys(
        &map,
        &[
            "folder",
            "seen",
            "flagged",
            "answered",
            "flags",
            "uidValidity",
        ],
        "webmail inbox flag",
    )?;
    if let Some(folder) = map.get("folder").and_then(Value::as_str) {
        validate_safe_folder_name(folder)?;
    }
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.inbox.flag",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "uid": uid,
                "body": Value::Object(map),
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_inbox_report(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    Path(uid_raw): Path<String>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/inbox/{uid_raw}/report");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &path,
        &["webmail-read"],
    )
    .await?;
    ensure_no_query(uri.query(), "inbox report accepts no query parameters")?;
    let uid = parse_positive_uid(&uid_raw)?;
    let mut map = parse_json_object(&body)?;
    reject_unknown_keys(
        &map,
        &[
            "from",
            "folder",
            "targetFolder",
            "classification",
            "reason",
            "uidValidity",
        ],
        "webmail inbox report",
    )?;
    if let Some(from) = map.get("from").and_then(Value::as_str).map(str::to_owned) {
        validate_safe_folder_name(&from)?;
        if !map.contains_key("targetFolder")
            && let Some(dst) = map.get("folder").and_then(Value::as_str).map(str::to_owned)
        {
            validate_safe_folder_name(&dst)?;
            map.insert("targetFolder".to_owned(), Value::String(dst));
        }
        map.insert("folder".to_owned(), Value::String(from));
    } else if let Some(folder) = map.get("folder").and_then(Value::as_str) {
        validate_safe_folder_name(folder)?;
    }
    if let Some(tf) = map.get("targetFolder").and_then(Value::as_str) {
        validate_safe_folder_name(tf)?;
    }
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.inbox.report",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "uid": uid,
                "body": Value::Object(map),
            }),
        )
        .await?;
    emit_mailbox_audit(
        &state,
        &caller,
        &ctx,
        "webmail.inbox.report",
        &ctx.mailbox,
        "ok",
        Some(json!({ "uid": uid })),
    )
    .await?;
    Ok(json_response(result))
}

async fn webmail_messages_collection(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let required: &[&str] = if method == Method::GET {
        &["webmail-read"]
    } else {
        &["webmail-send"]
    };
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        "/api/webmail/messages",
        required,
    )
    .await?;
    if method == Method::GET {
        let query = query_map_json(uri.query());
        let result = state
            .mailbox_op(
                Some(&caller),
                "webmail.messages.list",
                json!({
                    "mailbox": ctx.mailbox,
                    "accountId": ctx.account_id,
                    "query": Value::Object(query),
                }),
            )
            .await?;
        Ok(json_response(result))
    } else {
        ensure_no_query(
            uri.query(),
            "POST /api/webmail/messages accepts no query parameters",
        )?;
        let parsed = parse_json_value(&body)?;
        validate_receipt_request(parsed.get("requestReadReceipt"))?;
        let result = state
            .mailbox_op(
                Some(&caller),
                "webmail.messages.create",
                json!({
                    "mailbox": ctx.mailbox,
                    "accountId": ctx.account_id,
                    "body": parsed,
                }),
            )
            .await?;
        emit_mailbox_audit(
            &state,
            &caller,
            &ctx,
            "webmail.messages.create",
            &ctx.mailbox,
            "ok",
            Some(json!({ "sender": result["sender"] })),
        )
        .await?;
        Ok(json_status(result, StatusCode::CREATED))
    }
}

async fn webmail_message_item(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    Path(id): Path<String>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/messages/{id}");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        &path,
        &["webmail-read"],
    )
    .await?;
    validate_resource_id(&id, "message")?;
    let query = query_map_json(uri.query());
    let op = if method == Method::DELETE {
        "webmail.messages.delete"
    } else {
        "webmail.messages.read"
    };
    let result = state
        .mailbox_op(
            Some(&caller),
            op,
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "messageId": id,
                "query": Value::Object(query),
            }),
        )
        .await?;
    if method == Method::DELETE {
        emit_mailbox_audit(
            &state,
            &caller,
            &ctx,
            "webmail.messages.delete",
            &ctx.mailbox,
            "ok",
            Some(json!({ "messageId": id })),
        )
        .await?;
    }
    Ok(json_response(result))
}

async fn webmail_attachment_workspace(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/webmail/attachment-workspace",
        &["webmail-read"],
    )
    .await?;
    let query = query_map_json(uri.query());
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.attachment_workspace",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "query": Value::Object(query),
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_attachment_download(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    Path(token): Path<String>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/attachment-download/{token}");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &path,
        &["webmail-read"],
    )
    .await?;
    if !is_safe_bounded_text(&token, 512)
        || token.contains('/')
        || token.contains('\\')
        || token.contains("..")
    {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "attachment download token is invalid",
        ));
    }
    let suffix = uri
        .query()
        .filter(|q| !q.is_empty())
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let agent_path = format!(
        "/accounts/{}/webmail/{}/attachment-download/{token}{suffix}",
        ctx.account.username, ctx.mailbox
    );
    state
        .forward_agent_raw(Some(&caller), Method::GET, &agent_path, None, None)
        .await
}

fn validate_receipt_request(value: Option<&Value>) -> Result<(), ApiError> {
    if value.is_some_and(|v| !v.is_boolean()) {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "requestReadReceipt must be a boolean",
        ));
    }
    Ok(())
}

async fn webmail_drafts(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/webmail/drafts",
        &["webmail-send"],
    )
    .await?;
    ensure_no_query(uri.query(), "webmail drafts accepts no query parameters")?;
    let map = parse_json_object(&body)?;
    reject_unknown_keys(
        &map,
        &[
            "to",
            "cc",
            "bcc",
            "subject",
            "text",
            "html",
            "identityId",
            "requestReadReceipt",
            "expectedIdentityRevision",
            "attachments",
            "expectedDraft",
        ],
        "webmail draft",
    )?;
    validate_receipt_request(map.get("requestReadReceipt"))?;
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.drafts.save",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "body": Value::Object(map),
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_send(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/webmail/send",
        &["webmail-send"],
    )
    .await?;
    ensure_no_query(uri.query(), "webmail send accepts no query parameters")?;
    let map = parse_json_object(&body)?;
    reject_unknown_keys(
        &map,
        &[
            "to",
            "cc",
            "bcc",
            "subject",
            "text",
            "html",
            "identityId",
            "requestReadReceipt",
            "expectedIdentityRevision",
            "attachments",
        ],
        "webmail send",
    )?;
    validate_receipt_request(map.get("requestReadReceipt"))?;
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.send",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "body": Value::Object(map),
            }),
        )
        .await?;
    emit_mailbox_audit(
        &state,
        &caller,
        &ctx,
        "webmail.send",
        &ctx.mailbox,
        "ok",
        Some(json!({ "sender": result["sender"] })),
    )
    .await?;
    Ok(json_response(result))
}

async fn webmail_search(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/webmail/search",
        &["webmail-read"],
    )
    .await?;
    let query = query_map_json(uri.query());
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.search",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "query": Value::Object(query),
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_search_message(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/webmail/search-message",
        &["webmail-read"],
    )
    .await?;
    let query = query_map_json(uri.query());
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.search_message",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "query": Value::Object(query),
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_search_index(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        "/api/webmail/search-index",
        &["webmail-read"],
    )
    .await?;
    let op = if method == Method::POST {
        ensure_no_query(
            uri.query(),
            "search-index rebuild accepts no query parameters",
        )?;
        "webmail.search_index.rebuild"
    } else {
        "webmail.search_index.status"
    };
    let parsed = if matches!(method, Method::POST | Method::PUT) {
        parse_json_value(&body)?
    } else {
        Value::Null
    };
    let result = state
        .mailbox_op(
            Some(&caller),
            op,
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "query": Value::Object(query_map_json(uri.query())),
                "body": parsed,
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_track_delivery(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/webmail/track-delivery",
        &["webmail-read", "track-delivery"],
    )
    .await?;
    let query = query_map_json(uri.query());
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.track_delivery",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "query": Value::Object(query),
            }),
        )
        .await?;
    Ok(json_response(result))
}

// ============================================================================
// Folders & Disk Usage
// ============================================================================

/// The signed-in mailbox with its account, for the handlers of other modules.
pub(crate) async fn own_mailbox(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
) -> Result<(CallerContext, String, String), ApiError> {
    let method = Method::POST;
    let path = "/api/webmail/import-mail";
    let (caller, ctx) =
        require_mailbox(state, headers, meta, &method, path, &["webmail-read"]).await?;
    Ok((caller, ctx.account_id, ctx.mailbox))
}

async fn webmail_folders(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        "/api/webmail/folders",
        &["webmail-read"],
    )
    .await?;
    if method == Method::GET {
        ensure_no_query(
            uri.query(),
            "webmail folders list accepts no query parameters",
        )?;
        let result = state
            .mailbox_op(
                Some(&caller),
                "webmail.folders.list",
                json!({
                    "mailbox": ctx.mailbox,
                    "accountId": ctx.account_id,
                }),
            )
            .await?;
        Ok(json_response(result))
    } else {
        ensure_no_query(
            uri.query(),
            "webmail folder create accepts no query parameters",
        )?;
        let map = parse_json_object(&body)?;
        reject_unknown_keys(&map, &["name", "parent"], "webmail folder create")?;
        let name = map
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "name is required"))?;
        validate_safe_folder_name(name)?;
        match map.get("parent") {
            None | Some(Value::Null) => {}
            Some(Value::String(parent)) => validate_safe_folder_name(parent)?,
            Some(_) => {
                return Err(ApiError::unchanged(
                    ErrorCode::Validation,
                    "parent must be a folder name or null",
                ));
            }
        }
        let result = state
            .mailbox_op(
                Some(&caller),
                "webmail.folders.create",
                json!({
                    "mailbox": ctx.mailbox,
                    "accountId": ctx.account_id,
                    "body": Value::Object(map),
                }),
            )
            .await?;
        Ok(json_status(result, StatusCode::CREATED))
    }
}

async fn webmail_folders_rename(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/webmail/folders/rename",
        &["webmail-read"],
    )
    .await?;
    ensure_no_query(uri.query(), "folder rename accepts no query parameters")?;
    let map = parse_json_object(&body)?;
    reject_unknown_keys(&map, &["folder", "name"], "webmail folder rename")?;
    for key in ["folder", "name"] {
        let v = map.get(key).and_then(Value::as_str).ok_or_else(|| {
            ApiError::unchanged(ErrorCode::Validation, "folder and name are required")
        })?;
        validate_safe_folder_name(v)?;
    }
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.folders.rename",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "body": Value::Object(map),
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_folders_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/webmail/folders/delete",
        &["webmail-read"],
    )
    .await?;
    ensure_no_query(uri.query(), "folder delete accepts no query parameters")?;
    let map = parse_json_object(&body)?;
    reject_unknown_keys(
        &map,
        &["folder", "expectedMessages"],
        "webmail folder delete",
    )?;
    let folder = map
        .get("folder")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "folder is required"))?;
    validate_safe_folder_name(&folder)?;
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.folders.delete",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "body": Value::Object(map),
            }),
        )
        .await?;
    emit_mailbox_audit(
        &state,
        &caller,
        &ctx,
        "webmail.folders.delete",
        &ctx.mailbox,
        "ok",
        Some(json!({ "folder": folder })),
    )
    .await?;
    Ok(json_response(result))
}

async fn webmail_folders_subscription(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/webmail/folders/subscription",
        &["webmail-read"],
    )
    .await?;
    ensure_no_query(
        uri.query(),
        "folder subscription accepts no query parameters",
    )?;
    let map = parse_json_object(&body)?;
    reject_unknown_keys(
        &map,
        &["folder", "subscribed"],
        "webmail folder subscription",
    )?;
    let folder = map
        .get("folder")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "folder is required"))?;
    validate_safe_folder_name(folder)?;
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.folders.subscription",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "body": Value::Object(map),
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_disk_usage(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/webmail/disk-usage",
        &["email-disk-usage"],
    )
    .await?;
    ensure_no_query(uri.query(), "disk-usage accepts no query parameters")?;
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.disk_usage.read",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_disk_usage_preview_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/webmail/disk-usage/preview",
        &["email-disk-usage"],
    )
    .await?;
    let query = query_map_json(uri.query());
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.disk_usage.preview",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "query": Value::Object(query),
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_disk_usage_preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/webmail/disk-usage/preview",
        &["email-disk-usage"],
    )
    .await?;
    ensure_no_query(
        uri.query(),
        "disk-usage preview accepts no query parameters",
    )?;
    let parsed = parse_json_value(&body)?;
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.disk_usage.preview",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "body": parsed,
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_disk_usage_cleanup(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/webmail/disk-usage/cleanup",
        &["email-disk-usage"],
    )
    .await?;
    ensure_no_query(
        uri.query(),
        "disk-usage cleanup accepts no query parameters",
    )?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(
        &parsed,
        &["folder", "uidValidity", "criteria", "uids"],
        "disk-usage cleanup",
    )?;
    let parsed = Value::Object(parsed);
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.disk_usage.cleanup",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "body": parsed,
            }),
        )
        .await?;
    emit_mailbox_audit(
        &state,
        &caller,
        &ctx,
        "webmail.disk_usage.cleanup",
        &ctx.mailbox,
        "ok",
        None,
    )
    .await?;
    Ok(json_response(result))
}

async fn webmail_disk_usage_purge(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/webmail/disk-usage/purge",
        &["email-disk-usage"],
    )
    .await?;
    ensure_no_query(uri.query(), "disk-usage purge accepts no query parameters")?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(
        &parsed,
        &["folder", "uidValidity", "criteria", "uids"],
        "disk-usage purge",
    )?;
    let parsed = Value::Object(parsed);
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.disk_usage.purge",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "body": parsed,
            }),
        )
        .await?;
    emit_mailbox_audit(
        &state,
        &caller,
        &ctx,
        "webmail.disk_usage.purge",
        &ctx.mailbox,
        "ok",
        None,
    )
    .await?;
    Ok(json_response(result))
}

// ============================================================================
// Client Setup, AutoConfig, MobileConfig & DAV Profiles
// ============================================================================

async fn webmail_connect_devices(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/webmail/connect-devices",
        &[],
    )
    .await?;
    ensure_no_query(uri.query(), "connect-devices accepts no query parameters")?;
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.connect_devices.read",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_connect_devices_autoconfig(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/webmail/connect-devices/autoconfig.xml",
        &[],
    )
    .await?;
    ensure_no_query(uri.query(), "autoconfig.xml accepts no query parameters")?;
    let agent_path = format!(
        "/accounts/{}/webmail/{}/connect-devices/autoconfig.xml",
        ctx.account.username, ctx.mailbox
    );
    state
        .forward_agent_raw(Some(&caller), Method::GET, &agent_path, None, None)
        .await
}

async fn webmail_connect_devices_mobileconfig(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/webmail/connect-devices/apple.mobileconfig",
        &[],
    )
    .await?;
    ensure_no_query(
        uri.query(),
        "apple.mobileconfig accepts no query parameters",
    )?;
    let agent_path = format!(
        "/accounts/{}/webmail/{}/connect-devices/apple.mobileconfig",
        ctx.account.username, ctx.mailbox
    );
    state
        .forward_agent_raw(Some(&caller), Method::GET, &agent_path, None, None)
        .await
}

async fn webmail_connect_devices_send_instructions(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/webmail/connect-devices/send-instructions",
        &[],
    )
    .await?;
    ensure_no_query(uri.query(), "send-instructions accepts no query parameters")?;
    let map = parse_json_object(&body)?;
    reject_unknown_keys(&map, &["to", "email"], "connect-devices send-instructions")?;
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.connect_devices.send_instructions",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "body": Value::Object(map),
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_dav_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/webmail/dav-config",
        &["calendars-contacts-management"],
    )
    .await?;
    ensure_no_query(uri.query(), "dav-config accepts no query parameters")?;
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.dav_config.read",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_dav_mobileconfig(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/webmail/dav-config/apple.mobileconfig",
        &["calendars-contacts-management"],
    )
    .await?;
    ensure_no_query(
        uri.query(),
        "dav-config mobileconfig accepts no query parameters",
    )?;
    let agent_path = format!(
        "/accounts/{}/webmail/{}/dav-config/apple.mobileconfig",
        ctx.account.username, ctx.mailbox
    );
    state
        .forward_agent_raw(Some(&caller), Method::GET, &agent_path, None, None)
        .await
}

// ============================================================================
// Forwarders, Spam Preferences, Mailing Lists & BoxTrapper
// ============================================================================

async fn webmail_forwarders(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        "/api/webmail/forwarders",
        &["forwarders"],
    )
    .await?;
    ensure_no_query(
        uri.query(),
        "webmail forwarders accepts no query parameters",
    )?;
    if method == Method::GET {
        let mut view = state
            .store_read("webmail.forwarders.read", json!({ "caller": caller }))
            .await?;
        view["application"] = if view["forwarding"].is_null() {
            Value::Null
        } else {
            let mailbox = ctx.mailbox.clone();
            routing_application(&state, move |r| {
                crate::mail_routing::mailbox_forwarding_records(r, &mailbox)
            })
            .await?
        };
        return Ok(json_response(view));
    }
    let parsed = parse_json_value(&body)?;
    let result = state
        .store_mutate(
            &caller,
            "webmail.forwarders.update",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    emit_mailbox_audit(
        &state,
        &caller,
        &ctx,
        "webmail.forwarders.update",
        &ctx.mailbox,
        "ok",
        None,
    )
    .await?;
    Ok(json_response(result))
}

async fn webmail_spam_preferences(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        "/api/webmail/spam-preferences",
        &["spam-filters"],
    )
    .await?;
    ensure_no_query(uri.query(), "spam-preferences accepts no query parameters")?;
    if method == Method::GET {
        let result = state
            .store_read("webmail.spam_preferences.read", json!({ "caller": caller }))
            .await?;
        return Ok(json_response(result));
    }
    let parsed = parse_json_value(&body)?;
    let result = state
        .store_mutate(
            &caller,
            "webmail.spam_preferences.update",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    emit_mailbox_audit(
        &state,
        &caller,
        &ctx,
        "webmail.spam_preferences.update",
        &ctx.mailbox,
        "ok",
        None,
    )
    .await?;
    Ok(json_response(result))
}

async fn webmail_mailing_lists(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let (caller, _) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/webmail/mailing-lists",
        &["mailing-lists"],
    )
    .await?;
    ensure_no_query(uri.query(), "mailbox list operations accept no selectors")?;
    let result = state
        .store_read("webmail.mailing_lists.read", json!({ "caller": caller }))
        .await?;
    Ok(json_response(result))
}

/// List administration from webmail: every call names the list and its administrator password,
/// like a Mailman sign-in; five wrong passwords lock the list's sign-in for 15 minutes.
async fn webmail_mailing_lists_admin(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/webmail/mailing-lists/admin",
        &["mailing-lists"],
    )
    .await?;
    ensure_no_query(uri.query(), "mailbox list operations accept no selectors")?;
    let parsed = parse_json_object(&body)?;
    let invalid = |msg: &str| ApiError::unchanged(ErrorCode::Validation, msg.to_owned());
    if parsed.len() != 4
        || !["list", "password", "op", "member"]
            .iter()
            .all(|k| parsed.contains_key(*k))
    {
        return Err(invalid(
            "list administration takes list, password, op and member",
        ));
    }
    let list = parsed["list"]
        .as_str()
        .filter(|l| l.contains('@') && l.len() <= 254)
        .ok_or_else(|| invalid("the list is its email address"))?
        .trim()
        .to_ascii_lowercase();
    let password = parsed["password"]
        .as_str()
        .filter(|p| !p.is_empty() && p.len() <= 1024)
        .ok_or_else(|| invalid("list administration needs the list password"))?;
    let op = parsed["op"]
        .as_str()
        .filter(|o| ["read", "add", "remove"].contains(o))
        .ok_or_else(|| invalid("op must be read, add or remove"))?;
    let member = match (op, &parsed["member"]) {
        ("read", Value::Null) => None,
        ("read", _) => return Err(invalid("a read names no member")),
        (_, Value::String(m)) => Some(m.clone()),
        _ => return Err(invalid("a member is one email address")),
    };
    let secret = state
        .store_read(
            "webmail.mailing_lists.admin_secret",
            json!({ "caller": caller, "list": list }),
        )
        .await?;
    let list_id = secret["id"].as_str().unwrap_or_default().to_owned();
    let hash = secret["hash"].as_str().unwrap_or_default();
    let verified = crate::auth::verify_password_argon2id(password, hash)
        .await
        .unwrap_or(false);
    let signin = state
        .store_mutate(
            &caller,
            "webmail.mailing_lists.admin_signin",
            json!({ "caller": caller, "id": list_id, "verified": verified }),
        )
        .await?;
    if !verified {
        let locked = signin["locked"].as_bool() == Some(true);
        let mut e = ApiError::unchanged(
            ErrorCode::Forbidden,
            "the list password is not correct".to_owned(),
        );
        e.detail.insert(
            "reason".to_owned(),
            json!(if locked {
                "list_admin_locked"
            } else {
                "list_password_wrong"
            }),
        );
        return Err(e);
    }
    let Some(member) = member else {
        let mut members: Vec<Value> = secret["members"].as_array().cloned().unwrap_or_default();
        members.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        return Ok(json_response(json!({
            "address": secret["address"], "members": members, "stateChanged": false,
        })));
    };
    let result = state
        .store_mutate(
            &caller,
            "webmail.mailing_lists.members",
            json!({ "caller": caller, "id": list_id, "add": op == "add", "member": member }),
        )
        .await?;
    emit_mailbox_audit(
        &state,
        &caller,
        &ctx,
        if op == "add" {
            "webmail.mailing_list.member_added"
        } else {
            "webmail.mailing_list.member_removed"
        },
        &list,
        "ok",
        None,
    )
    .await?;
    Ok(json_response(result))
}

async fn webmail_mailing_lists_moderation(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        "/api/webmail/mailing-lists/moderation",
        &["mailing-lists", "webmail-read"],
    )
    .await?;
    let parsed = if method == Method::POST {
        parse_json_value(&body)?
    } else {
        Value::Null
    };
    let query = Value::Object(query_map_json(uri.query()));
    let target_list = parsed
        .get("address")
        .or_else(|| parsed.get("list"))
        .or_else(|| query.get("address").or_else(|| query.get("list")))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let op = parsed
        .get("call")
        .and_then(|c| c.get("op"))
        .or_else(|| parsed.get("op").or_else(|| query.get("op")))
        .and_then(Value::as_str)
        .unwrap_or("queue")
        .to_owned();
    // The agent takes the operation from the address too: a link must not change a held message.
    let changes = !matches!(op.as_str(), "status" | "queue" | "message");
    if changes {
        if method != Method::POST {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "a change to held messages needs a POST request",
            ));
        }
        state.authorize_mailbox(&caller, &["webmail-send"]).await?;
    }
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.mailing_lists.moderation",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "method": method.as_str(),
                "query": query,
                "body": parsed,
            }),
        )
        .await?;
    if changes {
        emit_mailbox_audit(
            &state,
            &caller,
            &ctx,
            "webmail.mailing_list.moderated",
            &target_list,
            "ok",
            Some(json!({ "op": op })),
        )
        .await?;
    }
    Ok(json_response(result))
}

async fn webmail_mailing_list_subscription(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    Path(id): Path<String>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/mailing-lists/{id}/subscription");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &path,
        &["mailing-lists"],
    )
    .await?;
    validate_resource_id(&id, "mailing list")?;
    ensure_no_query(uri.query(), "mailbox list operations accept no selectors")?;
    let parsed = parse_json_value(&body)?;
    let result = state
        .store_mutate(
            &caller,
            "webmail.mailing_lists.subscription",
            json!({ "caller": caller, "id": id, "body": parsed }),
        )
        .await?;
    let subscribed = parsed["subscribed"].as_bool() == Some(true);
    emit_mailbox_audit(
        &state,
        &caller,
        &ctx,
        if subscribed {
            "webmail.mailing_list.subscribed"
        } else {
            "webmail.mailing_list.unsubscribed"
        },
        &id,
        "ok",
        None,
    )
    .await?;
    Ok(json_response(result))
}

async fn webmail_boxtrapper(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        "/api/webmail/boxtrapper",
        &["sender-verification"],
    )
    .await?;
    ensure_no_query(uri.query(), "boxtrapper accepts no query parameters")?;
    let parsed = if method == Method::PUT {
        parse_json_value(&body)?
    } else {
        Value::Null
    };
    let result = super::xpanel::boxtrapper_op(
        &state,
        &caller,
        if method == Method::GET {
            "webmail.boxtrapper.read"
        } else {
            "webmail.boxtrapper.update"
        },
        json!({
            "mailbox": ctx.mailbox,
            "accountId": ctx.account_id,
            "body": parsed,
        }),
    )
    .await?;
    Ok(json_response(result))
}

async fn webmail_boxtrapper_queue(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        "/api/webmail/boxtrapper/queue",
        &["sender-verification"],
    )
    .await?;
    let parsed = parse_json_value(&body)?;
    let result = super::xpanel::boxtrapper_op(
        &state,
        &caller,
        "webmail.boxtrapper.queue",
        json!({ "mailbox": ctx.mailbox, "accountId": ctx.account_id, "body": parsed }),
    )
    .await?;
    Ok(json_response(result))
}

// ============================================================================
// Security, Preferences, Settings, Identities, Vacation & Filters
// ============================================================================

async fn webmail_security_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/webmail/security",
        &[],
    )
    .await?;
    ensure_no_query(uri.query(), "webmail security accepts no query parameters")?;
    let view = crate::mailbox_security::view(&state, &caller, &ctx).await?;
    Ok(json_response(view))
}

/// The JSON object of a mailbox security change: only `keys` may be supplied.
async fn security_change(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    uri: &axum::http::Uri,
    (method, path): (Method, &str),
    body: &Bytes,
    keys: &[&str],
) -> Result<(CallerContext, MailboxContext, Map<String, Value>), ApiError> {
    let (caller, ctx) = require_mailbox(state, headers, meta, &method, path, &[]).await?;
    ensure_no_query(uri.query(), "mailbox security accepts no query parameters")?;
    if body.len() > 8 * 1024 {
        return Err(ApiError::unchanged(
            ErrorCode::LimitExceeded,
            "the request is too large",
        ));
    }
    let map = parse_json_object(body)?;
    reject_unknown_keys(&map, keys, "mailbox security")?;
    Ok((caller, ctx, map))
}

async fn webmail_security_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx, map) = security_change(
        &state,
        &headers,
        meta.as_deref(),
        &uri,
        (Method::POST, "/api/webmail/security/password"),
        &body,
        &["currentPassword", "newPassword"],
    )
    .await?;
    let resp =
        crate::mailbox_security::change_password(&state, &headers, &caller, &ctx, &map).await?;
    emit_mailbox_audit(
        &state,
        &caller,
        &ctx,
        "webmail.password_changed",
        &ctx.mailbox,
        "ok",
        None,
    )
    .await?;
    Ok(resp)
}

const APP_PASSWORDS: &str = "/api/webmail/security/app-passwords";

async fn webmail_app_passwords_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let (_, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        APP_PASSWORDS,
        &[],
    )
    .await?;
    ensure_no_query(uri.query(), "mailbox security accepts no query parameters")?;
    let view = crate::mailbox_access::passwords(&state, &ctx.service_user_id).await?;
    Ok(json_response(view))
}

async fn webmail_app_passwords_add(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx, map) = security_change(
        &state,
        &headers,
        meta.as_deref(),
        &uri,
        (Method::POST, APP_PASSWORDS),
        &body,
        &["label", "password"],
    )
    .await?;
    let change = AppPasswordChange::Add(&map);
    let view = crate::mailbox_security::app_passwords(&state, &caller, &ctx, change).await?;
    let detail = json!({ "label": map.get("label") });
    let action = "webmail.app_password_created";
    let target = &ctx.mailbox;
    emit_mailbox_audit(&state, &caller, &ctx, action, target, "ok", Some(detail)).await?;
    Ok(json_status(view, StatusCode::CREATED))
}

async fn webmail_app_passwords_only(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx, map) = security_change(
        &state,
        &headers,
        meta.as_deref(),
        &uri,
        (Method::PUT, APP_PASSWORDS),
        &body,
        &["appPasswordsOnly", "password"],
    )
    .await?;
    let change = AppPasswordChange::Only(&map);
    let view = crate::mailbox_security::app_passwords(&state, &caller, &ctx, change).await?;
    let detail = json!({ "appPasswordsOnly": view["appPasswordsOnly"] });
    let action = "webmail.app_passwords_only_changed";
    let target = &ctx.mailbox;
    emit_mailbox_audit(&state, &caller, &ctx, action, target, "ok", Some(detail)).await?;
    Ok(json_response(view))
}

async fn webmail_app_passwords_remove(
    State(state): State<AppState>,
    Path(password_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let path = format!("{APP_PASSWORDS}/{password_id}");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &path,
        &[],
    )
    .await?;
    ensure_no_query(uri.query(), "mailbox security accepts no query parameters")?;
    let change = AppPasswordChange::Remove(&password_id);
    let view = crate::mailbox_security::app_passwords(&state, &caller, &ctx, change).await?;
    let action = "webmail.app_password_removed";
    let target = &ctx.mailbox;
    emit_mailbox_audit(&state, &caller, &ctx, action, target, "ok", None).await?;
    Ok(json_response(view))
}

async fn webmail_security_2fa_setup(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx, map) = security_change(
        &state,
        &headers,
        meta.as_deref(),
        &uri,
        (Method::POST, "/api/webmail/security/2fa/setup"),
        &body,
        &["password"],
    )
    .await?;
    let setup = crate::mailbox_security::setup(&state, &caller, &ctx, &map).await?;
    Ok(json_response(setup))
}

async fn webmail_security_2fa_enable(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx, map) = security_change(
        &state,
        &headers,
        meta.as_deref(),
        &uri,
        (Method::POST, "/api/webmail/security/2fa/enable"),
        &body,
        &["code"],
    )
    .await?;
    let result = crate::mailbox_security::enable(&state, &caller, &map).await?;
    emit_mailbox_audit(
        &state,
        &caller,
        &ctx,
        "auth.2fa_enabled",
        &ctx.mailbox,
        "ok",
        None,
    )
    .await?;
    Ok(json_response(result))
}

async fn webmail_security_2fa_disable(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx, map) = security_change(
        &state,
        &headers,
        meta.as_deref(),
        &uri,
        (Method::POST, "/api/webmail/security/2fa/disable"),
        &body,
        &["password", "code", "recoveryCode"],
    )
    .await?;
    let result = crate::mailbox_security::disable(&state, &caller, &ctx, &map).await?;
    emit_mailbox_audit(
        &state,
        &caller,
        &ctx,
        "auth.2fa_disabled",
        &ctx.mailbox,
        "ok",
        None,
    )
    .await?;
    Ok(json_response(result))
}

async fn webmail_preferences(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        "/api/webmail/preferences",
        &[],
    )
    .await?;
    ensure_no_query(
        uri.query(),
        "webmail preferences accepts no query parameters",
    )?;
    if method == Method::GET {
        let result = state
            .mailbox_op(
                Some(&caller),
                "webmail.preferences.read",
                json!({
                    "mailbox": ctx.mailbox,
                    "accountId": ctx.account_id,
                }),
            )
            .await?;
        Ok(json_response(result))
    } else {
        let parsed = parse_json_value(&body)?;
        let result = state
            .mailbox_op(
                Some(&caller),
                "webmail.preferences.update",
                json!({
                    "mailbox": ctx.mailbox,
                    "accountId": ctx.account_id,
                    "body": parsed,
                }),
            )
            .await?;
        Ok(json_response(result))
    }
}

async fn webmail_mailbox_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        "/api/webmail/mailbox-settings",
        &[],
    )
    .await?;
    ensure_no_query(uri.query(), "mailbox-settings accepts no query parameters")?;
    let parsed = if method == Method::PUT {
        parse_json_value(&body)?
    } else {
        Value::Null
    };
    let target = json!({
        "mailbox": ctx.mailbox,
        "accountId": ctx.account_id,
        "body": parsed,
    });
    if method == Method::GET {
        let result = state
            .mailbox_op(Some(&caller), "webmail.mailbox_settings.read", target)
            .await?;
        return Ok(json_response(result));
    }
    let before = state
        .mailbox_op(
            Some(&caller),
            "webmail.mailbox_settings.read",
            target.clone(),
        )
        .await?;
    let result = state
        .mailbox_op(Some(&caller), "webmail.mailbox_settings.update", target)
        .await?;
    // plus addressing lives in the mailbox's Sieve policy: a change reaches the host now
    if before["settings"]["plusFolders"] != result["settings"]["plusFolders"]
        && let Err(mut err) = state
            .forward_agent_json(Some(&caller), Method::POST, "/state/apply", Some(json!({})))
            .await
    {
        err.message = format!(
            "The settings were saved but applying plus addressing to the server failed: {}",
            err.message
        );
        err.detail
            .insert("stateChanged".to_owned(), Value::Bool(true));
        return Err(err);
    }
    Ok(json_response(result))
}

async fn webmail_identities(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        "/api/webmail/identities",
        &[],
    )
    .await?;
    if method == Method::GET {
        ensure_no_query(uri.query(), "identities list accepts no query parameters")?;
        let result = state
            .mailbox_op(
                Some(&caller),
                "webmail.identities.list",
                json!({
                    "mailbox": ctx.mailbox,
                    "accountId": ctx.account_id,
                }),
            )
            .await?;
        Ok(json_response(result))
    } else {
        ensure_no_query(uri.query(), "identity create accepts no query parameters")?;
        let map = parse_json_object(&body)?;
        reject_unknown_keys(
            &map,
            &[
                "displayName",
                "email",
                "replyTo",
                "textSignature",
                "htmlSignature",
                "isDefault",
            ],
            "webmail identity",
        )?;
        let result = state
            .mailbox_op(
                Some(&caller),
                "webmail.identities.create",
                json!({
                    "mailbox": ctx.mailbox,
                    "accountId": ctx.account_id,
                    "body": Value::Object(map),
                }),
            )
            .await?;
        Ok(json_status(result, StatusCode::CREATED))
    }
}

async fn webmail_identity_item(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    Path(id): Path<String>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/identities/{id}");
    let (caller, ctx) =
        require_mailbox(&state, &headers, meta.as_deref(), &method, &path, &[]).await?;
    if !is_canonical_uuid(&id) {
        validate_resource_id(&id, "identity")?;
    }
    ensure_no_query(uri.query(), "identity mutation accepts no query parameters")?;
    if method == Method::DELETE {
        let result = state
            .mailbox_op(
                Some(&caller),
                "webmail.identities.delete",
                json!({
                    "mailbox": ctx.mailbox,
                    "accountId": ctx.account_id,
                    "id": id,
                }),
            )
            .await?;
        Ok(json_response(result))
    } else {
        let map = parse_json_object(&body)?;
        reject_unknown_keys(
            &map,
            &[
                "displayName",
                "replyTo",
                "textSignature",
                "htmlSignature",
                "isDefault",
            ],
            "webmail identity",
        )?;
        let result = state
            .mailbox_op(
                Some(&caller),
                "webmail.identities.update",
                json!({
                    "mailbox": ctx.mailbox,
                    "accountId": ctx.account_id,
                    "id": id,
                    "body": Value::Object(map),
                }),
            )
            .await?;
        Ok(json_response(result))
    }
}

async fn webmail_vacation(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    webmail_autoresponder_impl(
        state,
        headers,
        meta.as_deref(),
        method,
        "/api/webmail/vacation",
        uri.query(),
        body,
    )
    .await
}

async fn webmail_autoresponder(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    webmail_autoresponder_impl(
        state,
        headers,
        meta.as_deref(),
        method,
        "/api/webmail/autoresponder",
        uri.query(),
        body,
    )
    .await
}

async fn webmail_autoresponder_impl(
    state: AppState,
    headers: HeaderMap,
    meta: Option<&RequestMeta>,
    method: Method,
    path: &str,
    raw_query: Option<&str>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) =
        require_mailbox(&state, &headers, meta, &method, path, &["autoresponders"]).await?;
    ensure_no_query(raw_query, "autoresponder accepts no query parameters")?;
    let result = if method == Method::GET {
        let mut view = state
            .store_read("mail.vacation.get", json!({ "caller": caller }))
            .await?;
        let mailbox = ctx.mailbox.clone();
        view["application"] = routing_application(&state, move |r| {
            crate::mail_routing::mailbox_vacation_records(r, &mailbox)
        })
        .await?;
        view
    } else {
        let parsed = parse_json_value(&body)?;
        state
            .store_mutate(
                &caller,
                "mail.vacation.put",
                json!({ "caller": caller, "body": parsed }),
            )
            .await?
    };
    Ok(json_response(result))
}

async fn webmail_filters(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, _) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        "/api/webmail/filters",
        &["email-filters"],
    )
    .await?;
    ensure_no_query(uri.query(), "webmail filters accepts no query parameters")?;
    if method == Method::GET {
        let result = state
            .store_read("mail.filters.list", json!({ "caller": caller }))
            .await?;
        return Ok(json_response(result));
    }
    let parsed = parse_json_value(&body)?;
    let result = state
        .store_mutate(
            &caller,
            "mail.filters.create",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_status(result, StatusCode::CREATED))
}

async fn webmail_filters_reorder(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, _) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/webmail/filters/reorder",
        &["email-filters"],
    )
    .await?;
    ensure_no_query(uri.query(), "filters reorder accepts no query parameters")?;
    let parsed = parse_json_value(&body)?;
    let result = state
        .store_mutate(
            &caller,
            "mail.filters.reorder",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_filters_test(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, _) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/webmail/filters/test",
        &["email-filters"],
    )
    .await?;
    ensure_no_query(uri.query(), "filters test accepts no query parameters")?;
    let parsed = parse_json_value(&body)?;
    let result = state
        .store_read(
            "mail.filters.test",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_filter_item(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    Path(id): Path<String>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/filters/{id}");
    let (caller, _) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        &path,
        &["email-filters"],
    )
    .await?;
    validate_resource_id(&id, "filter")?;
    ensure_no_query(uri.query(), "filter item accepts no query parameters")?;
    let parsed = parse_json_value(&body)?;
    let op = if method == Method::DELETE {
        "mail.filters.delete"
    } else {
        "mail.filters.update"
    };
    let result = state
        .store_mutate(
            &caller,
            op,
            json!({ "caller": caller, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(result))
}

// ============================================================================
// Contacts & Calendars
// ============================================================================

async fn webmail_contacts(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        "/api/webmail/contacts",
        &["calendars-contacts-management"],
    )
    .await?;
    if method == Method::GET {
        let result = state
            .mailbox_op(
                Some(&caller),
                "webmail.contacts.list",
                json!({
                    "mailbox": ctx.mailbox,
                    "accountId": ctx.account_id,
                    "query": Value::Object(query_map_json(uri.query())),
                }),
            )
            .await?;
        Ok(json_response(result))
    } else {
        ensure_no_query(uri.query(), "contact create accepts no query parameters")?;
        let parsed = parse_json_value(&body)?;
        let result = state
            .mailbox_op(
                Some(&caller),
                "webmail.contacts.create",
                json!({
                    "mailbox": ctx.mailbox,
                    "accountId": ctx.account_id,
                    "body": parsed,
                }),
            )
            .await?;
        Ok(json_status(result, StatusCode::CREATED))
    }
}

async fn webmail_contacts_export(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/webmail/contacts/export",
        &["calendars-contacts-management"],
    )
    .await?;
    ensure_no_query(uri.query(), "contacts export accepts no query parameters")?;
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.contacts.export",
            json!({ "mailbox": ctx.mailbox, "accountId": ctx.account_id }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_contacts_import(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/webmail/contacts/import",
        &["calendars-contacts-management"],
    )
    .await?;
    ensure_no_query(uri.query(), "contacts import accepts no query parameters")?;
    let map = parse_json_object(&body)?;
    reject_unknown_keys(&map, &["vcard"], "contacts import")?;
    let parsed = Value::Object(map);
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.contacts.import",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "body": parsed,
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_contact_item(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    Path(id): Path<String>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/contacts/{id}");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        &path,
        &["calendars-contacts-management"],
    )
    .await?;
    validate_resource_id(&id, "contact")?;
    ensure_no_query(uri.query(), "contact item accepts no query parameters")?;
    let parsed = match method {
        Method::GET => Value::Null,
        Method::DELETE => {
            let map = parse_json_object(&body)?;
            reject_unknown_keys(&map, &["expectedRevision"], "contact delete")?;
            Value::Object(map)
        }
        _ => {
            let map = parse_json_object(&body)?;
            reject_unknown_keys(
                &map,
                &[
                    "fullName",
                    "email",
                    "phone",
                    "organization",
                    "title",
                    "expectedRevision",
                ],
                "contact update",
            )?;
            Value::Object(map)
        }
    };
    let op = match method {
        Method::GET => "webmail.contacts.read",
        Method::DELETE => "webmail.contacts.delete",
        _ => "webmail.contacts.update",
    };
    let result = state
        .mailbox_op(
            Some(&caller),
            op,
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "id": id,
                "body": parsed,
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_contact_item_export(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    Path(id): Path<String>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/contacts/{id}/export");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &path,
        &["calendars-contacts-management"],
    )
    .await?;
    validate_resource_id(&id, "contact")?;
    ensure_no_query(uri.query(), "contact export accepts no query parameters")?;
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.contacts.export",
            json!({ "mailbox": ctx.mailbox, "accountId": ctx.account_id, "id": id }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_contact_item_share(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    Path(id): Path<String>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/contacts/{id}/share");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        &path,
        &["calendars-contacts-management"],
    )
    .await?;
    validate_resource_id(&id, "contact")?;
    ensure_no_query(uri.query(), "contact share accepts no query parameters")?;
    // a revoke names its principal and revision in the body too
    let parsed = parse_json_value(&body)?;
    let op = if method == Method::DELETE {
        "webmail.contacts.unshare"
    } else {
        "webmail.contacts.share"
    };
    let result = state
        .mailbox_op(
            Some(&caller),
            op,
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "id": id,
                "body": parsed,
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_contact_groups(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        "/api/webmail/contact-groups",
        &["calendars-contacts-management"],
    )
    .await?;
    let parsed =
        if matches!(method, Method::POST | Method::PUT | Method::DELETE) && !body.is_empty() {
            parse_json_value(&body)?
        } else {
            Value::Null
        };
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.contact_groups",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "method": method.as_str(),
                "query": Value::Object(query_map_json(uri.query())),
                "body": parsed,
            }),
        )
        .await?;
    Ok(if method == Method::POST {
        json_status(result, StatusCode::CREATED)
    } else {
        json_response(result)
    })
}

async fn webmail_contact_item_groups_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    Path(id): Path<String>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/contacts/{id}/groups");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &path,
        &["calendars-contacts-management"],
    )
    .await?;
    validate_resource_id(&id, "contact")?;
    ensure_no_query(
        uri.query(),
        "contact groups update accepts no query parameters",
    )?;
    let parsed = parse_json_value(&body)?;
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.contacts.groups.update",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "id": id,
                "body": parsed,
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_contact_group_item(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    Path(name): Path<String>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/contact-groups/{name}");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        &path,
        &["calendars-contacts-management"],
    )
    .await?;
    validate_resource_id(&name, "contact group")?;
    ensure_no_query(
        uri.query(),
        "contact group mutation accepts no query parameters",
    )?;
    let parsed = if body.is_empty() {
        Value::Null
    } else {
        parse_json_value(&body)?
    };
    let op = if method == Method::DELETE {
        "webmail.contact_groups.delete"
    } else {
        "webmail.contact_groups.rename"
    };
    let result = state
        .mailbox_op(
            Some(&caller),
            op,
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "name": name,
                "body": parsed,
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_calendars(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        "/api/webmail/calendars",
        &["calendars-contacts-management"],
    )
    .await?;
    if method == Method::GET {
        let result = state
            .mailbox_op(
                Some(&caller),
                "webmail.calendars.list",
                json!({
                    "mailbox": ctx.mailbox,
                    "accountId": ctx.account_id,
                    "query": Value::Object(query_map_json(uri.query())),
                }),
            )
            .await?;
        Ok(json_response(result))
    } else {
        ensure_no_query(uri.query(), "calendar create accepts no query parameters")?;
        let parsed = parse_json_value(&body)?;
        let result = state
            .mailbox_op(
                Some(&caller),
                "webmail.calendars.create",
                json!({
                    "mailbox": ctx.mailbox,
                    "accountId": ctx.account_id,
                    "body": parsed,
                }),
            )
            .await?;
        Ok(json_status(result, StatusCode::CREATED))
    }
}

async fn webmail_calendar_item(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    Path(id): Path<String>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/calendars/{id}");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        &path,
        &["calendars-contacts-management"],
    )
    .await?;
    validate_resource_id(&id, "calendar")?;
    ensure_no_query(uri.query(), "calendar item accepts no query parameters")?;
    let parsed = match method {
        Method::GET => Value::Null,
        Method::DELETE => {
            let map = parse_json_object(&body)?;
            reject_unknown_keys(&map, &["expectedRevision"], "calendar delete")?;
            Value::Object(map)
        }
        _ => parse_json_value(&body)?,
    };
    let op = match method {
        Method::GET => "webmail.calendars.read",
        Method::DELETE => "webmail.calendars.delete",
        _ => "webmail.calendars.update",
    };
    let result = state
        .mailbox_op(
            Some(&caller),
            op,
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "id": id,
                "body": parsed,
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_calendar_share(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    Path(id): Path<String>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/calendars/{id}/share");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        &path,
        &["calendars-contacts-management"],
    )
    .await?;
    validate_resource_id(&id, "calendar")?;
    ensure_no_query(uri.query(), "calendar share accepts no query parameters")?;
    // a revoke names its principal and revision in the body too
    let parsed = parse_json_value(&body)?;
    let op = if method == Method::DELETE {
        "webmail.calendars.unshare"
    } else {
        "webmail.calendars.share"
    };
    let result = state
        .mailbox_op(
            Some(&caller),
            op,
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "id": id,
                "body": parsed,
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_calendar_import(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    Path(id): Path<String>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/calendars/{id}/import");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &path,
        &["calendars-contacts-management"],
    )
    .await?;
    validate_resource_id(&id, "calendar")?;
    ensure_no_query(uri.query(), "calendar import accepts no query parameters")?;
    let parsed = parse_json_value(&body)?;
    let result = state
        .mailbox_op(
            Some(&caller),
            "webmail.calendars.import",
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "id": id,
                "body": parsed,
            }),
        )
        .await?;
    Ok(json_response(result))
}

async fn webmail_calendar_export(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    Path(id): Path<String>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/calendars/{id}/export");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &path,
        &["calendars-contacts-management"],
    )
    .await?;
    validate_resource_id(&id, "calendar")?;
    let suffix = uri
        .query()
        .filter(|q| !q.is_empty())
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let agent_path = format!(
        "/accounts/{}/webmail/{}/calendars/{id}/export{suffix}",
        ctx.account.username, ctx.mailbox
    );
    state
        .forward_agent_raw(Some(&caller), Method::GET, &agent_path, None, None)
        .await
}

async fn webmail_calendar_ics(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    Path(id): Path<String>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/calendars/{id}/ics");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &path,
        &["calendars-contacts-management"],
    )
    .await?;
    validate_resource_id(&id, "calendar")?;
    let suffix = uri
        .query()
        .filter(|q| !q.is_empty())
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let agent_path = format!(
        "/accounts/{}/webmail/{}/calendars/{id}/ics{suffix}",
        ctx.account.username, ctx.mailbox
    );
    state
        .forward_agent_raw(Some(&caller), Method::GET, &agent_path, None, None)
        .await
}

async fn webmail_calendar_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    Path(id): Path<String>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/calendars/{id}/events");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        &path,
        &["calendars-contacts-management"],
    )
    .await?;
    validate_resource_id(&id, "calendar")?;
    if method == Method::GET {
        let result = state
            .mailbox_op(
                Some(&caller),
                "webmail.calendars.events.list",
                json!({
                    "mailbox": ctx.mailbox,
                    "accountId": ctx.account_id,
                    "calendarId": id,
                    "query": Value::Object(query_map_json(uri.query())),
                }),
            )
            .await?;
        Ok(json_response(result))
    } else {
        ensure_no_query(
            uri.query(),
            "calendar event create accepts no query parameters",
        )?;
        let parsed = parse_json_value(&body)?;
        let result = state
            .mailbox_op(
                Some(&caller),
                "webmail.calendars.events.create",
                json!({
                    "mailbox": ctx.mailbox,
                    "accountId": ctx.account_id,
                    "calendarId": id,
                    "body": parsed,
                }),
            )
            .await?;
        Ok(json_status(result, StatusCode::CREATED))
    }
}

async fn webmail_calendar_event_item(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    Path((id, event_id)): Path<(String, String)>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/webmail/calendars/{id}/events/{event_id}");
    let (caller, ctx) = require_mailbox(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        &path,
        &["calendars-contacts-management"],
    )
    .await?;
    validate_resource_id(&id, "calendar")?;
    validate_resource_id(&event_id, "calendar event")?;
    ensure_no_query(
        uri.query(),
        "calendar event mutation accepts no query parameters",
    )?;
    let parsed = if method == Method::DELETE {
        let map = parse_json_object(&body)?;
        reject_unknown_keys(&map, &["expectedRevision"], "calendar event delete")?;
        Value::Object(map)
    } else {
        parse_json_value(&body)?
    };
    let op = if method == Method::DELETE {
        "webmail.calendars.events.delete"
    } else {
        "webmail.calendars.events.update"
    };
    let result = state
        .mailbox_op(
            Some(&caller),
            op,
            json!({
                "mailbox": ctx.mailbox,
                "accountId": ctx.account_id,
                "calendarId": id,
                "eventId": event_id,
                "body": parsed,
            }),
        )
        .await?;
    Ok(json_response(result))
}
