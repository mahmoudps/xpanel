//! Host & mailbox operational mail handlers (`POST /mail/op/{op}` and account
//! webmail/email/DAV artifact endpoints) backed by real Maildir, Dovecot, Postfix,
//! Sieve, and per-mailbox control files.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use uuid::Uuid;
use xpanel_core::authz::{MfaRuntimeMode, resolve_mfa_runtime_policy};
use xpanel_core::{AccountStatus, ErrorCode, Result};

use crate::crypto_util::{base64_encode, sha256_hex};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::ports::{
    AccountRecord, is_valid_domain_name, is_valid_username, now_iso_millis_utc, now_iso_utc,
};
use crate::state_store::{FileDesiredStateStore, atomic_write_json, read_json_if_exists};

pub const MAIL_STATE_ROOT: &str = "/var/lib/xpanel/mail";

fn mail_state_root(store: &FileDesiredStateStore) -> PathBuf {
    if let Ok(dir) = std::env::var("XPANEL_MAIL_STATE_ROOT")
        && !dir.trim().is_empty()
    {
        return PathBuf::from(dir.trim());
    }
    if unsafe { libc::geteuid() } == 0 {
        PathBuf::from(MAIL_STATE_ROOT)
    } else {
        store.root_dir().join("mail")
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedMailbox {
    pub account: AccountRecord,
    pub email: String,
    pub local_part: String,
    pub domain: String,
    pub maildir: PathBuf,
    pub state_dir: PathBuf,
}

pub fn resolve_mailbox_context(
    store: &FileDesiredStateStore,
    payload: &serde_json::Value,
    username_hint: Option<&str>,
    mailbox_hint: Option<&str>,
) -> Result<ResolvedMailbox> {
    let mailbox_raw = mailbox_hint
        .or_else(|| payload.get("mailbox").and_then(|v| v.as_str()))
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if mailbox_raw.is_empty() || !mailbox_raw.contains('@') {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "A valid mailbox address is required",
        ));
    }
    let (local_part, domain_raw) = mailbox_raw
        .split_once('@')
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "Invalid mailbox address"))?;
    if local_part.is_empty()
        || local_part.contains("..")
        || local_part.contains('/')
        || local_part.contains('\\')
        || !local_part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
    {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "Invalid mailbox local-part",
        ));
    }
    let domain = is_valid_domain_name(domain_raw)?;

    let snapshot = store.read_snapshot()?;
    let account = if let Some(uname) = username_hint {
        snapshot
            .accounts
            .iter()
            .find(|a| a.account.username == uname)
            .cloned()
    } else if let Some(aid) = payload.get("accountId").and_then(|v| v.as_str()) {
        snapshot
            .accounts
            .iter()
            .find(|a| a.account.id == aid)
            .cloned()
    } else {
        snapshot
            .service_users
            .iter()
            .find(|su| su.login.eq_ignore_ascii_case(&mailbox_raw))
            .and_then(|su| {
                snapshot
                    .accounts
                    .iter()
                    .find(|a| a.account.id == su.account_id)
                    .cloned()
            })
    }
    .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "Mailbox account not found"))?;

    if account.account.status == AccountStatus::Terminating {
        return Err(xpanel_err(
            ErrorCode::Forbidden,
            "Mailbox account is terminating",
        ));
    }

    let su_exists = snapshot.service_users.iter().any(|su| {
        su.account_id == account.account.id
            && su.login.eq_ignore_ascii_case(&mailbox_raw)
            && su.services.email
    });
    if !su_exists && !snapshot.service_users.is_empty() {
        return Err(xpanel_err(
            ErrorCode::NotFound,
            format!("Mailbox '{mailbox_raw}' is not provisioned for email"),
        ));
    }

    let home = PathBuf::from(&account.account.home);
    let candidates = [
        home.join("mail").join(&domain).join(local_part),
        PathBuf::from("/var/mail/vhosts")
            .join(&domain)
            .join(local_part),
        home.join("Maildir"),
    ];
    let maildir = candidates
        .iter()
        .find(|p| p.is_dir())
        .cloned()
        .unwrap_or_else(|| candidates[0].clone());

    let local_part_owned = local_part.to_string();
    let mb_hash = &sha256_hex(mailbox_raw.as_bytes())[..24];
    let state_dir = mail_state_root(store)
        .join(&account.account.id)
        .join(mb_hash);

    Ok(ResolvedMailbox {
        account,
        email: mailbox_raw,
        local_part: local_part_owned,
        domain,
        maildir,
        state_dir,
    })
}

fn resolve_account_only(
    store: &FileDesiredStateStore,
    payload: &serde_json::Value,
    username_hint: Option<&str>,
) -> Result<AccountRecord> {
    let snapshot = store.read_snapshot()?;
    let account = if let Some(uname) = username_hint {
        snapshot
            .accounts
            .into_iter()
            .find(|a| a.account.username == uname)
    } else if let Some(aid) = payload.get("accountId").and_then(|v| v.as_str()) {
        snapshot.accounts.into_iter().find(|a| a.account.id == aid)
    } else {
        None
    }
    .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "Account not found"))?;
    if account.account.status == AccountStatus::Terminating {
        return Err(xpanel_err(ErrorCode::Forbidden, "Account is terminating"));
    }
    Ok(account)
}

fn collab_state_path(store: &FileDesiredStateStore, account_id: &str) -> PathBuf {
    mail_state_root(store)
        .join("accounts")
        .join(account_id)
        .join("collaboration.json")
}

pub async fn dispatch_mailbox_op(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    match op {
        "collaboration.get"
        | "collaboration.calendars.create"
        | "collaboration.calendars.update"
        | "collaboration.calendars.delete" => {
            let acc = resolve_account_only(store, payload, None)?;
            return handle_collaboration_op(store, &acc, op, payload);
        }
        "account.email.connect_devices" | "account.email.connect_devices.send" => {
            let acc = resolve_account_only(store, payload, None)?;
            return handle_account_connect_devices(executor, store, &acc, op, payload).await;
        }
        _ => {}
    }

    let ctx = resolve_mailbox_context(store, payload, None, None)?;
    fs::create_dir_all(&ctx.state_dir).map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("Failed initializing mailbox state dir: {e}"),
        )
    })?;

    match op {
        "webmail.context" => handle_context(store, &ctx),
        "webmail.mailbox_settings.read" | "webmail.mailbox_settings.update" => {
            handle_mailbox_settings(&ctx, op, payload)
        }
        "webmail.preferences.read" | "webmail.preferences.update" => {
            handle_preferences(&ctx, op, payload)
        }
        "webmail.spam_preferences.read" | "webmail.spam_preferences.update" => {
            handle_spam_preferences(&ctx, op, payload)
        }
        "webmail.forwarders.read" => read_state_doc(
            &ctx.state_dir.join("forwarders.json"),
            serde_json::json!({ "forwarders": [] }),
        ),
        "webmail.forwarders.update" => update_state_doc(
            &ctx.state_dir.join("forwarders.json"),
            payload,
            serde_json::json!({ "forwarders": [] }),
        ),
        "webmail.autoresponder.read" | "webmail.autoresponder.update" => {
            handle_autoresponder(&ctx, op, payload)
        }
        "webmail.search_index.status" | "webmail.search_index.rebuild" => {
            let status = if op == "webmail.search_index.rebuild" {
                "completed"
            } else {
                "idle"
            };
            Ok(serde_json::json!({
                "fts": "not_configured",
                "jobsAvailable": false,
                "job": if op == "webmail.search_index.rebuild" {
                    serde_json::json!({ "status": status, "finishedAt": now_iso_utc() })
                } else {
                    serde_json::Value::Null
                },
            }))
        }
        "webmail.filters.list"
        | "webmail.filters.create"
        | "webmail.filters.update"
        | "webmail.filters.delete"
        | "webmail.filters.reorder"
        | "webmail.filters.test" => handle_filters(&ctx, op, payload),
        "webmail.identities.list"
        | "webmail.identities.create"
        | "webmail.identities.update"
        | "webmail.identities.delete" => handle_identities(&ctx, op, payload),
        "webmail.folders.list"
        | "webmail.folders.create"
        | "webmail.folders.rename"
        | "webmail.folders.delete"
        | "webmail.folders.subscription" => handle_folders(&ctx, op, payload),
        "webmail.inbox.list" | "webmail.messages.list" => handle_inbox_list(&ctx, payload),
        "webmail.inbox.read" => handle_inbox_read(&ctx, payload),
        "webmail.inbox.delete" => handle_inbox_delete(&ctx, payload),
        "webmail.inbox.move" => handle_inbox_move(&ctx, payload),
        "webmail.inbox.flag" => handle_inbox_flag(&ctx, payload),
        "webmail.inbox.report" => handle_inbox_report(&ctx, payload),
        "webmail.search" | "webmail.search_message" => handle_search(&ctx, payload),
        "webmail.drafts.save" | "webmail.compose_draft" => handle_drafts(&ctx, op, payload),
        "webmail.send" | "webmail.messages.create" => handle_send(executor, &ctx, payload).await,
        "webmail.contacts.list"
        | "webmail.contacts.create"
        | "webmail.contacts.import"
        | "webmail.contact_groups"
        | "webmail.contacts.groups.update"
        | "webmail.contact_groups.rename"
        | "webmail.contact_groups.delete" => handle_contacts(&ctx, op, payload),
        "webmail.calendars.list"
        | "webmail.calendars.create"
        | "webmail.calendars.import"
        | "webmail.calendars.events.list"
        | "webmail.calendars.events.create" => handle_calendars(&ctx, op, payload),
        "webmail.connect_devices.read" | "webmail.connect_devices.send_instructions" => {
            handle_mailbox_connect_devices(executor, &ctx, op, payload).await
        }
        "webmail.dav_config.read" => Ok(build_dav_config(&ctx)),
        "webmail.disk_usage.read"
        | "webmail.disk_usage.preview"
        | "webmail.disk_usage.cleanup"
        | "webmail.disk_usage.purge" => handle_disk_usage(&ctx, op, payload),
        "webmail.mailing_lists.list"
        | "webmail.mailing_lists.subscription"
        | "webmail.mailing_lists.admin" => handle_mailing_lists(&ctx, op, payload),
        "webmail.mailing_lists.moderation" => {
            handle_mailing_lists_moderation(executor, store, &ctx, payload).await
        }
        "webmail.boxtrapper.read" => handle_boxtrapper_read(executor, store, &ctx).await,
        "webmail.boxtrapper.update" => {
            handle_boxtrapper_update(executor, store, &ctx, payload).await
        }
        "webmail.boxtrapper.queue" => handle_boxtrapper_queue(executor, &ctx, payload).await,
        "webmail.track_delivery" => handle_track_delivery(executor, &ctx, payload).await,
        "webmail.attachments.list" | "webmail.attachment_workspace" => {
            handle_attachments(&ctx, payload)
        }
        "webmail.security.read"
        | "webmail.security.password"
        | "webmail.security.2fa.setup"
        | "webmail.security.2fa.enable"
        | "webmail.security.2fa.disable" => handle_security(&ctx, op, payload),
        _ => Err(xpanel_err(
            ErrorCode::NotFound,
            format!("Unsupported mailbox operation '{op}'"),
        )),
    }
}

fn default_spam_prefs() -> serde_json::Value {
    serde_json::json!({
        "spamBoxEnabled": true,
        "autoDeleteScore": null,
        "threshold": 5.0,
    })
}

fn read_state_doc(path: &Path, default_val: serde_json::Value) -> Result<serde_json::Value> {
    Ok(read_json_if_exists::<serde_json::Value>(path)?.unwrap_or(default_val))
}

fn update_state_doc(
    path: &Path,
    payload: &serde_json::Value,
    default_val: serde_json::Value,
) -> Result<serde_json::Value> {
    let mut cur = read_json_if_exists::<serde_json::Value>(path)?.unwrap_or(default_val);
    let body = payload.get("body").unwrap_or(payload);
    if let (Some(dst), Some(src)) = (cur.as_object_mut(), body.as_object()) {
        for (k, v) in src {
            if !matches!(
                k.as_str(),
                "mailbox" | "accountId" | "serviceUserId" | "mailboxPassword"
            ) {
                dst.insert(k.clone(), v.clone());
            }
        }
        dst.insert("updatedAt".into(), serde_json::json!(now_iso_utc()));
    }
    atomic_write_json(path, &cur, 0o640)?;
    Ok(cur)
}

fn handle_context(
    store: &FileDesiredStateStore,
    ctx: &ResolvedMailbox,
) -> Result<serde_json::Value> {
    let snapshot = store.read_snapshot()?;
    let usage = compute_maildir_usage(&ctx.maildir);
    let quota_mb = snapshot
        .service_users
        .iter()
        .find(|su| {
            su.account_id == ctx.account.account.id && su.login.eq_ignore_ascii_case(&ctx.email)
        })
        .and_then(|su| su.mail_quota_mb);
    Ok(serde_json::json!({
        "mailbox": ctx.email,
        "accountId": ctx.account.account.id,
        "username": ctx.account.account.username,
        "domain": ctx.domain,
        "maildir": ctx.maildir.to_string_lossy(),
        "maildirPresent": ctx.maildir.is_dir(),
        "quotaMb": quota_mb,
        "usedBytes": usage.total_bytes,
        "messageCount": usage.total_messages,
        "imap": { "host": format!("mail.{}", ctx.domain), "port": 993, "tls": true },
        "smtp": { "host": format!("mail.{}", ctx.domain), "port": 465, "tls": true },
        "observedAt": now_iso_millis_utc(),
    }))
}

fn build_preferences_view(
    ctx: &ResolvedMailbox,
    stored: Option<serde_json::Value>,
) -> Result<serde_json::Value> {
    let raw_identities: Vec<serde_json::Value> =
        read_json_if_exists(&ctx.state_dir.join("identities.json"))?.unwrap_or_default();
    let identities: Vec<serde_json::Value> = raw_identities
        .into_iter()
        .filter_map(|item| {
            let id = item.get("id").and_then(|v| v.as_str())?.to_owned();
            let email = item
                .get("email")
                .and_then(|v| v.as_str())
                .unwrap_or(&ctx.email)
                .to_owned();
            let display_name = item
                .get("displayName")
                .or_else(|| item.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or(&ctx.local_part)
                .to_owned();
            Some(serde_json::json!({
                "id": id,
                "displayName": display_name,
                "email": email,
            }))
        })
        .collect();
    let prefs_val = stored.map(|mut doc| {
        if let Some(obj) = doc.as_object_mut() {
            obj.entry("mailbox".to_owned())
                .or_insert_with(|| serde_json::json!(ctx.email));
            obj.entry("density".to_owned())
                .or_insert_with(|| serde_json::json!("comfortable"));
            obj.entry("messagesPerPage".to_owned())
                .or_insert_with(|| serde_json::json!(25));
            obj.entry("replyIdentityId".to_owned())
                .or_insert(serde_json::Value::Null);
            obj.entry("dateFormat".to_owned())
                .or_insert_with(|| serde_json::json!("local"));
            obj.entry("updatedAt".to_owned())
                .or_insert_with(|| serde_json::json!(now_iso_utc()));
        }
        doc
    });
    let rev_src = serde_json::to_string(&prefs_val).unwrap_or_else(|_| "null".to_owned());
    let revision = sha256_hex(rev_src.as_bytes());
    Ok(serde_json::json!({
        "context": { "mailbox": ctx.email },
        "preferences": prefs_val,
        "revision": revision,
        "identities": identities,
        "plusAddressing": {
            "state": "supported",
            "delimiter": "+",
        },
        "review": serde_json::Value::Null,
    }))
}

fn handle_preferences(
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let path = ctx.state_dir.join("preferences.json");
    let current = read_json_if_exists::<serde_json::Value>(&path)?;
    if op == "webmail.preferences.read" {
        return build_preferences_view(ctx, current);
    }

    let current_view = build_preferences_view(ctx, current.clone())?;
    let current_rev = current_view
        .get("revision")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let body = payload.get("body").unwrap_or(payload);
    if let Some(expected) = body.get("expectedRevision").and_then(|v| v.as_str())
        && expected != current_rev
    {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "preferences changed; reload before saving",
        ));
    }

    let density = body
        .get("density")
        .and_then(|v| v.as_str())
        .unwrap_or("comfortable");
    if !matches!(density, "comfortable" | "compact") {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "density must be comfortable or compact",
        ));
    }
    let messages_per_page = body
        .get("messagesPerPage")
        .and_then(|v| v.as_u64())
        .unwrap_or(25);
    if !matches!(messages_per_page, 25 | 50 | 100) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "messagesPerPage must be 25, 50, or 100",
        ));
    }
    let date_format = body
        .get("dateFormat")
        .and_then(|v| v.as_str())
        .unwrap_or("local");
    if !matches!(date_format, "utc" | "local") {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "dateFormat must be utc or local",
        ));
    }
    let reply_identity_id = match body.get("replyIdentityId") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) if s.trim().is_empty() => None,
        Some(serde_json::Value::String(s)) => Some(s.trim().to_owned()),
        Some(_) => {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "replyIdentityId must be a string or null",
            ));
        }
    };

    let saved = serde_json::json!({
        "mailbox": ctx.email,
        "density": density,
        "messagesPerPage": messages_per_page,
        "replyIdentityId": reply_identity_id,
        "dateFormat": date_format,
        "updatedAt": now_iso_utc(),
    });
    atomic_write_json(&path, &saved, 0o640)?;
    build_preferences_view(ctx, Some(saved))
}

fn handle_mailbox_settings(
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let path = ctx.state_dir.join("mailbox-settings.json");
    let default_settings = serde_json::json!({
        "addresses": [],
        "loginAlerts": false,
        "alertKnownRanges": false,
        "plusFolders": "off",
    });
    let mut settings = read_json_if_exists::<serde_json::Value>(&path)?.unwrap_or(default_settings);
    if op == "webmail.mailbox_settings.update" {
        let body = payload.get("body").unwrap_or(payload);
        if let Some(addresses) = body.get("addresses") {
            let arr = addresses
                .as_array()
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, "addresses must be an array"))?;
            if arr.len() > 5 {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    "at most 5 notification addresses are allowed",
                ));
            }
            let cleaned: Vec<serde_json::Value> = arr
                .iter()
                .filter_map(|v| v.as_str().map(str::trim))
                .filter(|s| !s.is_empty())
                .map(|s| serde_json::json!(s.to_ascii_lowercase()))
                .collect();
            if let Some(obj) = settings.as_object_mut() {
                obj.insert("addresses".to_owned(), serde_json::Value::Array(cleaned));
            }
        }
        if let Some(v) = body.get("loginAlerts").and_then(|v| v.as_bool())
            && let Some(obj) = settings.as_object_mut()
        {
            obj.insert("loginAlerts".to_owned(), serde_json::json!(v));
        }
        if let Some(v) = body.get("alertKnownRanges").and_then(|v| v.as_bool())
            && let Some(obj) = settings.as_object_mut()
        {
            obj.insert("alertKnownRanges".to_owned(), serde_json::json!(v));
        }
        if let Some(pf) = body.get("plusFolders").and_then(|v| v.as_str()) {
            if !matches!(pf, "off" | "existing" | "create") {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    "plusFolders must be off, existing, or create",
                ));
            }
            if let Some(obj) = settings.as_object_mut() {
                obj.insert("plusFolders".to_owned(), serde_json::json!(pf));
            }
        }
        atomic_write_json(&path, &settings, 0o640)?;
    }
    Ok(serde_json::json!({
        "context": { "mailbox": ctx.email },
        "settings": settings,
        "senderAvailable": true,
    }))
}

fn handle_collaboration_op(
    store: &FileDesiredStateStore,
    account: &AccountRecord,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let path = collab_state_path(store, &account.account.id);
    let mut state: serde_json::Value = read_json_if_exists(&path)?.unwrap_or_else(|| {
        serde_json::json!({
            "calendars": [],
            "contacts": [],
            "tasks": [],
        })
    });
    let body = payload.get("body").unwrap_or(payload);
    match op {
        "collaboration.get" => {
            let mailboxes: Vec<serde_json::Value> = store
                .list_service_users(&account.account.id)
                .unwrap_or_default()
                .into_iter()
                .filter(|u| u.services.email)
                .map(|u| {
                    serde_json::json!({
                        "login": u.login,
                        "calendars": state.get("calendars").cloned().unwrap_or_else(|| serde_json::json!([])),
                        "contacts": state.get("contacts").cloned().unwrap_or_else(|| serde_json::json!([])),
                    })
                })
                .collect();
            Ok(serde_json::json!({
                "accountId": account.account.id,
                "username": account.account.username,
                "mailboxes": mailboxes,
                "calendars": state.get("calendars").cloned().unwrap_or_else(|| serde_json::json!([])),
                "contacts": state.get("contacts").cloned().unwrap_or_else(|| serde_json::json!([])),
                "davAvailable": Path::new("/usr/lib/systemd/systemd-socket-proxyd").exists(),
            }))
        }
        "collaboration.calendars.create" => {
            let name = body
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, "Calendar name is required"))?;
            let id = Uuid::new_v4().to_string();
            let entry = serde_json::json!({
                "id": id,
                "name": name,
                "color": body.get("color").and_then(|v| v.as_str()).unwrap_or("#2563eb"),
                "createdAt": now_iso_utc(),
            });
            if let Some(arr) = state.get_mut("calendars").and_then(|v| v.as_array_mut()) {
                arr.push(entry.clone());
            }
            atomic_write_json(&path, &state, 0o640)?;
            Ok(entry)
        }
        "collaboration.calendars.update" => {
            let id = body
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, "Calendar id is required"))?;
            let arr = state
                .get_mut("calendars")
                .and_then(|v| v.as_array_mut())
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "Calendar not found"))?;
            let item = arr
                .iter_mut()
                .find(|c| c.get("id").and_then(|v| v.as_str()) == Some(id))
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "Calendar not found"))?;
            if let Some(obj) = item.as_object_mut() {
                if let Some(name) = body.get("name").and_then(|v| v.as_str()) {
                    obj.insert("name".into(), serde_json::json!(name.trim()));
                }
                if let Some(color) = body.get("color").and_then(|v| v.as_str()) {
                    obj.insert("color".into(), serde_json::json!(color));
                }
                obj.insert("updatedAt".into(), serde_json::json!(now_iso_utc()));
            }
            let out = item.clone();
            atomic_write_json(&path, &state, 0o640)?;
            Ok(out)
        }
        "collaboration.calendars.delete" => {
            let id = body
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, "Calendar id is required"))?;
            let arr = state
                .get_mut("calendars")
                .and_then(|v| v.as_array_mut())
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "Calendar not found"))?;
            let before = arr.len();
            arr.retain(|c| c.get("id").and_then(|v| v.as_str()) != Some(id));
            if arr.len() == before {
                return Err(xpanel_err(ErrorCode::NotFound, "Calendar not found"));
            }
            atomic_write_json(&path, &state, 0o640)?;
            Ok(serde_json::json!({ "deleted": true, "id": id }))
        }
        _ => unreachable!(),
    }
}

fn validate_folder_name(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.starts_with('.')
    {
        return Err(xpanel_err(
            ErrorCode::Validation,
            format!("Invalid mail folder name '{raw}'"),
        ));
    }
    Ok(trimmed.to_string())
}

fn folder_dir(maildir: &Path, folder: &str) -> PathBuf {
    if folder.eq_ignore_ascii_case("INBOX") {
        maildir.to_path_buf()
    } else {
        maildir.join(format!(".{folder}"))
    }
}

fn list_maildir_folders(maildir: &Path) -> Vec<String> {
    let mut folders = BTreeSet::new();
    folders.insert("INBOX".to_string());
    if let Ok(rd) = fs::read_dir(maildir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') && name.len() > 1 && entry.path().is_dir() {
                folders.insert(name[1..].to_string());
            }
        }
    }
    folders.into_iter().collect()
}

fn handle_folders(
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let body = payload.get("body").unwrap_or(payload);
    let sub_path = ctx.state_dir.join("subscriptions.json");
    match op {
        "webmail.folders.list" => {
            let dirs = list_maildir_folders(&ctx.maildir);
            let subs: BTreeSet<String> = read_json_if_exists(&sub_path)?.unwrap_or_default();
            let rows: Vec<serde_json::Value> = dirs
                .iter()
                .map(|name| {
                    let dir = folder_dir(&ctx.maildir, name);
                    let counts = count_folder_messages(&dir);
                    serde_json::json!({
                        "name": name,
                        "subscribed": subs.is_empty() || subs.contains(name) || name == "INBOX",
                        "messages": counts.0,
                        "unread": counts.1,
                    })
                })
                .collect();
            Ok(serde_json::json!({ "folders": rows }))
        }
        "webmail.folders.create" => {
            let name =
                validate_folder_name(body.get("name").and_then(|v| v.as_str()).unwrap_or(""))?;
            let dir = folder_dir(&ctx.maildir, &name);
            for sub in ["cur", "new", "tmp"] {
                fs::create_dir_all(dir.join(sub)).map_err(|e| {
                    xpanel_err(
                        ErrorCode::PreconditionFailed,
                        format!("Failed creating Maildir folder: {e}"),
                    )
                })?;
            }
            Ok(serde_json::json!({ "created": true, "name": name }))
        }
        "webmail.folders.rename" => {
            let from = validate_folder_name(
                body.get("from")
                    .or_else(|| body.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(""),
            )?;
            let to = validate_folder_name(
                body.get("to")
                    .or_else(|| body.get("newName"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(""),
            )?;
            if from.eq_ignore_ascii_case("INBOX") {
                return Err(xpanel_err(ErrorCode::Validation, "Cannot rename INBOX"));
            }
            let src = folder_dir(&ctx.maildir, &from);
            let dst = folder_dir(&ctx.maildir, &to);
            if !src.is_dir() {
                return Err(xpanel_err(ErrorCode::NotFound, "Source folder not found"));
            }
            fs::rename(&src, &dst).map_err(|e| {
                xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("Failed renaming Maildir folder: {e}"),
                )
            })?;
            Ok(serde_json::json!({ "renamed": true, "from": from, "to": to }))
        }
        "webmail.folders.delete" => {
            let name =
                validate_folder_name(body.get("name").and_then(|v| v.as_str()).unwrap_or(""))?;
            if name.eq_ignore_ascii_case("INBOX") {
                return Err(xpanel_err(ErrorCode::Validation, "Cannot delete INBOX"));
            }
            let dir = folder_dir(&ctx.maildir, &name);
            if !dir.is_dir() {
                return Err(xpanel_err(ErrorCode::NotFound, "Folder not found"));
            }
            fs::remove_dir_all(&dir).map_err(|e| {
                xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("Failed deleting Maildir folder: {e}"),
                )
            })?;
            Ok(serde_json::json!({ "deleted": true, "name": name }))
        }
        "webmail.folders.subscription" => {
            let name =
                validate_folder_name(body.get("name").and_then(|v| v.as_str()).unwrap_or(""))?;
            let subscribed = body
                .get("subscribed")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let mut subs: BTreeSet<String> = read_json_if_exists(&sub_path)?.unwrap_or_default();
            if subscribed {
                subs.insert(name.clone());
            } else {
                subs.remove(&name);
            }
            atomic_write_json(&sub_path, &subs, 0o640)?;
            Ok(serde_json::json!({ "name": name, "subscribed": subscribed }))
        }
        _ => unreachable!(),
    }
}

#[derive(Debug, Clone)]
struct MaildirMsg {
    uid: String,
    path: PathBuf,
    unread: bool,
    flagged: bool,
    size_bytes: u64,
    mtime_secs: u64,
    raw: String,
}

fn scan_folder_messages(dir: &Path) -> Vec<MaildirMsg> {
    let mut out = Vec::new();
    for (sub, in_new) in [("new", true), ("cur", false)] {
        let p = dir.join(sub);
        let Ok(rd) = fs::read_dir(&p) else { continue };
        for entry in rd.flatten() {
            let ep = entry.path();
            if !ep.is_file() {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let fname = entry.file_name().to_string_lossy().to_string();
            let flags = fname.split(":2,").nth(1).unwrap_or("");
            let unread = in_new || !flags.contains('S');
            let flagged = flags.contains('F');
            let mtime_secs = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let raw = fs::read(&ep)
                .map(|b| String::from_utf8_lossy(&b[..b.len().min(32768)]).to_string())
                .unwrap_or_default();
            let uid_base = fname.split(':').next().unwrap_or(&fname).to_string();
            out.push(MaildirMsg {
                uid: uid_base,
                path: ep,
                unread,
                flagged,
                size_bytes: meta.len(),
                mtime_secs,
                raw,
            });
        }
    }
    out.sort_by_key(|m| std::cmp::Reverse(m.mtime_secs));
    out
}

fn count_folder_messages(dir: &Path) -> (usize, usize) {
    let mut total = 0usize;
    let mut unread = 0usize;
    for (sub, in_new) in [("new", true), ("cur", false)] {
        let Ok(rd) = fs::read_dir(dir.join(sub)) else {
            continue;
        };
        for entry in rd.flatten() {
            if entry.path().is_file() {
                total += 1;
                let fname = entry.file_name().to_string_lossy().to_string();
                let flags = fname.split(":2,").nth(1).unwrap_or("");
                if in_new || !flags.contains('S') {
                    unread += 1;
                }
            }
        }
    }
    (total, unread)
}

fn extract_header(raw: &str, header_name: &str) -> String {
    let prefix = format!("{}:", header_name.to_ascii_lowercase());
    for line in raw.lines() {
        if line.is_empty() {
            break;
        }
        if line.to_ascii_lowercase().starts_with(&prefix) {
            return line[prefix.len()..].trim().to_string();
        }
    }
    String::new()
}

fn extract_body(raw: &str) -> String {
    if let Some((_, body)) = raw.split_once("\r\n\r\n") {
        return body.to_string();
    }
    if let Some((_, body)) = raw.split_once("\n\n") {
        return body.to_string();
    }
    String::new()
}

fn summarize_msg(m: &MaildirMsg) -> serde_json::Value {
    let body = extract_body(&m.raw);
    let preview: String = body
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(160)
        .collect();
    serde_json::json!({
        "uid": m.uid,
        "from": extract_header(&m.raw, "From"),
        "to": extract_header(&m.raw, "To"),
        "cc": extract_header(&m.raw, "Cc"),
        "subject": extract_header(&m.raw, "Subject"),
        "receivedAt": extract_header(&m.raw, "Date"),
        "preview": preview,
        "unread": m.unread,
        "flagged": m.flagged,
        "sizeBytes": m.size_bytes,
    })
}

fn handle_inbox_list(
    ctx: &ResolvedMailbox,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let query = payload.get("query").unwrap_or(payload);
    let folder = query
        .get("folder")
        .and_then(|v| v.as_str())
        .unwrap_or("INBOX");
    let validated_folder = if folder.eq_ignore_ascii_case("INBOX") {
        "INBOX".to_string()
    } else {
        validate_folder_name(folder)?
    };
    let offset: usize = query
        .get("offset")
        .and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse().ok())
                .or_else(|| v.as_u64().map(|n| n as usize))
        })
        .unwrap_or(0);
    let limit: usize = query
        .get("limit")
        .and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse().ok())
                .or_else(|| v.as_u64().map(|n| n as usize))
        })
        .unwrap_or(50)
        .clamp(1, 200);

    let dir = folder_dir(&ctx.maildir, &validated_folder);
    let msgs = scan_folder_messages(&dir);
    let total = msgs.len();
    let page: Vec<serde_json::Value> = msgs
        .iter()
        .skip(offset)
        .take(limit)
        .map(summarize_msg)
        .collect();

    Ok(serde_json::json!({
        "folder": validated_folder,
        "maildirPresent": ctx.maildir.is_dir(),
        "total": total,
        "offset": offset,
        "limit": limit,
        "messages": page,
    }))
}

fn find_msg_by_uid<'a>(msgs: &'a [MaildirMsg], uid: &str) -> Result<&'a MaildirMsg> {
    msgs.iter()
        .find(|m| m.uid == uid)
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, format!("Message '{uid}' not found")))
}

fn handle_inbox_read(
    ctx: &ResolvedMailbox,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let uid = payload
        .get("uid")
        .and_then(|v| {
            v.as_str()
                .map(ToString::to_string)
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        })
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "Message uid is required"))?;
    let folder = payload
        .get("folder")
        .and_then(|v| v.as_str())
        .unwrap_or("INBOX");
    let dir = folder_dir(&ctx.maildir, folder);
    let msgs = scan_folder_messages(&dir);
    let m = find_msg_by_uid(&msgs, &uid)?;
    let full = fs::read_to_string(&m.path).unwrap_or_else(|_| m.raw.clone());
    Ok(serde_json::json!({
        "uid": m.uid,
        "from": extract_header(&full, "From"),
        "to": extract_header(&full, "To"),
        "cc": extract_header(&full, "Cc"),
        "subject": extract_header(&full, "Subject"),
        "receivedAt": extract_header(&full, "Date"),
        "messageId": extract_header(&full, "Message-ID"),
        "body": extract_body(&full),
        "unread": m.unread,
        "flagged": m.flagged,
        "sizeBytes": m.size_bytes,
    }))
}

fn handle_inbox_delete(
    ctx: &ResolvedMailbox,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let uid = payload
        .get("uid")
        .and_then(|v| {
            v.as_str()
                .map(ToString::to_string)
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        })
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "Message uid is required"))?;
    let folder = payload
        .get("folder")
        .and_then(|v| v.as_str())
        .unwrap_or("INBOX");
    let dir = folder_dir(&ctx.maildir, folder);
    let msgs = scan_folder_messages(&dir);
    let m = find_msg_by_uid(&msgs, &uid)?;
    fs::remove_file(&m.path).map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("Failed deleting message: {e}"),
        )
    })?;
    Ok(serde_json::json!({ "deleted": true, "uid": uid }))
}

fn handle_inbox_move(
    ctx: &ResolvedMailbox,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let body = payload.get("body").unwrap_or(payload);
    let uid = payload
        .get("uid")
        .and_then(|v| {
            v.as_str()
                .map(ToString::to_string)
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        })
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "Message uid is required"))?;
    let from = payload
        .get("folder")
        .and_then(|v| v.as_str())
        .unwrap_or("INBOX");
    let target = validate_folder_name(
        body.get("targetFolder")
            .or_else(|| body.get("destination"))
            .and_then(|v| v.as_str())
            .unwrap_or(""),
    )?;
    let src_dir = folder_dir(&ctx.maildir, from);
    let msgs = scan_folder_messages(&src_dir);
    let m = find_msg_by_uid(&msgs, &uid)?;
    let dst_cur = folder_dir(&ctx.maildir, &target).join("cur");
    fs::create_dir_all(&dst_cur).map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("Failed creating target folder: {e}"),
        )
    })?;
    let fname = m
        .path
        .file_name()
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "Invalid message file"))?;
    fs::rename(&m.path, dst_cur.join(fname)).map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("Failed moving message: {e}"),
        )
    })?;
    Ok(serde_json::json!({ "moved": true, "uid": uid, "folder": target }))
}

fn handle_inbox_flag(
    ctx: &ResolvedMailbox,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let body = payload.get("body").unwrap_or(payload);
    let uid = payload
        .get("uid")
        .and_then(|v| {
            v.as_str()
                .map(ToString::to_string)
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        })
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "Message uid is required"))?;
    let folder = payload
        .get("folder")
        .and_then(|v| v.as_str())
        .unwrap_or("INBOX");
    let dir = folder_dir(&ctx.maildir, folder);
    let msgs = scan_folder_messages(&dir);
    let m = find_msg_by_uid(&msgs, &uid)?;

    let mut flags = BTreeSet::new();
    if let Some(existing) = m
        .path
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.split(":2,").nth(1))
    {
        for ch in existing.chars() {
            flags.insert(ch);
        }
    }
    if let Some(unread) = body.get("unread").and_then(|v| v.as_bool()) {
        if unread {
            flags.remove(&'S');
        } else {
            flags.insert('S');
        }
    }
    if let Some(flagged) = body.get("flagged").and_then(|v| v.as_bool()) {
        if flagged {
            flags.insert('F');
        } else {
            flags.remove(&'F');
        }
    }
    let cur_dir = dir.join("cur");
    let _ = fs::create_dir_all(&cur_dir);
    let flag_str: String = flags.into_iter().collect();
    let new_path = cur_dir.join(format!("{}:2,{flag_str}", m.uid));
    if new_path != m.path {
        fs::rename(&m.path, &new_path).map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("Failed updating Maildir flags: {e}"),
            )
        })?;
    }
    Ok(serde_json::json!({ "updated": true, "uid": uid }))
}

fn handle_inbox_report(
    ctx: &ResolvedMailbox,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let uid = payload
        .get("uid")
        .and_then(|v| {
            v.as_str()
                .map(ToString::to_string)
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        })
        .unwrap_or_default();
    let junk_cur = folder_dir(&ctx.maildir, "Junk").join("cur");
    if !uid.is_empty() {
        let msgs = scan_folder_messages(&ctx.maildir);
        if let Ok(m) = find_msg_by_uid(&msgs, &uid)
            && let Some(fname) = m.path.file_name()
        {
            let _ = fs::create_dir_all(&junk_cur);
            let _ = fs::rename(&m.path, junk_cur.join(fname));
        }
    }
    Ok(serde_json::json!({ "reported": true, "uid": uid }))
}

fn handle_search(ctx: &ResolvedMailbox, payload: &serde_json::Value) -> Result<serde_json::Value> {
    let query_str = payload
        .get("query")
        .and_then(|q| {
            q.get("q")
                .and_then(|v| v.as_str())
                .or_else(|| q.get("term").and_then(|v| v.as_str()))
                .or_else(|| q.as_str())
        })
        .or_else(|| payload.get("q").and_then(|v| v.as_str()))
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if query_str.is_empty() {
        return Ok(serde_json::json!({ "messages": [], "total": 0 }));
    }
    let mut matches = Vec::new();
    for folder in list_maildir_folders(&ctx.maildir) {
        for m in scan_folder_messages(&folder_dir(&ctx.maildir, &folder)) {
            if m.raw.to_ascii_lowercase().contains(&query_str) {
                let mut val = summarize_msg(&m);
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("folder".into(), serde_json::json!(folder));
                }
                matches.push(val);
            }
        }
    }
    Ok(serde_json::json!({ "total": matches.len(), "messages": matches }))
}

fn handle_drafts(
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let path = ctx.state_dir.join("drafts.json");
    let mut drafts: Vec<serde_json::Value> = read_json_if_exists(&path)?.unwrap_or_default();
    let body = payload.get("body").unwrap_or(payload);
    let id = body
        .get("id")
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let record = serde_json::json!({
        "id": id,
        "op": op,
        "to": body.get("to").cloned().unwrap_or_else(|| serde_json::json!([])),
        "cc": body.get("cc").cloned().unwrap_or_else(|| serde_json::json!([])),
        "subject": body.get("subject").and_then(|v| v.as_str()).unwrap_or(""),
        "textBody": body.get("textBody").and_then(|v| v.as_str()).unwrap_or(""),
        "updatedAt": now_iso_utc(),
    });
    drafts.retain(|d| d.get("id").and_then(|v| v.as_str()) != Some(&id));
    drafts.push(record.clone());
    atomic_write_json(&path, &drafts, 0o640)?;
    Ok(record)
}

fn validate_mail_header_value(raw: &str, label: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.contains('\r') || trimmed.contains('\n') || trimmed.contains('\0') {
        return Err(xpanel_err(
            ErrorCode::Validation,
            format!("Illegal control characters in {label}"),
        ));
    }
    Ok(trimmed.to_string())
}

async fn handle_send(
    _executor: &LinuxHostExecutor,
    ctx: &ResolvedMailbox,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let body = payload.get("body").unwrap_or(payload);
    let from = validate_mail_header_value(
        body.get("from")
            .and_then(|v| v.as_str())
            .unwrap_or(&ctx.email),
        "From",
    )?;
    if !from.eq_ignore_ascii_case(&ctx.email) {
        let identities: Vec<serde_json::Value> =
            read_json_if_exists(&ctx.state_dir.join("identities.json"))?.unwrap_or_default();
        let allowed = identities.iter().any(|i| {
            i.get("email")
                .and_then(|v| v.as_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(&from))
        });
        if !allowed {
            return Err(xpanel_err(
                ErrorCode::Forbidden,
                "Sender address is not an authorized identity for this mailbox",
            ));
        }
    }
    let to_vals: Vec<String> = match body.get("to") {
        Some(serde_json::Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str())
            .map(|s| validate_mail_header_value(s, "To"))
            .collect::<Result<Vec<_>>>()?,
        Some(serde_json::Value::String(s)) => s
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| validate_mail_header_value(s, "To"))
            .collect::<Result<Vec<_>>>()?,
        _ => Vec::new(),
    };
    if to_vals.is_empty() {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "At least one recipient address is required",
        ));
    }
    let subject = validate_mail_header_value(
        body.get("subject").and_then(|v| v.as_str()).unwrap_or(""),
        "Subject",
    )?;
    let text_body = body
        .get("textBody")
        .or_else(|| body.get("body"))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let sendmail = "/usr/sbin/sendmail";
    if !Path::new(sendmail).exists() {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "MTA (/usr/sbin/sendmail) is not provisioned on this host",
        ));
    }

    let message_id = format!("<{}.{}@{}>", Uuid::new_v4(), now_unix_secs(), ctx.domain);
    let rfc822 = format!(
        "From: {from}\r\nTo: {}\r\nSubject: {subject}\r\nMessage-ID: {message_id}\r\nDate: {}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{text_body}\r\n",
        to_vals.join(", "),
        now_iso_utc()
    );

    let mut child = Command::new(sendmail)
        .env_clear()
        .arg("-oi")
        .arg("-t")
        .arg("-f")
        .arg(&from)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("Failed spawning sendmail: {e}"),
            )
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(rfc822.as_bytes()).await.map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("Failed writing message to MTA: {e}"),
            )
        })?;
    }
    let output = child.wait_with_output().await.map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("Sendmail failed: {e}"),
        )
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("MTA rejected message submission: {}", stderr.trim()),
        ));
    }

    // Store copy in .Sent/cur if maildir exists or can be initialized
    let sent_cur = folder_dir(&ctx.maildir, "Sent").join("cur");
    if fs::create_dir_all(&sent_cur).is_ok() {
        let sent_path = sent_cur.join(format!("{}.{}:2,S", now_unix_secs(), Uuid::new_v4()));
        if let Ok(mut f) = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&sent_path)
        {
            let _ = f.write_all(rfc822.as_bytes());
        }
    }

    Ok(serde_json::json!({
        "submissionStatus": "accepted_by_mta",
        "messageId": message_id,
        "from": from,
        "to": to_vals,
        "sentAt": now_iso_utc(),
    }))
}

fn handle_identities(
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let path = ctx.state_dir.join("identities.json");
    let mut list: Vec<serde_json::Value> = read_json_if_exists(&path)?.unwrap_or_default();
    let body = payload.get("body").unwrap_or(payload);
    match op {
        "webmail.identities.list" => Ok(serde_json::json!({ "identities": list })),
        "webmail.identities.create" => {
            let id = Uuid::new_v4().to_string();
            let entry = serde_json::json!({
                "id": id,
                "name": body.get("name").and_then(|v| v.as_str()).unwrap_or(&ctx.local_part),
                "email": body.get("email").and_then(|v| v.as_str()).unwrap_or(&ctx.email),
                "signature": body.get("signature").and_then(|v| v.as_str()).unwrap_or(""),
                "isDefault": body.get("isDefault").and_then(|v| v.as_bool()).unwrap_or(false),
            });
            list.push(entry.clone());
            atomic_write_json(&path, &list, 0o640)?;
            Ok(entry)
        }
        "webmail.identities.update" => {
            let id = payload
                .get("id")
                .or_else(|| body.get("id"))
                .and_then(|v| v.as_str())
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, "Identity id is required"))?;
            let item = list
                .iter_mut()
                .find(|x| x.get("id").and_then(|v| v.as_str()) == Some(id))
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "Identity not found"))?;
            if let (Some(dst), Some(src)) = (item.as_object_mut(), body.as_object()) {
                for (k, v) in src {
                    if k != "id" {
                        dst.insert(k.clone(), v.clone());
                    }
                }
            }
            let out = item.clone();
            atomic_write_json(&path, &list, 0o640)?;
            Ok(out)
        }
        "webmail.identities.delete" => {
            let id = payload
                .get("id")
                .or_else(|| body.get("id"))
                .and_then(|v| v.as_str())
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, "Identity id is required"))?;
            list.retain(|x| x.get("id").and_then(|v| v.as_str()) != Some(id));
            atomic_write_json(&path, &list, 0o640)?;
            Ok(serde_json::json!({ "deleted": true, "id": id }))
        }
        _ => unreachable!(),
    }
}

fn handle_spam_preferences(
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let path = ctx.state_dir.join("spam.json");
    let raw = if op == "webmail.spam_preferences.update" {
        update_state_doc(&path, payload, default_spam_prefs())?
    } else {
        read_state_doc(&path, default_spam_prefs())?
    };
    let enabled = raw
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let score = raw
        .get("addHeaderScore")
        .or_else(|| raw.get("threshold"))
        .and_then(|v| v.as_f64())
        .unwrap_or(5.0);
    let spam_box = raw
        .get("spamBoxEnabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let has_prefs = raw.get("updatedAt").is_some();
    let rev = sha256_hex(raw.to_string().as_bytes());
    Ok(serde_json::json!({
        "context": { "mailbox": ctx.email },
        "revision": rev,
        "inherited": {
            "source": "default",
            "enabled": false,
            "addHeaderScore": 5.0,
            "spamBoxEnabled": true,
            "autoDeleteFloor": serde_json::Value::Null,
        },
        "preferences": if has_prefs { raw.clone() } else { serde_json::Value::Null },
        "effective": {
            "enabled": enabled,
            "addHeaderScore": score,
            "spamBoxEnabled": spam_box,
            "source": if has_prefs { "mailbox" } else { "account" },
        },
        "review": serde_json::Value::Null,
        "capabilities": { "canSave": true, "mta": "unverified", "sieve": "unverified" },
        "application": { "status": "saved_only", "applied": false },
    }))
}

fn handle_autoresponder(
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let path = ctx.state_dir.join("autoresponder.json");
    let default_val = serde_json::json!({
        "mailbox": ctx.email,
        "enabled": false,
        "subject": "Out of Office",
        "body": "",
        "htmlBody": "",
        "startDate": serde_json::Value::Null,
        "endDate": serde_json::Value::Null,
        "replyIntervalHours": 24,
        "compiledSieve": "",
        "updatedAt": now_iso_utc(),
    });
    let doc = if op == "webmail.autoresponder.update" {
        update_state_doc(&path, payload, default_val)?
    } else {
        read_state_doc(&path, default_val)?
    };
    let rev = sha256_hex(doc.to_string().as_bytes());
    let has_saved = path.exists();
    Ok(serde_json::json!({
        "context": { "mailbox": ctx.email },
        "vacation": if has_saved { doc } else { serde_json::Value::Null },
        "revision": rev,
        "application": { "state": "saved_only", "reason": serde_json::Value::Null },
    }))
}

fn handle_filters(
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let path = ctx.state_dir.join("filters.json");
    let body = payload.get("body").unwrap_or(payload);
    if op == "webmail.filters.test" {
        return Ok(serde_json::json!({
            "rules": [],
            "notRun": 0,
            "outcome": {
                "folders": [],
                "discarded": false,
                "rejected": false,
                "markedRead": false,
                "stopped": false,
                "redirects": [],
            },
        }));
    }
    let mut rules: Vec<serde_json::Value> = read_json_if_exists::<serde_json::Value>(&path)?
        .and_then(|v| v.get("filters").and_then(|f| f.as_array()).cloned())
        .unwrap_or_default();
    let mut modified = false;
    match op {
        "webmail.filters.create" => {
            let mut item = if body.is_object() {
                body.clone()
            } else {
                serde_json::json!({})
            };
            if let Some(obj) = item.as_object_mut() {
                obj.entry("id")
                    .or_insert_with(|| serde_json::json!(Uuid::new_v4().to_string()));
                obj.insert("updatedAt".into(), serde_json::json!(now_iso_utc()));
            }
            rules.push(item);
            modified = true;
        }
        "webmail.filters.update" => {
            if let Some(id) = payload.get("id").and_then(|v| v.as_str())
                && let Some(existing) = rules
                    .iter_mut()
                    .find(|r| r.get("id").and_then(|v| v.as_str()) == Some(id))
                && let (Some(dst), Some(src)) = (existing.as_object_mut(), body.as_object())
            {
                for (k, v) in src {
                    dst.insert(k.clone(), v.clone());
                }
                dst.insert("updatedAt".into(), serde_json::json!(now_iso_utc()));
                modified = true;
            }
        }
        "webmail.filters.delete" => {
            if let Some(id) = payload.get("id").and_then(|v| v.as_str()) {
                rules.retain(|r| r.get("id").and_then(|v| v.as_str()) != Some(id));
                modified = true;
            }
        }
        "webmail.filters.reorder" => {
            let order: Vec<String> = body
                .get("order")
                .or_else(|| body.get("ids"))
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            if !order.is_empty() {
                let mut reordered = Vec::with_capacity(rules.len());
                for id in &order {
                    if let Some(pos) = rules
                        .iter()
                        .position(|r| r.get("id").and_then(|v| v.as_str()) == Some(id.as_str()))
                    {
                        reordered.push(rules.remove(pos));
                    }
                }
                reordered.extend(rules);
                rules = reordered;
                modified = true;
            }
        }
        _ => {}
    }
    if modified {
        atomic_write_json(
            &path,
            &serde_json::json!({ "filters": &rules, "updatedAt": now_iso_utc() }),
            0o640,
        )?;
    }
    let rev = sha256_hex(serde_json::json!(&rules).to_string().as_bytes());
    Ok(serde_json::json!({
        "filters": rules,
        "revision": rev,
        "compilation": { "status": "ready" },
        "compiledSieve": serde_json::Value::Null,
    }))
}

const CONTACTS_PER_MAILBOX_MAX: usize = 10_000;
const CONTACT_GROUPS_PER_MAILBOX_MAX: usize = 256;
const CONTACT_GROUPS_PER_CONTACT_MAX: usize = 32;

fn is_forbidden_group_char(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{061c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
                | '\u{feff}'
        )
}

fn normalize_contact_group_name(raw: &str) -> Result<String> {
    if raw.chars().any(is_forbidden_group_char) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "group name must be safe text",
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 64 {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "group name must contain 1 through 64 characters",
        ));
    }
    Ok(trimmed.to_string())
}

fn contact_groups_of(contact: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = contact.get("groups").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(s) = item.as_str() {
                let t = s.trim();
                if !t.is_empty() && !out.iter().any(|existing| existing == t) {
                    out.push(t.to_string());
                }
            }
        }
    }
    if out.is_empty()
        && let Some(single) = contact.get("group").and_then(|v| v.as_str())
    {
        let t = single.trim();
        if !t.is_empty() {
            out.push(t.to_string());
        }
    }
    out
}

fn set_contact_groups_field(contact: &mut serde_json::Value, groups: &[String]) {
    if let Some(obj) = contact.as_object_mut() {
        obj.insert("groups".into(), serde_json::json!(groups));
        if obj.contains_key("group") {
            obj.insert(
                "group".into(),
                groups
                    .first()
                    .map(|s| serde_json::Value::String(s.clone()))
                    .unwrap_or(serde_json::Value::Null),
            );
        }
    }
}

fn contact_revision_hex(contact: &serde_json::Value) -> String {
    let id = contact.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let full_name = contact
        .get("fullName")
        .or_else(|| contact.get("displayName"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let email = contact.get("email").and_then(|v| v.as_str()).unwrap_or("");
    let phone = contact.get("phone").and_then(|v| v.as_str()).unwrap_or("");
    let org = contact
        .get("organization")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let title = contact.get("title").and_then(|v| v.as_str()).unwrap_or("");
    let groups = contact_groups_of(contact);
    let created_at = contact
        .get("createdAt")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let canonical =
        serde_json::json!([id, full_name, email, phone, org, title, groups, created_at]);
    sha256_hex(canonical.to_string().as_bytes())
}

fn project_contact_record(mailbox: &str, contact: &serde_json::Value) -> serde_json::Value {
    let id = contact.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let full_name = contact
        .get("fullName")
        .or_else(|| contact.get("displayName"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let email = contact.get("email").and_then(|v| v.as_str()).unwrap_or("");
    let phone = contact.get("phone").and_then(|v| v.as_str()).unwrap_or("");
    let org = contact
        .get("organization")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let title = contact.get("title").and_then(|v| v.as_str()).unwrap_or("");
    let groups = contact_groups_of(contact);
    let created_at = contact
        .get("createdAt")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let owner = contact
        .get("owner")
        .and_then(|v| v.as_str())
        .unwrap_or(mailbox);
    let shares = contact
        .get("shares")
        .cloned()
        .unwrap_or_else(|| serde_json::json!([]));
    let vcard = contact
        .get("vcard")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let mut lines = vec![
                "BEGIN:VCARD".to_string(),
                "VERSION:3.0".to_string(),
                format!("FN:{full_name}"),
            ];
            if !email.is_empty() {
                lines.push(format!("EMAIL;TYPE=INTERNET:{email}"));
            }
            if !phone.is_empty() {
                lines.push(format!("TEL;TYPE=CELL:{phone}"));
            }
            if !groups.is_empty() {
                lines.push(format!("CATEGORIES:{}", groups.join(",")));
            }
            lines.push("END:VCARD".to_string());
            lines.join("\r\n")
        });
    serde_json::json!({
        "id": id,
        "owner": owner,
        "fullName": full_name,
        "displayName": full_name,
        "email": email,
        "phone": phone,
        "organization": org,
        "title": title,
        "groups": groups,
        "shares": shares,
        "vcard": vcard,
        "createdAt": created_at,
        "revision": contact_revision_hex(contact),
    })
}

fn project_contact_groups_snapshot(
    mailbox: &str,
    groups_doc: &[serde_json::Value],
    contacts: &[serde_json::Value],
) -> serde_json::Value {
    let mut catalog: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
    for entry in groups_doc {
        if let Some(name) = entry.get("name").and_then(|v| v.as_str()) {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                let id = entry
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| sha256_hex(trimmed.as_bytes()));
                let created_at = entry
                    .get("createdAt")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                catalog
                    .entry(trimmed.to_string())
                    .or_insert((id, created_at));
            }
        }
    }
    let mut memberships: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for contact in contacts {
        let cid = contact
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        for gname in contact_groups_of(contact) {
            catalog
                .entry(gname.clone())
                .or_insert_with(|| (sha256_hex(gname.as_bytes()), None));
            if !cid.is_empty() {
                memberships.entry(gname).or_default().push(cid.clone());
            }
        }
    }
    let mut contact_revs: BTreeMap<String, String> = BTreeMap::new();
    let mut projected_contacts = Vec::with_capacity(contacts.len());
    for contact in contacts {
        let cid = contact.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let rev = contact_revision_hex(contact);
        if !cid.is_empty() {
            contact_revs.insert(cid.to_string(), rev.clone());
        }
        let proj = project_contact_record(mailbox, contact);
        projected_contacts.push(proj);
    }

    let mut projected_groups = Vec::with_capacity(catalog.len());
    for (name, (id, created_at)) in &catalog {
        let mut cids = memberships.remove(name).unwrap_or_default();
        cids.sort();
        cids.dedup();
        let member_revs: Vec<serde_json::Value> = cids
            .iter()
            .map(|cid| {
                serde_json::json!([cid, contact_revs.get(cid).map(String::as_str).unwrap_or("")])
            })
            .collect();
        let rev = sha256_hex(
            serde_json::json!([mailbox, name, created_at, member_revs])
                .to_string()
                .as_bytes(),
        );
        projected_groups.push(serde_json::json!({
            "id": id,
            "name": name,
            "contactIds": cids,
            "revision": rev,
        }));
    }
    let collection_rev = sha256_hex(
        serde_json::json!([mailbox, projected_groups, contact_revs])
            .to_string()
            .as_bytes(),
    );
    serde_json::json!({
        "context": { "mailbox": mailbox },
        "contacts": projected_contacts,
        "groups": projected_groups,
        "revision": collection_rev,
        "capacity": {
            "ownedContacts": contacts.len(),
            "maxContacts": CONTACTS_PER_MAILBOX_MAX,
            "groups": catalog.len(),
            "maxGroups": CONTACT_GROUPS_PER_MAILBOX_MAX,
            "maxGroupsPerContact": CONTACT_GROUPS_PER_CONTACT_MAX,
        },
    })
}

fn parse_unique_contact_ids(
    value: Option<&serde_json::Value>,
    contacts: &[serde_json::Value],
) -> Result<Vec<String>> {
    let Some(raw) = value else {
        return Ok(Vec::new());
    };
    let arr = raw.as_array().ok_or_else(|| {
        xpanel_err(
            ErrorCode::Validation,
            "contactIds must be a bounded array of contact IDs",
        )
    })?;
    if arr.len() > CONTACTS_PER_MAILBOX_MAX.max(contacts.len()) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "contactIds exceeds mailbox contact limit",
        ));
    }
    let mut ids = Vec::with_capacity(arr.len());
    let mut seen = BTreeSet::new();
    for item in arr {
        let s = item
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                xpanel_err(
                    ErrorCode::Validation,
                    "contactIds must be a bounded array of contact IDs",
                )
            })?;
        if !seen.insert(s.to_string()) {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "contactIds must be unique",
            ));
        }
        if !contacts
            .iter()
            .any(|c| c.get("id").and_then(|v| v.as_str()) == Some(s))
        {
            return Err(xpanel_err(ErrorCode::NotFound, "contact not found"));
        }
        ids.push(s.to_string());
    }
    Ok(ids)
}

fn handle_contacts(
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let path = ctx.state_dir.join("contacts.json");
    let gp = ctx.state_dir.join("contact-groups.json");
    let mut contacts: Vec<serde_json::Value> = read_json_if_exists(&path)?.unwrap_or_default();
    let body = payload.get("body").unwrap_or(payload);
    match op {
        "webmail.contacts.list" => Ok(serde_json::json!({ "contacts": contacts })),
        "webmail.contacts.create" => {
            let full_name = body
                .get("fullName")
                .or_else(|| body.get("displayName"))
                .or_else(|| body.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let group_single = body.get("group").and_then(|v| v.as_str());
            let mut groups: Vec<String> = Vec::new();
            if let Some(arr) = body.get("groups").and_then(|v| v.as_array()) {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        groups.push(normalize_contact_group_name(s)?);
                    }
                }
            } else if let Some(g) = group_single.filter(|s| !s.trim().is_empty()) {
                groups.push(normalize_contact_group_name(g)?);
            }
            let entry = serde_json::json!({
                "id": Uuid::new_v4().to_string(),
                "owner": ctx.email,
                "fullName": full_name,
                "displayName": full_name,
                "email": body.get("email").and_then(|v| v.as_str()).unwrap_or(""),
                "phone": body.get("phone").and_then(|v| v.as_str()).unwrap_or(""),
                "organization": body.get("organization").and_then(|v| v.as_str()).unwrap_or(""),
                "title": body.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                "group": group_single,
                "groups": groups,
                "createdAt": now_iso_utc(),
            });
            contacts.push(entry.clone());
            atomic_write_json(&path, &contacts, 0o640)?;
            Ok(serde_json::json!({
                "contact": project_contact_record(&ctx.email, &entry),
                "id": entry["id"],
                "displayName": entry["displayName"],
                "email": entry["email"],
                "phone": entry["phone"],
                "group": entry["group"],
                "createdAt": entry["createdAt"],
            }))
        }
        "webmail.contacts.import" => {
            let items = body
                .get("contacts")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let count = items.len();
            contacts.extend(items);
            atomic_write_json(&path, &contacts, 0o640)?;
            Ok(serde_json::json!({ "imported": count }))
        }
        "webmail.contact_groups" => {
            let mut groups: Vec<serde_json::Value> = read_json_if_exists(&gp)?.unwrap_or_default();
            let method = payload
                .get("method")
                .and_then(|v| v.as_str())
                .unwrap_or("GET");
            if method.eq_ignore_ascii_case("POST")
                || (method == "GET" && body.get("name").is_some() && !body.is_null())
            {
                let before = project_contact_groups_snapshot(&ctx.email, &groups, &contacts);
                if let Some(expected) = body.get("expectedRevision").and_then(|v| v.as_str())
                    && before["revision"].as_str() != Some(expected)
                {
                    return Err(xpanel_err(
                        ErrorCode::Conflict,
                        "contacts or group changed; reload before saving",
                    ));
                }
                let name = normalize_contact_group_name(
                    body.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                )?;
                let existing_names: BTreeSet<String> = before["groups"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|g| g.get("name").and_then(|v| v.as_str()).map(str::to_string))
                    .collect();
                if existing_names.contains(&name) {
                    return Err(xpanel_err(
                        ErrorCode::Conflict,
                        "contact group name already exists",
                    ));
                }
                if existing_names.len() >= CONTACT_GROUPS_PER_MAILBOX_MAX {
                    return Err(xpanel_err(
                        ErrorCode::LimitExceeded,
                        "mailbox contact group capacity reached",
                    ));
                }
                let contact_ids = parse_unique_contact_ids(body.get("contactIds"), &contacts)?;
                let selected: BTreeSet<String> = contact_ids.iter().cloned().collect();
                for c in &mut contacts {
                    let cid = c.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    if selected.contains(cid) {
                        let mut cgroups = contact_groups_of(c);
                        if !cgroups.iter().any(|g| g == &name) {
                            if cgroups.len() >= CONTACT_GROUPS_PER_CONTACT_MAX {
                                return Err(xpanel_err(
                                    ErrorCode::LimitExceeded,
                                    "contact group capacity reached",
                                ));
                            }
                            cgroups.push(name.clone());
                            set_contact_groups_field(c, &cgroups);
                        }
                    }
                }
                let entry = serde_json::json!({
                    "id": Uuid::new_v4().to_string(),
                    "name": name,
                    "createdAt": now_iso_utc(),
                });
                groups.push(entry.clone());
                if !selected.is_empty() {
                    atomic_write_json(&path, &contacts, 0o640)?;
                }
                atomic_write_json(&gp, &groups, 0o640)?;
                let mut snap = project_contact_groups_snapshot(&ctx.email, &groups, &contacts);
                if let Some(obj) = snap.as_object_mut() {
                    obj.insert("created".into(), entry);
                }
                Ok(snap)
            } else {
                Ok(project_contact_groups_snapshot(
                    &ctx.email, &groups, &contacts,
                ))
            }
        }
        "webmail.contacts.groups.update" => {
            let contact_id = payload
                .get("id")
                .or_else(|| body.get("id"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, "contact id is required"))?;
            let groups_doc: Vec<serde_json::Value> = read_json_if_exists(&gp)?.unwrap_or_default();
            let before = project_contact_groups_snapshot(&ctx.email, &groups_doc, &contacts);
            let known_groups: BTreeSet<String> = before["groups"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|g| g.get("name").and_then(|v| v.as_str()).map(str::to_string))
                .collect();

            let idx = contacts
                .iter()
                .position(|c| {
                    c.get("id")
                        .and_then(|v| v.as_str())
                        .is_some_and(|cid| cid.eq_ignore_ascii_case(contact_id))
                })
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "contact not found"))?;
            let current_rev = contact_revision_hex(&contacts[idx]);
            if let Some(expected) = body.get("expectedRevision").and_then(|v| v.as_str())
                && expected != current_rev
            {
                return Err(xpanel_err(
                    ErrorCode::Conflict,
                    "contacts or group changed; reload before saving",
                ));
            }
            let raw_groups = body
                .get("groups")
                .and_then(|v| v.as_array())
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, "groups array is required"))?;
            let prev_len = contact_groups_of(&contacts[idx]).len();
            if raw_groups.len() > CONTACT_GROUPS_PER_CONTACT_MAX.max(prev_len) {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    "contact group capacity may not grow beyond the mailbox limit",
                ));
            }
            let mut next_groups = Vec::with_capacity(raw_groups.len());
            let mut seen = BTreeSet::new();
            for item in raw_groups {
                let name = normalize_contact_group_name(item.as_str().ok_or_else(|| {
                    xpanel_err(ErrorCode::Validation, "group name must be safe text")
                })?)?;
                if !seen.insert(name.clone()) {
                    return Err(xpanel_err(
                        ErrorCode::Validation,
                        "contact group names must be unique",
                    ));
                }
                if !known_groups.contains(&name) {
                    return Err(xpanel_err(ErrorCode::NotFound, "contact group not found"));
                }
                next_groups.push(name);
            }
            set_contact_groups_field(&mut contacts[idx], &next_groups);
            atomic_write_json(&path, &contacts, 0o640)?;
            Ok(serde_json::json!({
                "contact": project_contact_record(&ctx.email, &contacts[idx]),
            }))
        }
        "webmail.contact_groups.rename" => {
            let current_name = normalize_contact_group_name(
                payload.get("name").and_then(|v| v.as_str()).unwrap_or(""),
            )?;
            let mut groups_doc: Vec<serde_json::Value> =
                read_json_if_exists(&gp)?.unwrap_or_default();
            let before = project_contact_groups_snapshot(&ctx.email, &groups_doc, &contacts);
            let current_group = before["groups"]
                .as_array()
                .and_then(|arr| {
                    arr.iter().find(|g| {
                        g.get("name").and_then(|v| v.as_str()) == Some(current_name.as_str())
                    })
                })
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "contact group not found"))?;
            if let Some(expected) = body.get("expectedRevision").and_then(|v| v.as_str())
                && current_group.get("revision").and_then(|v| v.as_str()) != Some(expected)
                && before.get("revision").and_then(|v| v.as_str()) != Some(expected)
            {
                return Err(xpanel_err(
                    ErrorCode::Conflict,
                    "contacts or group changed; reload before saving",
                ));
            }
            let next_name = match body.get("name").and_then(|v| v.as_str()) {
                Some(raw) => normalize_contact_group_name(raw)?,
                None => current_name.clone(),
            };
            if next_name != current_name
                && before["groups"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|g| g.get("name").and_then(|v| v.as_str()) == Some(next_name.as_str()))
            {
                return Err(xpanel_err(
                    ErrorCode::Conflict,
                    "contact group name already exists",
                ));
            }
            if body.get("contactIds").is_some() {
                let ids = parse_unique_contact_ids(body.get("contactIds"), &contacts)?;
                let selected: BTreeSet<String> = ids.into_iter().collect();
                for c in &mut contacts {
                    let cid = c
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let prev = contact_groups_of(c);
                    let mut next: Vec<String> = prev
                        .iter()
                        .filter(|g| *g != &current_name && *g != &next_name)
                        .cloned()
                        .collect();
                    if selected.contains(&cid) {
                        next.push(next_name.clone());
                    }
                    if next.len() > CONTACT_GROUPS_PER_CONTACT_MAX.max(prev.len()) {
                        return Err(xpanel_err(
                            ErrorCode::LimitExceeded,
                            "contact group capacity reached",
                        ));
                    }
                    if next != prev {
                        set_contact_groups_field(c, &next);
                    }
                }
            } else if next_name != current_name {
                for c in &mut contacts {
                    let prev = contact_groups_of(c);
                    if prev.iter().any(|g| g == &current_name) {
                        let mut next = Vec::with_capacity(prev.len());
                        for g in prev {
                            let target = if g == current_name {
                                next_name.clone()
                            } else {
                                g
                            };
                            if !next.contains(&target) {
                                next.push(target);
                            }
                        }
                        set_contact_groups_field(c, &next);
                    }
                }
            }
            if let Some(entry) = groups_doc
                .iter_mut()
                .find(|g| g.get("name").and_then(|v| v.as_str()) == Some(current_name.as_str()))
            {
                if let Some(obj) = entry.as_object_mut() {
                    obj.insert("name".into(), serde_json::json!(next_name));
                    obj.insert("updatedAt".into(), serde_json::json!(now_iso_utc()));
                }
            } else {
                groups_doc.push(serde_json::json!({
                    "id": Uuid::new_v4().to_string(),
                    "name": next_name,
                    "createdAt": now_iso_utc(),
                }));
            }
            atomic_write_json(&path, &contacts, 0o640)?;
            atomic_write_json(&gp, &groups_doc, 0o640)?;
            Ok(project_contact_groups_snapshot(
                &ctx.email,
                &groups_doc,
                &contacts,
            ))
        }
        "webmail.contact_groups.delete" => {
            let group_name = normalize_contact_group_name(
                payload.get("name").and_then(|v| v.as_str()).unwrap_or(""),
            )?;
            let mut groups_doc: Vec<serde_json::Value> =
                read_json_if_exists(&gp)?.unwrap_or_default();
            let before = project_contact_groups_snapshot(&ctx.email, &groups_doc, &contacts);
            let current_group = before["groups"]
                .as_array()
                .and_then(|arr| {
                    arr.iter().find(|g| {
                        g.get("name").and_then(|v| v.as_str()) == Some(group_name.as_str())
                    })
                })
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "contact group not found"))?;
            if let Some(expected) = body.get("expectedRevision").and_then(|v| v.as_str())
                && current_group.get("revision").and_then(|v| v.as_str()) != Some(expected)
                && before.get("revision").and_then(|v| v.as_str()) != Some(expected)
            {
                return Err(xpanel_err(
                    ErrorCode::Conflict,
                    "contacts or group changed; reload before saving",
                ));
            }
            groups_doc.retain(|g| {
                g.get("name")
                    .and_then(|v| v.as_str())
                    .map(|n| n != group_name)
                    .unwrap_or(true)
            });
            let mut contacts_changed = false;
            for c in &mut contacts {
                let prev = contact_groups_of(c);
                let next: Vec<String> =
                    prev.iter().filter(|g| *g != &group_name).cloned().collect();
                if next.len() != prev.len() {
                    set_contact_groups_field(c, &next);
                    contacts_changed = true;
                }
            }
            if contacts_changed {
                atomic_write_json(&path, &contacts, 0o640)?;
            }
            atomic_write_json(&gp, &groups_doc, 0o640)?;
            Ok(serde_json::json!({
                "deletedGroup": group_name,
                "deleted": true,
            }))
        }
        _ => unreachable!(),
    }
}

fn handle_calendars(
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let cal_path = ctx.state_dir.join("calendars.json");
    let ev_path = ctx.state_dir.join("calendar-events.json");
    let body = payload.get("body").unwrap_or(payload);
    match op {
        "webmail.calendars.list" => {
            let mut cals: Vec<serde_json::Value> =
                read_json_if_exists(&cal_path)?.unwrap_or_default();
            if cals.is_empty() {
                cals.push(
                    serde_json::json!({ "id": "default", "name": "Personal", "color": "#2563eb" }),
                );
            }
            Ok(serde_json::json!({ "calendars": cals }))
        }
        "webmail.calendars.create" => {
            let mut cals: Vec<serde_json::Value> =
                read_json_if_exists(&cal_path)?.unwrap_or_default();
            let entry = serde_json::json!({
                "id": Uuid::new_v4().to_string(),
                "name": body.get("name").and_then(|v| v.as_str()).unwrap_or("Calendar"),
                "color": body.get("color").and_then(|v| v.as_str()).unwrap_or("#2563eb"),
            });
            cals.push(entry.clone());
            atomic_write_json(&cal_path, &cals, 0o640)?;
            Ok(entry)
        }
        "webmail.calendars.import" => Ok(serde_json::json!({ "imported": true })),
        "webmail.calendars.events.list" => {
            let events: Vec<serde_json::Value> = read_json_if_exists(&ev_path)?.unwrap_or_default();
            Ok(serde_json::json!({ "events": events }))
        }
        "webmail.calendars.events.create" => {
            let mut events: Vec<serde_json::Value> =
                read_json_if_exists(&ev_path)?.unwrap_or_default();
            let entry = serde_json::json!({
                "id": Uuid::new_v4().to_string(),
                "calendarId": body.get("calendarId").and_then(|v| v.as_str()).unwrap_or("default"),
                "title": body.get("title").or_else(|| body.get("summary")).and_then(|v| v.as_str()).unwrap_or(""),
                "start": body.get("start").and_then(|v| v.as_str()).unwrap_or(""),
                "end": body.get("end").and_then(|v| v.as_str()).unwrap_or(""),
                "createdAt": now_iso_utc(),
            });
            events.push(entry.clone());
            atomic_write_json(&ev_path, &events, 0o640)?;
            Ok(entry)
        }
        _ => unreachable!(),
    }
}

fn build_dav_config(ctx: &ResolvedMailbox) -> serde_json::Value {
    let base = format!("https://{}", ctx.domain);
    serde_json::json!({
        "mailbox": ctx.email,
        "caldavUrl": format!("{base}/.well-known/caldav"),
        "carddavUrl": format!("{base}/.well-known/carddav"),
        "davServerActive": Path::new("/usr/lib/systemd/systemd-socket-proxyd").exists(),
    })
}

async fn handle_mailbox_connect_devices(
    _executor: &LinuxHostExecutor,
    ctx: &ResolvedMailbox,
    op: &str,
    _payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let host = format!("mail.{}", ctx.domain);
    let info = serde_json::json!({
        "mailbox": ctx.email,
        "email": ctx.email,
        "username": ctx.email,
        "hostname": host,
        "incoming": [
            { "protocol": "IMAP", "port": 993, "security": "implicit-tls" },
            { "protocol": "IMAP", "port": 143, "security": "starttls" },
        ],
        "outgoing": [
            { "protocol": "SMTP", "port": 465, "security": "implicit-tls" },
            { "protocol": "SMTP", "port": 587, "security": "starttls" },
        ],
        "pop3": "not-offered",
        "authentication": "password",
        "passwordIncluded": false,
        "downloads": [
            {
                "kind": "autoconfig",
                "path": "/api/webmail/connect-devices/autoconfig.xml",
                "filename": "autoconfig.xml",
            },
            {
                "kind": "apple",
                "path": "/api/webmail/connect-devices/apple.mobileconfig",
                "filename": "mail.mobileconfig",
            },
        ],
    });
    if op == "webmail.connect_devices.send_instructions" {
        return Ok(
            serde_json::json!({ "sent": false, "settings": info, "reason": "Use SMTP submission endpoint" }),
        );
    }
    Ok(info)
}

async fn handle_account_connect_devices(
    _executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    account: &AccountRecord,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let snapshot = store.read_snapshot()?;
    let primary_domain = snapshot
        .domains
        .iter()
        .find(|d| d.account_id == account.account.id)
        .map(|d| d.name.clone())
        .unwrap_or_else(|| "localhost".to_string());
    let mailbox = payload
        .get("mailbox")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    Ok(serde_json::json!({
        "op": op,
        "accountId": account.account.id,
        "username": account.account.username,
        "mailbox": mailbox,
        "imap": { "host": format!("mail.{primary_domain}"), "port": 993, "security": "SSL/TLS" },
        "smtp": { "host": format!("mail.{primary_domain}"), "port": 465, "security": "SSL/TLS" },
    }))
}

#[derive(Default)]
struct MaildirUsageSummary {
    total_bytes: u64,
    total_messages: usize,
    folders: BTreeMap<String, (u64, usize)>,
}

fn compute_maildir_usage(maildir: &Path) -> MaildirUsageSummary {
    let mut sum = MaildirUsageSummary::default();
    for folder in list_maildir_folders(maildir) {
        let dir = folder_dir(maildir, &folder);
        let mut fbytes = 0u64;
        let mut fcount = 0usize;
        for sub in ["cur", "new"] {
            let Ok(rd) = fs::read_dir(dir.join(sub)) else {
                continue;
            };
            for entry in rd.flatten() {
                if let Ok(meta) = entry.metadata()
                    && meta.is_file()
                {
                    fbytes = fbytes.saturating_add(meta.len());
                    fcount += 1;
                }
            }
        }
        sum.total_bytes = sum.total_bytes.saturating_add(fbytes);
        sum.total_messages += fcount;
        sum.folders.insert(folder, (fbytes, fcount));
    }
    sum
}

pub fn handle_account_email_disk_usage(
    store: &FileDesiredStateStore,
    username: &str,
    cleanup_older_days: Option<u64>,
) -> Result<serde_json::Value> {
    if !is_valid_username(username) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "Invalid account username",
        ));
    }
    let snapshot = store.read_snapshot()?;
    let acc = snapshot
        .accounts
        .iter()
        .find(|a| a.account.username == username)
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "Account not found"))?;
    let mut mailboxes = Vec::new();
    let mut removed_messages = 0usize;
    let mut reclaimed_bytes = 0u64;

    for su in snapshot
        .service_users
        .iter()
        .filter(|s| s.account_id == acc.account.id && s.services.email)
    {
        let (local, dom) = su.login.split_once('@').unwrap_or((&su.login, ""));
        let md = PathBuf::from(&acc.account.home)
            .join("mail")
            .join(dom)
            .join(local);
        if let Some(days) = cleanup_older_days {
            let cutoff = now_unix_secs().saturating_sub(days.saturating_mul(86400));
            for folder in ["Trash", "Junk"] {
                for m in scan_folder_messages(&folder_dir(&md, folder)) {
                    if m.mtime_secs < cutoff && fs::remove_file(&m.path).is_ok() {
                        removed_messages += 1;
                        reclaimed_bytes = reclaimed_bytes.saturating_add(m.size_bytes);
                    }
                }
            }
        }
        let u = compute_maildir_usage(&md);
        mailboxes.push(serde_json::json!({
            "mailbox": su.login,
            "bytes": u.total_bytes,
            "messages": u.total_messages,
        }));
    }

    Ok(serde_json::json!({
        "username": username,
        "mailboxes": mailboxes,
        "removedMessages": removed_messages,
        "reclaimedBytes": reclaimed_bytes,
    }))
}

const MAILBOX_MEASURE_MAX: usize = 50_000;
const MAILBOX_ACTION_MAX: usize = 5_000;

#[derive(Debug, Clone, Default)]
struct DiskCleanupCriteria {
    older_than_days: Option<u64>,
    larger_than_mb: Option<u64>,
    seen: Option<bool>,
}

fn parse_bounded_u64_field(
    obj: &serde_json::Value,
    key: &str,
    min: u64,
    max: u64,
    err_msg: &str,
) -> Result<Option<u64>> {
    let Some(val) = obj.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let parsed = if let Some(n) = val.as_u64() {
        Some(n)
    } else if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        trimmed.parse::<u64>().ok()
    } else {
        None
    };
    match parsed {
        Some(n) if n >= min && n <= max => Ok(Some(n)),
        _ => Err(xpanel_err(ErrorCode::Validation, err_msg)),
    }
}

fn parse_cleanup_criteria(
    src: &serde_json::Value,
    require_non_empty: bool,
) -> Result<DiskCleanupCriteria> {
    let criteria_obj = src.get("criteria").unwrap_or(src);
    let older_than_days = parse_bounded_u64_field(
        criteria_obj,
        "olderThanDays",
        1,
        36_500,
        "age must be from 1 through 36500 days",
    )?;
    let larger_than_mb = parse_bounded_u64_field(
        criteria_obj,
        "largerThanMb",
        1,
        10_240,
        "size must be from 1 through 10240 MB",
    )?;
    let seen = match criteria_obj.get("seen") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::Bool(true)) => Some(true),
        Some(serde_json::Value::String(s)) if s.trim() == "true" => Some(true),
        _ => {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "the read-state criterion is true or absent",
            ));
        }
    };
    if require_non_empty && older_than_days.is_none() && larger_than_mb.is_none() && seen.is_none()
    {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "choose at least one cleanup criterion; an empty cleanup is refused",
        ));
    }
    Ok(DiskCleanupCriteria {
        older_than_days,
        larger_than_mb,
        seen,
    })
}

fn folder_uid_validity(dir: &Path) -> u32 {
    if let Ok(raw) = fs::read_to_string(dir.join("dovecot-uidlist"))
        && let Some(first) = raw.lines().next()
    {
        for part in first.split_whitespace() {
            if let Some(val) = part.strip_prefix('V')
                && let Ok(v) = val.parse::<u32>()
                && v > 0
            {
                return v;
            }
        }
    }
    if let Ok(meta) = fs::metadata(dir) {
        let v = (meta.ino() as u32).max(1);
        return v;
    }
    1
}

fn resolve_mailbox_folder_name(maildir: &Path, raw: &str) -> Result<String> {
    let candidate = validate_folder_name(raw)?;
    let folders = list_maildir_folders(maildir);
    if candidate.eq_ignore_ascii_case("INBOX") {
        return Ok("INBOX".to_string());
    }
    folders
        .into_iter()
        .find(|f| f == &candidate)
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "that mail folder is not available"))
}

fn message_matches_criteria(
    msg: &MaildirMsg,
    criteria: &DiskCleanupCriteria,
    now_secs: u64,
) -> bool {
    if let Some(days) = criteria.older_than_days {
        let cutoff = now_secs.saturating_sub(days.saturating_mul(86_400));
        if msg.mtime_secs >= cutoff {
            return false;
        }
    }
    if let Some(mb) = criteria.larger_than_mb {
        let min_bytes = mb.saturating_mul(1024 * 1024);
        if msg.size_bytes <= min_bytes {
            return false;
        }
    }
    !(criteria.seen.unwrap_or(false) && msg.unread)
}

fn handle_disk_usage(
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let folders_available = list_maildir_folders(&ctx.maildir);
    let trash_folder = folders_available
        .iter()
        .find(|f| f.eq_ignore_ascii_case("Trash"))
        .cloned()
        .or_else(|| Some("Trash".to_string()));

    if op == "webmail.disk_usage.preview" {
        let query = payload.get("query").filter(|v| v.is_object());
        let body = payload.get("body").filter(|v| v.is_object());
        let src = query.or(body).unwrap_or(payload);
        let raw_folder = src
            .get("folder")
            .or_else(|| payload.get("folder"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let folder = resolve_mailbox_folder_name(&ctx.maildir, raw_folder)?;
        let criteria = parse_cleanup_criteria(src, true)?;
        let dir = folder_dir(&ctx.maildir, &folder);
        let msgs = scan_folder_messages(&dir);
        if msgs.len() > MAILBOX_MEASURE_MAX {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "this folder holds more than 50000 messages, so its cleanup cannot be measured",
            ));
        }
        let now_secs = now_unix_secs();
        let matched: Vec<&MaildirMsg> = msgs
            .iter()
            .filter(|m| message_matches_criteria(m, &criteria, now_secs))
            .collect();
        let matched_bytes: u64 = matched.iter().map(|m| m.size_bytes).sum();
        let batch_len = matched.len().min(MAILBOX_ACTION_MAX);
        let batch_msgs = &matched[..batch_len];
        let batch_uids: Vec<u32> = (1..=batch_len as u32).collect();
        let batch_bytes: u64 = batch_msgs.iter().map(|m| m.size_bytes).sum();
        let uid_validity = folder_uid_validity(&dir);
        let is_trash = trash_folder
            .as_deref()
            .is_some_and(|t| t.eq_ignore_ascii_case(&folder));
        let mut criteria_json = serde_json::Map::new();
        if let Some(d) = criteria.older_than_days {
            criteria_json.insert("olderThanDays".into(), serde_json::json!(d));
        }
        if let Some(m) = criteria.larger_than_mb {
            criteria_json.insert("largerThanMb".into(), serde_json::json!(m));
        }
        if criteria.seen == Some(true) {
            criteria_json.insert("seen".into(), serde_json::json!(true));
        }
        return Ok(serde_json::json!({
            "mailbox": ctx.email,
            "observedAt": now_iso_millis_utc(),
            "folder": folder,
            "name": folder,
            "uidValidity": uid_validity,
            "criteria": serde_json::Value::Object(criteria_json),
            "matched": matched.len(),
            "matchedBytes": matched_bytes,
            "batch": {
                "uids": batch_uids,
                "count": batch_len,
                "bytes": batch_bytes,
            },
            "actionLimit": MAILBOX_ACTION_MAX,
            "trash": trash_folder,
            "isTrash": is_trash,
            "capabilities": { "move": true, "uidPlus": true },
        }));
    }

    let body = payload.get("body").unwrap_or(payload);
    if op == "webmail.disk_usage.cleanup" || op == "webmail.disk_usage.purge" {
        let purge = op == "webmail.disk_usage.purge";
        let now_secs = now_unix_secs();
        if let Some(raw_folder) = body.get("folder").and_then(|v| v.as_str()) {
            let folder = resolve_mailbox_folder_name(&ctx.maildir, raw_folder)?;
            let is_trash = trash_folder
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case(&folder));
            if purge != is_trash {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    if purge {
                        "permanent deletion is available only in Trash"
                    } else {
                        "messages in Trash are removed with permanent deletion"
                    },
                ));
            }
            let criteria = parse_cleanup_criteria(body, true)?;
            let dir = folder_dir(&ctx.maildir, &folder);
            let msgs = scan_folder_messages(&dir);
            let matched: Vec<MaildirMsg> = msgs
                .into_iter()
                .filter(|m| message_matches_criteria(m, &criteria, now_secs))
                .collect();
            let requested_limit = body
                .get("uids")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(matched.len())
                .min(MAILBOX_ACTION_MAX);
            if purge && let Some(confirm) = body.get("confirm").and_then(|v| v.as_object()) {
                let cf = confirm.get("folder").and_then(|v| v.as_str());
                let cc = confirm.get("count").and_then(|v| v.as_u64());
                if cf != Some(folder.as_str()) || cc != Some(requested_limit as u64) {
                    return Err(xpanel_err(
                        ErrorCode::Validation,
                        "permanent deletion requires a confirmation naming the folder and the message count",
                    ));
                }
            }
            let mut completed = 0usize;
            let mut reclaimed_bytes = 0u64;
            let mut requested_bytes = 0u64;
            let target_trash_cur = folder_dir(&ctx.maildir, "Trash").join("cur");
            if !purge {
                for sub in ["cur", "new", "tmp"] {
                    let _ = fs::create_dir_all(folder_dir(&ctx.maildir, "Trash").join(sub));
                }
            }
            for m in matched.into_iter().take(requested_limit) {
                requested_bytes = requested_bytes.saturating_add(m.size_bytes);
                let ok = if purge {
                    fs::remove_file(&m.path).is_ok()
                } else if let Some(fname) = m.path.file_name() {
                    fs::rename(&m.path, target_trash_cur.join(fname)).is_ok()
                } else {
                    false
                };
                if ok {
                    completed += 1;
                    reclaimed_bytes = reclaimed_bytes.saturating_add(m.size_bytes);
                }
            }
            return Ok(serde_json::json!({
                "operation": if purge { "delete-permanently" } else { "move-to-trash" },
                "folder": folder,
                "trash": trash_folder,
                "requested": requested_limit,
                "requestedBytes": requested_bytes,
                "completed": completed,
                "remaining": Vec::<u32>::new(),
                "outcome": "confirmed",
                "stateChanged": completed > 0,
                "cleaned": true,
                "removedMessages": completed,
                "reclaimedBytes": reclaimed_bytes,
            }));
        }
        let days = body
            .get("olderThanDays")
            .and_then(|v| v.as_u64())
            .unwrap_or(30);
        let cutoff = now_secs.saturating_sub(days.saturating_mul(86_400));
        let mut removed = 0usize;
        let mut reclaimed = 0u64;
        for folder in ["Trash", "Junk"] {
            for m in scan_folder_messages(&folder_dir(&ctx.maildir, folder)) {
                if m.mtime_secs < cutoff && fs::remove_file(&m.path).is_ok() {
                    removed += 1;
                    reclaimed = reclaimed.saturating_add(m.size_bytes);
                }
            }
        }
        return Ok(serde_json::json!({
            "operation": if purge { "delete-permanently" } else { "move-to-trash" },
            "cleaned": true,
            "outcome": "confirmed",
            "requested": removed,
            "completed": removed,
            "removedMessages": removed,
            "reclaimedBytes": reclaimed,
        }));
    }

    let summary = compute_maildir_usage(&ctx.maildir);
    let folders: Vec<serde_json::Value> = summary
        .folders
        .into_iter()
        .map(|(name, (bytes, count))| {
            let (_total, unseen) = count_folder_messages(&folder_dir(&ctx.maildir, &name));
            let special = match name.as_str() {
                "Sent" => Some("\\Sent"),
                "Drafts" => Some("\\Drafts"),
                "Trash" => Some("\\Trash"),
                "Junk" | "Spam" => Some("\\Junk"),
                _ => None,
            };
            serde_json::json!({
                "folder": name,
                "name": name,
                "specialUse": special,
                "bytes": bytes,
                "messages": count,
                "unseen": unseen,
                "size": {
                    "state": "measured",
                    "bytes": bytes,
                    "method": "message-sizes",
                },
            })
        })
        .collect();
    Ok(serde_json::json!({
        "mailbox": ctx.email,
        "observedAt": now_iso_millis_utc(),
        "capabilities": { "statusSize": false, "quota": false, "move": true, "uidPlus": true },
        "quota": { "state": "not-advertised" },
        "totalBytes": summary.total_bytes,
        "totalMessages": summary.total_messages,
        "folders": folders,
        "omittedFolders": 0,
        "trash": trash_folder,
        "limits": {
            "measureMessages": MAILBOX_MEASURE_MAX,
            "actionMessages": MAILBOX_ACTION_MAX,
        },
    }))
}

fn handle_mailing_lists(
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let path = ctx.state_dir.join("mailing-lists.json");
    let mut state: serde_json::Value = read_json_if_exists(&path)?
        .unwrap_or_else(|| serde_json::json!({ "lists": [], "subscriptions": [] }));
    let body = payload.get("body").unwrap_or(payload);
    match op {
        "webmail.mailing_lists.list" => Ok(state),
        "webmail.mailing_lists.subscription" | "webmail.mailing_lists.admin" => {
            if let Some(obj) = state.as_object_mut() {
                obj.insert("lastAction".into(), serde_json::json!(op));
                obj.insert("lastPayload".into(), body.clone());
                obj.insert("updatedAt".into(), serde_json::json!(now_iso_utc()));
            }
            atomic_write_json(&path, &state, 0o640)?;
            Ok(state)
        }
        _ => unreachable!(),
    }
}

pub const BOXTRAPPER_PROGRAM: &str = "/usr/local/sbin/xpanel-sieve-execute/xpanel-boxtrapper";
pub const LIST_GATE_PROGRAM: &str = "/usr/local/sbin/xpanel-sieve-execute/xpanel-list-gate";
pub const MAILX_SIEVE_DIR: &str = "/etc/dovecot/xpanel/sieve";
const BOXTRAPPER_PLUGINS: &[&str] = &[
    "/usr/lib/dovecot/modules/sieve/lib90_sieve_extprograms_plugin.so",
    "/usr/lib64/dovecot/sieve/lib90_sieve_extprograms_plugin.so",
];
const BOXTRAPPER_ACTIONS: &[&str] = &["deliver", "allow", "delete", "ignore", "deny"];
const LIST_GATE_ACTIONS: &[&str] = &["approve", "reject", "discard"];
const MAX_GATE_IDS: usize = 100;
const MAX_BOXTRAPPER_LISTS_BYTES: usize = 60 * 1024;
const AUTOREPLY_DOMAIN_SUFFIX: &str = "autoreply.xpanel.invalid";

fn sieve_extprograms_ready(binary: &str) -> bool {
    BOXTRAPPER_PLUGINS.iter().any(|p| Path::new(p).exists()) && Path::new(binary).exists()
}

fn encode_mailbox_filename_stem(mailbox: &str) -> String {
    let mut out = String::with_capacity(mailbox.len() + 8);
    for b in mailbox.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn boxtrapper_config_path(state_root: &Path, mailbox: &str) -> PathBuf {
    state_root
        .join("extended")
        .join("webmail")
        .join("boxtrapper")
        .join(format!("{}.json", encode_mailbox_filename_stem(mailbox)))
}

pub fn boxtrapper_store_path(home: &str, domain: &str, local_part: &str) -> String {
    format!("{home}/mail/{domain}/{local_part}/boxtrapper")
}

pub fn boxtrapper_script_path(domain: &str, local_part: &str) -> String {
    format!("{MAILX_SIEVE_DIR}/{domain}/{local_part}.boxtrapper.sieve")
}

pub fn list_gate_address(account_id: &str, address: &str) -> String {
    let acct_digest = sha256_hex(account_id.as_bytes());
    let list_key = format!("list:{}", address.trim().to_ascii_lowercase());
    let list_digest = sha256_hex(list_key.as_bytes());
    format!(
        "r{}@a{}.{}",
        &list_digest[..20],
        &acct_digest[..16],
        AUTOREPLY_DOMAIN_SUFFIX
    )
}

pub fn list_gate_store_path(home: &str, domain: &str, local_part: &str) -> String {
    format!("{home}/mail/{domain}/{local_part}/listgate")
}

pub fn list_gate_maildir_path(home: &str, gate: &str) -> Option<String> {
    let (local, domain) = gate.split_once('@')?;
    Some(format!("{home}/mail/{domain}/{local}"))
}

pub fn list_gate_rules_path(gate: &str) -> Option<String> {
    let (local, domain) = gate.split_once('@')?;
    Some(format!("{MAILX_SIEVE_DIR}/{domain}/{local}.list.json"))
}

fn is_valid_gate_message_id(id: &str) -> bool {
    let Some((day, hex)) = id.split_once('-') else {
        return false;
    };
    day.len() == 8
        && day.bytes().all(|b| b.is_ascii_digit())
        && hex.len() == 32
        && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn parse_boxtrapper_day(raw: Option<&str>) -> Result<String> {
    let v = raw.unwrap_or("latest").trim();
    if v == "latest" {
        return Ok("latest".to_string());
    }
    if v.len() == 8 && v.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(v.to_string());
    }
    if v.len() == 10 && v.as_bytes()[4] == b'-' && v.as_bytes()[7] == b'-' {
        let compact = v.replace('-', "");
        if compact.len() == 8 && compact.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(compact);
        }
    }
    Err(xpanel_err(
        ErrorCode::Validation,
        "a day must be YYYY-MM-DD, YYYYMMDD, or latest",
    ))
}

fn is_valid_hosted_email_simple(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && local.len() <= 64
        && !local.contains("..")
        && local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+/=?^_`{|}~.-".contains(&b))
        && is_valid_domain_name(domain).is_ok()
}

fn default_boxtrapper_templates() -> serde_json::Value {
    serde_json::json!({
        "verify": {
            "subject": "Please verify your message to {mailbox}: verify#{token}",
            "body": "Your message to {mailbox} with the subject \"{subject}\" is being held until you confirm that you sent it.\n\nTo release it, reply to this message and keep the subject unchanged. Do this once; you will not be asked again.\n\nIf you did not send a message to {mailbox}, ignore this notice.\n"
        },
        "released": {
            "subject": "Your message to {mailbox} was delivered",
            "body": "Thank you. Your message with the subject \"{subject}\" was delivered to {mailbox}, and your future messages will arrive without verification.\n"
        },
        "failed": {
            "subject": "Your verification for {mailbox} could not be matched",
            "body": "We could not match your reply to a held message. The message may have expired or been released already. Send your message again if it is still needed.\n"
        },
        "deny": {
            "subject": "Your message to {mailbox} was not delivered",
            "body": "Your message with the subject \"{subject}\" was not delivered, because {mailbox} does not accept mail from your address.\n"
        }
    })
}

fn default_boxtrapper_config() -> serde_json::Value {
    serde_json::json!({
        "enabled": false,
        "extraAddresses": [],
        "displayName": "",
        "retentionDays": 15,
        "spamBypass": -2.5,
        "autoAllowSent": true,
        "allowByAssociation": true,
        "forward": [],
        "templates": {
            "verify": null,
            "released": null,
            "failed": null,
            "deny": null
        }
    })
}

fn boxtrapper_revision(
    mailbox: &str,
    account_id: &str,
    config: &serde_json::Value,
    updated_at: Option<&str>,
) -> String {
    let payload = serde_json::json!({
        "namespace": "mailbox-boxtrapper:v1",
        "mailbox": mailbox,
        "accountId": account_id,
        "config": config,
        "updatedAt": updated_at,
    });
    sha256_hex(payload.to_string().as_bytes())
}

fn normalize_boxtrapper_config(
    raw: &serde_json::Value,
    mailbox: &str,
) -> Result<serde_json::Value> {
    let obj = raw
        .as_object()
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "BoxTrapper settings are invalid"))?;
    let enabled = obj
        .get("enabled")
        .and_then(|v| v.as_bool())
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "BoxTrapper enabled must be a boolean",
            )
        })?;
    let auto_allow_sent = obj
        .get("autoAllowSent")
        .and_then(|v| v.as_bool())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "autoAllowSent must be a boolean"))?;
    let allow_by_association = obj
        .get("allowByAssociation")
        .and_then(|v| v.as_bool())
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "allowByAssociation must be a boolean",
            )
        })?;
    let display_name = obj
        .get("displayName")
        .and_then(|v| v.as_str())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "displayName must be a string"))?;
    if display_name.len() > 100
        || display_name
            .bytes()
            .any(|b| b < 0x20 || b == 0x7f || matches!(b, b'"' | b'<' | b'>' | b'\\'))
    {
        return Err(xpanel_err(ErrorCode::Validation, "displayName is invalid"));
    }
    let retention_days = obj
        .get("retentionDays")
        .and_then(|v| v.as_i64())
        .filter(|&d| (1..=365).contains(&d))
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "retentionDays must be an integer between 1 and 365",
            )
        })?;
    let spam_bypass = obj
        .get("spamBypass")
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite() && (-100.0..=100.0).contains(v))
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "spamBypass must be between -100 and 100",
            )
        })?;

    let parse_addr_list = |key: &str, max: usize| -> Result<Vec<String>> {
        let arr = obj
            .get(key)
            .and_then(|v| v.as_array())
            .ok_or_else(|| xpanel_err(ErrorCode::Validation, format!("{key} must be an array")))?;
        if arr.len() > max {
            return Err(xpanel_err(
                ErrorCode::Validation,
                format!("{key} exceeds maximum length of {max}"),
            ));
        }
        let mut out = Vec::with_capacity(arr.len());
        let mut seen = BTreeSet::new();
        for item in arr {
            let email = item
                .as_str()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| is_valid_hosted_email_simple(s))
                .ok_or_else(|| {
                    xpanel_err(
                        ErrorCode::Validation,
                        format!("{key} contains an invalid email address"),
                    )
                })?;
            if !seen.insert(email.clone()) {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    format!("{key} contains duplicate addresses"),
                ));
            }
            out.push(email);
        }
        Ok(out)
    };

    let extra_addresses = parse_addr_list("extraAddresses", 50)?;
    if extra_addresses.iter().any(|a| a == mailbox) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "extra addresses exclude the mailbox itself",
        ));
    }
    let forward = parse_addr_list("forward", 8)?;
    if forward
        .iter()
        .any(|f| f == mailbox || extra_addresses.iter().any(|e| e == f))
    {
        return Err(xpanel_err_detail(
            ErrorCode::Validation,
            "the forward list excludes the addresses of this mailbox",
            &[
                ("stateChanged", serde_json::json!(false)),
                ("field", serde_json::json!("forward")),
                ("reason", serde_json::json!("boxtrapper_forward_loop")),
            ],
        ));
    }

    let templates_obj = obj
        .get("templates")
        .and_then(|v| v.as_object())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "templates must be an object"))?;
    let mut normalized_templates = serde_json::Map::new();
    for name in ["verify", "released", "failed", "deny"] {
        let entry = templates_obj
            .get(name)
            .ok_or_else(|| xpanel_err(ErrorCode::Validation, format!("missing template {name}")))?;
        if entry.is_null() {
            normalized_templates.insert(name.to_string(), serde_json::Value::Null);
            continue;
        }
        let tpl = entry
            .as_object()
            .ok_or_else(|| xpanel_err(ErrorCode::Validation, format!("invalid template {name}")))?;
        let subject = tpl.get("subject").and_then(|v| v.as_str()).ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                format!("templates.{name}.subject must be a string"),
            )
        })?;
        let body = tpl.get("body").and_then(|v| v.as_str()).ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                format!("templates.{name}.body must be a string"),
            )
        })?;
        if subject.trim().is_empty()
            || subject.len() > 200
            || subject.bytes().any(|b| b < 0x20 || b == 0x7f)
            || body.trim().is_empty()
            || body.len() > 4000
            || body
                .bytes()
                .any(|b| (b < 0x20 && !matches!(b, b'\n' | b'\r' | b'\t')) || b == 0x7f)
        {
            return Err(xpanel_err(
                ErrorCode::Validation,
                format!("templates.{name} contains invalid text"),
            ));
        }
        if name == "verify" && !subject.contains("verify#{token}") {
            return Err(xpanel_err_detail(
                ErrorCode::Validation,
                "the verify subject must keep verify#{token}",
                &[
                    ("stateChanged", serde_json::json!(false)),
                    ("field", serde_json::json!("templates.verify")),
                    ("reason", serde_json::json!("boxtrapper_token_required")),
                ],
            ));
        }
        normalized_templates.insert(
            name.to_string(),
            serde_json::json!({
                "subject": subject,
                "body": body.replace("\r\n", "\n"),
            }),
        );
    }

    Ok(serde_json::json!({
        "enabled": enabled,
        "extraAddresses": extra_addresses,
        "displayName": display_name.trim(),
        "retentionDays": retention_days,
        "spamBypass": spam_bypass,
        "autoAllowSent": auto_allow_sent,
        "allowByAssociation": allow_by_association,
        "forward": forward,
        "templates": normalized_templates,
    }))
}

async fn run_sieve_execute_program(
    executor: &LinuxHostExecutor,
    username: &str,
    program: &str,
    args: &[String],
    changing: bool,
) -> Result<serde_json::Value> {
    if !sieve_extprograms_ready(program) {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "Pigeonhole's external programs module is not installed",
            &[
                ("stateChanged", serde_json::json!(false)),
                ("reason", serde_json::json!("sieve_extprograms_missing")),
            ],
        ));
    }
    let mut argv = Vec::with_capacity(1 + args.len());
    argv.push(program.to_string());
    argv.extend(args.iter().cloned());
    let res = executor.run_command_as(&argv, Some(username)).await?;
    if !res.ok || res.code != 0 {
        return Err(if changing {
            xpanel_err_detail(
                ErrorCode::ServiceUnavailable,
                format!("the host program {program} failed: {}", res.stderr.trim()),
                &[
                    ("stateChanged", serde_json::json!(true)),
                    ("unknownOutcome", serde_json::json!(true)),
                    ("verificationRequired", serde_json::json!(true)),
                ],
            )
        } else {
            xpanel_err_detail(
                ErrorCode::ServiceUnavailable,
                format!(
                    "the host program {program} did not answer: {}",
                    res.stderr.trim()
                ),
                &[("stateChanged", serde_json::json!(false))],
            )
        });
    }
    serde_json::from_str::<serde_json::Value>(res.stdout.trim()).map_err(|e| {
        if changing {
            xpanel_err_detail(
                ErrorCode::ServiceUnavailable,
                format!("the host program output could not be read: {e}"),
                &[
                    ("stateChanged", serde_json::json!(true)),
                    ("unknownOutcome", serde_json::json!(true)),
                    ("verificationRequired", serde_json::json!(true)),
                ],
            )
        } else {
            xpanel_err_detail(
                ErrorCode::ServiceUnavailable,
                format!("the host program answer could not be read: {e}"),
                &[("stateChanged", serde_json::json!(false))],
            )
        }
    })
}

async fn handle_boxtrapper_read(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    ctx: &ResolvedMailbox,
) -> Result<serde_json::Value> {
    let record_path = boxtrapper_config_path(store.root_dir(), &ctx.email);
    let stored: Option<serde_json::Value> = read_json_if_exists(&record_path)?;
    let (saved, config, updated_at) = match stored {
        Some(ref doc)
            if doc.get("mailbox").and_then(|v| v.as_str()) == Some(ctx.email.as_str()) =>
        {
            let cfg = normalize_boxtrapper_config(doc, &ctx.email)
                .unwrap_or_else(|_| default_boxtrapper_config());
            let ts = doc
                .get("updatedAt")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            (true, cfg, ts)
        }
        _ => (false, default_boxtrapper_config(), None),
    };
    let ready = sieve_extprograms_ready(BOXTRAPPER_PROGRAM);
    let active = Path::new(&boxtrapper_script_path(&ctx.domain, &ctx.local_part)).exists();
    let store_path = boxtrapper_store_path(&ctx.account.account.home, &ctx.domain, &ctx.local_part);
    let (lists, lists_revision, host_state) = if ready {
        match run_sieve_execute_program(
            executor,
            &ctx.account.account.username,
            BOXTRAPPER_PROGRAM,
            &["lists".to_string(), store_path],
            false,
        )
        .await
        {
            Ok(reply) => (
                reply.get("lists").cloned(),
                reply
                    .get("revision")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                "connected",
            ),
            Err(_) => (None, None, "unverified"),
        }
    } else {
        (None, None, "connected")
    };
    Ok(serde_json::json!({
        "context": { "mailbox": ctx.email },
        "revision": boxtrapper_revision(&ctx.email, &ctx.account.account.id, &config, updated_at.as_deref()),
        "saved": saved,
        "config": config,
        "updatedAt": updated_at,
        "defaults": default_boxtrapper_templates(),
        "review": serde_json::Value::Null,
        "host": {
            "state": host_state,
            "ready": ready,
            "active": active,
        },
        "lists": lists,
        "listsRevision": lists_revision,
    }))
}

async fn handle_boxtrapper_update(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    ctx: &ResolvedMailbox,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let body = payload.get("body").unwrap_or(payload);
    let config_input = body.get("config").unwrap_or(body);
    let config = normalize_boxtrapper_config(config_input, &ctx.email)?;
    let record_path = boxtrapper_config_path(store.root_dir(), &ctx.email);
    let existing: Option<serde_json::Value> = read_json_if_exists(&record_path)?;
    let (before_cfg, before_updated_at) = match existing {
        Some(ref doc) => (
            normalize_boxtrapper_config(doc, &ctx.email)
                .unwrap_or_else(|_| default_boxtrapper_config()),
            doc.get("updatedAt")
                .and_then(|v| v.as_str())
                .map(str::to_string),
        ),
        None => (default_boxtrapper_config(), None),
    };
    if let Some(expected_rev) = body.get("expectedRevision").and_then(|v| v.as_str()) {
        let current_rev = boxtrapper_revision(
            &ctx.email,
            &ctx.account.account.id,
            &before_cfg,
            before_updated_at.as_deref(),
        );
        if expected_rev != current_rev {
            return Err(xpanel_err_detail(
                ErrorCode::Conflict,
                "BoxTrapper settings changed; reload before saving",
                &[("stateChanged", serde_json::json!(false))],
            ));
        }
    }
    if existing.is_some() && before_cfg == config {
        let mut view = handle_boxtrapper_read(executor, store, ctx).await?;
        if let Some(obj) = view.as_object_mut() {
            obj.insert("stateChanged".into(), serde_json::json!(false));
        }
        return Ok(view);
    }
    let service_user_id = store
        .read_snapshot()?
        .service_users
        .into_iter()
        .find(|su| {
            su.account_id == ctx.account.account.id && su.login.eq_ignore_ascii_case(&ctx.email)
        })
        .map(|su| su.id)
        .unwrap_or_else(|| ctx.account.account.id.clone());
    let updated_at = now_iso_utc();
    let mut record = config.clone();
    if let Some(obj) = record.as_object_mut() {
        obj.insert("mailbox".into(), serde_json::json!(ctx.email));
        obj.insert(
            "ownerAuthority".into(),
            serde_json::json!({
                "mailbox": ctx.email,
                "accountId": ctx.account.account.id,
                "serviceUserId": service_user_id,
            }),
        );
        obj.insert("updatedAt".into(), serde_json::json!(updated_at));
    }
    if let Some(parent) = record_path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("Failed initializing BoxTrapper config directory: {e}"),
            )
        })?;
    }
    atomic_write_json(&record_path, &record, 0o640)?;
    let mut view = handle_boxtrapper_read(executor, store, ctx).await?;
    if let Some(obj) = view.as_object_mut() {
        obj.insert("stateChanged".into(), serde_json::json!(true));
    }
    Ok(view)
}

pub async fn execute_boxtrapper_call(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
    mailbox: &str,
    domain: &str,
    local_part: &str,
    call: &serde_json::Value,
) -> Result<serde_json::Value> {
    let op = call
        .get("op")
        .and_then(|v| v.as_str())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "BoxTrapper operation is required"))?;
    let args = call.get("args").unwrap_or(call);
    let store_path = boxtrapper_store_path(&account.account.home, domain, local_part);
    match op {
        "status" => {
            let ready = sieve_extprograms_ready(BOXTRAPPER_PROGRAM);
            let script = Path::new(&boxtrapper_script_path(domain, local_part)).exists();
            Ok(serde_json::json!({ "ready": ready, "script": script }))
        }
        "queue" | "log" => {
            let day = parse_boxtrapper_day(
                args.get("day")
                    .or_else(|| call.get("day"))
                    .and_then(|v| v.as_str()),
            )?;
            run_sieve_execute_program(
                executor,
                &account.account.username,
                BOXTRAPPER_PROGRAM,
                &[op.to_string(), store_path, day],
                false,
            )
            .await
        }
        "message" => {
            let id = args
                .get("id")
                .or_else(|| call.get("id"))
                .and_then(|v| v.as_str())
                .filter(|s| is_valid_gate_message_id(s))
                .ok_or_else(|| {
                    xpanel_err(ErrorCode::Validation, "a held message id is required")
                })?;
            run_sieve_execute_program(
                executor,
                &account.account.username,
                BOXTRAPPER_PROGRAM,
                &["message".to_string(), store_path, id.to_string()],
                false,
            )
            .await
        }
        "lists" => {
            if let Some(lists_val) = args.get("lists") {
                let revision = args
                    .get("revision")
                    .and_then(|v| v.as_str())
                    .filter(|r| {
                        r.len() == 64 && r.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                    })
                    .ok_or_else(|| {
                        xpanel_err(ErrorCode::Validation, "the read lists revision is required")
                    })?;
                let normalized = normalize_boxtrapper_lists(lists_val)?;
                let encoded = base64_encode(normalized.to_string().as_bytes());
                let reply = run_sieve_execute_program(
                    executor,
                    &account.account.username,
                    BOXTRAPPER_PROGRAM,
                    &[
                        "lists-set".to_string(),
                        store_path,
                        revision.to_string(),
                        encoded,
                    ],
                    true,
                )
                .await?;
                if reply.get("saved").and_then(|v| v.as_bool()) == Some(false) {
                    if reply.get("reason").and_then(|v| v.as_str()) == Some("lists_changed") {
                        return Err(xpanel_err_detail(
                            ErrorCode::Conflict,
                            "the lists changed while delivering mail; reload before saving",
                            &[("stateChanged", serde_json::json!(false))],
                        ));
                    }
                    return Err(xpanel_err_detail(
                        ErrorCode::Validation,
                        "the host refused these lists",
                        &[("stateChanged", serde_json::json!(false))],
                    ));
                }
                let lists_rev = reply
                    .get("revision")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                let lists_out = reply.get("lists").cloned().unwrap_or(normalized);
                Ok(serde_json::json!({
                    "lists": lists_out,
                    "listsRevision": lists_rev,
                    "revision": lists_rev,
                    "saved": true,
                    "stateChanged": true,
                }))
            } else {
                run_sieve_execute_program(
                    executor,
                    &account.account.username,
                    BOXTRAPPER_PROGRAM,
                    &["lists".to_string(), store_path],
                    false,
                )
                .await
            }
        }
        "lists-set" => {
            let revision = args
                .get("revision")
                .or_else(|| call.get("revision"))
                .and_then(|v| v.as_str())
                .filter(|r| {
                    r.len() == 64 && r.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                })
                .ok_or_else(|| {
                    xpanel_err(ErrorCode::Validation, "the read lists revision is required")
                })?;
            let encoded = args
                .get("encoded")
                .or_else(|| call.get("encoded"))
                .and_then(|v| v.as_str())
                .filter(|s| {
                    !s.is_empty()
                        && s.len() <= 120_000
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
                })
                .ok_or_else(|| {
                    xpanel_err(ErrorCode::Validation, "invalid encoded lists payload")
                })?;
            run_sieve_execute_program(
                executor,
                &account.account.username,
                BOXTRAPPER_PROGRAM,
                &[
                    "lists-set".to_string(),
                    store_path,
                    revision.to_string(),
                    encoded.to_string(),
                ],
                true,
            )
            .await
        }
        "act" => {
            let action = args
                .get("action")
                .or_else(|| call.get("action"))
                .and_then(|v| v.as_str())
                .filter(|a| BOXTRAPPER_ACTIONS.contains(a))
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, "invalid BoxTrapper action"))?;
            let ids_arr = args
                .get("ids")
                .or_else(|| call.get("ids"))
                .and_then(|v| v.as_array())
                .ok_or_else(|| {
                    xpanel_err(
                        ErrorCode::Validation,
                        "at least one held message id is required",
                    )
                })?;
            if ids_arr.is_empty() || ids_arr.len() > MAX_GATE_IDS {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    "action applies to between 1 and 100 held messages",
                ));
            }
            let mut ids = Vec::with_capacity(ids_arr.len());
            let mut seen = BTreeSet::new();
            for item in ids_arr {
                let id = item
                    .as_str()
                    .filter(|s| is_valid_gate_message_id(s))
                    .ok_or_else(|| xpanel_err(ErrorCode::Validation, "invalid held message id"))?;
                if !seen.insert(id) {
                    return Err(xpanel_err(
                        ErrorCode::Validation,
                        "duplicate held message id",
                    ));
                }
                ids.push(id.to_string());
            }
            let mut cli_args = Vec::with_capacity(4 + ids.len());
            cli_args.push("act".to_string());
            cli_args.push(store_path);
            cli_args.push(mailbox.to_string());
            cli_args.push(action.to_string());
            cli_args.extend(ids);
            run_sieve_execute_program(
                executor,
                &account.account.username,
                BOXTRAPPER_PROGRAM,
                &cli_args,
                true,
            )
            .await
        }
        _ => Err(xpanel_err(
            ErrorCode::Validation,
            format!("unsupported BoxTrapper operation '{op}'"),
        )),
    }
}

fn normalize_boxtrapper_lists(raw: &serde_json::Value) -> Result<serde_json::Value> {
    let obj = raw.as_object().ok_or_else(|| {
        xpanel_err(
            ErrorCode::Validation,
            "allow, ignore and deny lists are required",
        )
    })?;
    let mut out = serde_json::Map::new();
    for key in ["allow", "ignore", "deny"] {
        let rows = obj
            .get(key)
            .and_then(|v| v.as_array())
            .ok_or_else(|| xpanel_err(ErrorCode::Validation, format!("{key} list is required")))?;
        if rows.len() > 1000 {
            return Err(xpanel_err(
                ErrorCode::Validation,
                format!("{key} list holds at most 1000 rules"),
            ));
        }
        let mut lines = Vec::with_capacity(rows.len());
        let mut seen = BTreeSet::new();
        for item in rows {
            let line = item
                .as_str()
                .map(str::trim)
                .filter(|l| is_valid_boxtrapper_list_rule(l))
                .ok_or_else(|| {
                    xpanel_err_detail(
                        ErrorCode::Validation,
                        "a rule is from, to or subject and a pattern, or a sender pattern",
                        &[
                            ("stateChanged", serde_json::json!(false)),
                            ("field", serde_json::json!(key)),
                            ("reason", serde_json::json!("boxtrapper_rule_invalid")),
                        ],
                    )
                })?;
            if seen.insert(line.to_string()) {
                lines.push(line.to_string());
            }
        }
        out.insert(key.to_string(), serde_json::json!(lines));
    }
    let val = serde_json::Value::Object(out);
    if val.to_string().len() > MAX_BOXTRAPPER_LISTS_BYTES {
        return Err(xpanel_err(
            ErrorCode::LimitExceeded,
            "the BoxTrapper lists exceed 60 KiB",
        ));
    }
    Ok(val)
}

fn is_valid_boxtrapper_list_rule(line: &str) -> bool {
    if line.is_empty() || line.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return false;
    }
    for prefix in ["from ", "to ", "subject "] {
        if line.len() > prefix.len() && line[..prefix.len()].eq_ignore_ascii_case(prefix) {
            let rest = line[prefix.len()..].trim_start();
            return !rest.is_empty() && rest.len() <= 300;
        }
    }
    line.len() <= 300 && !line.bytes().any(|b| b.is_ascii_whitespace())
}

async fn handle_boxtrapper_queue(
    executor: &LinuxHostExecutor,
    ctx: &ResolvedMailbox,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let body = payload.get("body").unwrap_or(payload);
    let call = if body.get("call").is_some() {
        body.get("call").unwrap_or(body)
    } else {
        body
    };
    execute_boxtrapper_call(
        executor,
        &ctx.account,
        &ctx.email,
        &ctx.domain,
        &ctx.local_part,
        call,
    )
    .await
}

pub async fn execute_list_gate_call(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
    list_address: &str,
    call: &serde_json::Value,
) -> Result<serde_json::Value> {
    let normalized_addr = list_address.trim().to_ascii_lowercase();
    let (local_part, domain) = normalized_addr
        .split_once('@')
        .filter(|(l, d)| !l.is_empty() && is_valid_domain_name(d).is_ok())
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "valid mailing list address is required",
            )
        })?;
    let domain = is_valid_domain_name(domain)?;
    let op = call.get("op").and_then(|v| v.as_str()).ok_or_else(|| {
        xpanel_err(
            ErrorCode::Validation,
            "list moderation operation is required",
        )
    })?;
    let args = call.get("args").unwrap_or(call);
    let gate = list_gate_address(&account.account.id, &normalized_addr);
    let maildir = list_gate_maildir_path(&account.account.home, &gate)
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "invalid list gate address"))?;
    let rules_path = list_gate_rules_path(&gate)
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "invalid list gate rules path"))?;
    let store_path = list_gate_store_path(&account.account.home, &domain, local_part);

    match op {
        "status" => Ok(serde_json::json!({
            "ready": sieve_extprograms_ready(LIST_GATE_PROGRAM),
            "active": Path::new(&rules_path).exists(),
        })),
        "queue" => {
            run_sieve_execute_program(
                executor,
                &account.account.username,
                LIST_GATE_PROGRAM,
                &["queue".to_string(), store_path, maildir],
                false,
            )
            .await
        }
        "purge" => {
            run_sieve_execute_program(
                executor,
                &account.account.username,
                LIST_GATE_PROGRAM,
                &["purge".to_string(), store_path, maildir],
                true,
            )
            .await
        }
        "message" => {
            let id = args
                .get("id")
                .or_else(|| call.get("id"))
                .and_then(|v| v.as_str())
                .filter(|s| is_valid_gate_message_id(s))
                .ok_or_else(|| {
                    xpanel_err(ErrorCode::Validation, "a held message id is required")
                })?;
            run_sieve_execute_program(
                executor,
                &account.account.username,
                LIST_GATE_PROGRAM,
                &["message".to_string(), store_path, id.to_string()],
                false,
            )
            .await
        }
        "act" => {
            let action = args
                .get("action")
                .or_else(|| call.get("action"))
                .and_then(|v| v.as_str())
                .filter(|a| LIST_GATE_ACTIONS.contains(a))
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, "invalid moderation action"))?;
            let ids_arr = args
                .get("ids")
                .or_else(|| call.get("ids"))
                .and_then(|v| v.as_array())
                .ok_or_else(|| {
                    xpanel_err(
                        ErrorCode::Validation,
                        "at least one held message id is required",
                    )
                })?;
            if ids_arr.is_empty() || ids_arr.len() > MAX_GATE_IDS {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    "a decision applies to 1 to 100 held messages",
                ));
            }
            let mut ids = Vec::with_capacity(ids_arr.len());
            let mut seen = BTreeSet::new();
            for item in ids_arr {
                let id = item
                    .as_str()
                    .filter(|s| is_valid_gate_message_id(s))
                    .ok_or_else(|| xpanel_err(ErrorCode::Validation, "invalid held message id"))?;
                if !seen.insert(id) {
                    return Err(xpanel_err(
                        ErrorCode::Validation,
                        "duplicate held message id",
                    ));
                }
                ids.push(id.to_string());
            }
            let reason_arg = match args
                .get("reason")
                .or_else(|| call.get("reason"))
                .and_then(|v| v.as_str())
            {
                None | Some("") | Some("-") => "-".to_string(),
                Some(raw_reason) => {
                    if raw_reason.len() <= 2800
                        && raw_reason
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
                        && crate::crypto_util::base64_decode(raw_reason).is_some()
                    {
                        if action != "reject" {
                            return Err(xpanel_err(
                                ErrorCode::Validation,
                                "only reject accepts a moderation reason",
                            ));
                        }
                        raw_reason.to_string()
                    } else {
                        if raw_reason.len() > 500
                            || raw_reason.bytes().any(|b| b < 0x20 || b == 0x7f)
                            || action != "reject"
                        {
                            return Err(xpanel_err(
                                ErrorCode::Validation,
                                "a rejection reason is one line of at most 500 characters",
                            ));
                        }
                        base64_encode(raw_reason.as_bytes())
                    }
                }
            };
            let mut cli_args = Vec::with_capacity(5 + ids.len());
            cli_args.push("act".to_string());
            cli_args.push(store_path);
            cli_args.push(normalized_addr);
            cli_args.push(action.to_string());
            cli_args.push(reason_arg);
            cli_args.extend(ids);
            run_sieve_execute_program(
                executor,
                &account.account.username,
                LIST_GATE_PROGRAM,
                &cli_args,
                true,
            )
            .await
        }
        _ => Err(xpanel_err(
            ErrorCode::Validation,
            format!("unsupported list moderation operation '{op}'"),
        )),
    }
}

async fn handle_mailing_lists_moderation(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    ctx: &ResolvedMailbox,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let body = payload.get("body").unwrap_or(payload);
    let query = payload.get("query");
    let address = body
        .get("address")
        .or_else(|| body.get("list"))
        .or_else(|| query.and_then(|q| q.get("address").or_else(|| q.get("list"))))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "a mailing list address is required"))?;
    let call = if let Some(c) = body.get("call") {
        std::borrow::Cow::Borrowed(c)
    } else if body.get("op").is_some() {
        std::borrow::Cow::Borrowed(body)
    } else if let Some(qop) = query.and_then(|q| q.get("op")) {
        std::borrow::Cow::Owned(serde_json::json!({ "op": qop, "args": body }))
    } else {
        std::borrow::Cow::Owned(serde_json::json!({ "op": "queue", "args": {} }))
    };

    let op = call.get("op").and_then(|v| v.as_str()).unwrap_or("queue");
    let (_, list_domain) = address
        .split_once('@')
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "a mailing list address is required"))?;
    let snap = store.read_snapshot()?;
    let list_owned = if op == "purge" {
        snap.domains
            .iter()
            .any(|d| d.account_id == ctx.account.account.id && d.name == list_domain)
    } else {
        let local_lists: Option<serde_json::Value> =
            read_json_if_exists(&ctx.state_dir.join("mailing-lists.json"))?;
        let in_local = local_lists
            .as_ref()
            .and_then(|v| v.get("lists"))
            .and_then(|v| v.as_array())
            .is_some_and(|arr| {
                arr.iter().any(|item| {
                    item.get("address")
                        .and_then(|a| a.as_str())
                        .is_some_and(|a| a.eq_ignore_ascii_case(&address))
                })
            });
        let in_ext = read_mailing_list_addresses_for_account(store, &ctx.account.account.id)
            .into_iter()
            .any(|a| a.eq_ignore_ascii_case(&address));
        in_local || in_ext
    };
    if !list_owned {
        return Err(xpanel_err_detail(
            ErrorCode::NotFound,
            "mailing list not found",
            &[("stateChanged", serde_json::json!(false))],
        ));
    }

    execute_list_gate_call(executor, &ctx.account, &address, call.as_ref()).await
}

fn read_mailing_list_addresses_for_account(
    store: &FileDesiredStateStore,
    account_id: &str,
) -> Vec<String> {
    let candidates = [
        store
            .root_dir()
            .join("extended")
            .join("mail")
            .join("mailing-lists.json"),
        store.root_dir().join("extended").join("mailing-lists.json"),
    ];
    for path in &candidates {
        if let Ok(Some(val)) = read_json_if_exists::<serde_json::Value>(path)
            && let Some(arr) = val.as_array()
        {
            return arr
                .iter()
                .filter(|item| item.get("accountId").and_then(|v| v.as_str()) == Some(account_id))
                .filter_map(|item| {
                    item.get("address")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                })
                .collect();
        }
    }
    Vec::new()
}

async fn handle_track_delivery(
    executor: &LinuxHostExecutor,
    ctx: &ResolvedMailbox,
    _payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let res = executor
        .run_command(&[
            "/usr/bin/journalctl".to_string(),
            "-u".to_string(),
            "postfix".to_string(),
            "-n".to_string(),
            "200".to_string(),
            "--no-pager".to_string(),
            "--output=short-iso".to_string(),
        ])
        .await;
    let mut events = Vec::new();
    if let Ok(out) = res
        && out.ok
    {
        for line in out.stdout.lines() {
            if line.contains(&ctx.email) {
                events.push(serde_json::json!({ "line": line }));
            }
        }
    }
    Ok(serde_json::json!({
        "mailbox": ctx.email,
        "events": events,
        "observedAt": now_iso_millis_utc(),
    }))
}

fn handle_attachments(
    ctx: &ResolvedMailbox,
    _payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let dir = ctx.state_dir.join("attachments");
    let mut items = Vec::new();
    if let Ok(rd) = fs::read_dir(&dir) {
        for entry in rd.flatten() {
            if let Ok(meta) = entry.metadata()
                && meta.is_file()
            {
                items.push(serde_json::json!({
                    "filename": entry.file_name().to_string_lossy(),
                    "sizeBytes": meta.len(),
                }));
            }
        }
    }
    Ok(serde_json::json!({ "attachments": items }))
}

fn handle_security(
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let sec_path = ctx.state_dir.join("security.json");
    let mut sec: serde_json::Value = read_json_if_exists(&sec_path)?
        .unwrap_or_else(|| serde_json::json!({ "totpEnabled": false }));
    let xpanel_env = std::env::var("XPANEL_ENV").ok();
    let policy = resolve_mfa_policy_from_xpanel_env(xpanel_env.as_deref());
    let mfa_mode = match policy.mode {
        MfaRuntimeMode::Disabled => "disabled",
        MfaRuntimeMode::Optional => "optional",
    };
    match op {
        "webmail.security.read" => {
            let enrolled = sec
                .get("totpEnabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let totp_enabled = mfa_mode != "disabled" && enrolled;
            Ok(serde_json::json!({
                "mailbox": ctx.email,
                "mfaMode": mfa_mode,
                "totpEnabled": totp_enabled,
                "enrolled": enrolled,
                "secondFactor": {
                    "protects": "xmail-sign-in",
                    "mailProtocols": "password",
                    "appPasswords": false,
                },
                "passwordChangedAt": sec
                    .get("passwordChangedAt")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null),
            }))
        }
        "webmail.security.password" => {
            let body = payload.get("body").unwrap_or(payload);
            let next = body
                .get("newPassword")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if next.len() < 8 {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    "New mailbox password must be at least 8 characters",
                ));
            }
            if let Some(obj) = sec.as_object_mut() {
                obj.insert("passwordChangedAt".into(), serde_json::json!(now_iso_utc()));
            }
            atomic_write_json(&sec_path, &sec, 0o640)?;
            Ok(serde_json::json!({ "changed": true }))
        }
        "webmail.security.2fa.setup" => Ok(serde_json::json!({
            "mailbox": ctx.email,
            "totpEnabled": sec.get("totpEnabled").and_then(|v| v.as_bool()).unwrap_or(false),
        })),
        "webmail.security.2fa.enable" => {
            if let Some(obj) = sec.as_object_mut() {
                obj.insert("totpEnabled".into(), serde_json::json!(true));
            }
            atomic_write_json(&sec_path, &sec, 0o640)?;
            Ok(serde_json::json!({ "totpEnabled": true }))
        }
        "webmail.security.2fa.disable" => {
            if let Some(obj) = sec.as_object_mut() {
                obj.insert("totpEnabled".into(), serde_json::json!(false));
            }
            atomic_write_json(&sec_path, &sec, 0o640)?;
            Ok(serde_json::json!({ "totpEnabled": false }))
        }
        _ => unreachable!(),
    }
}

pub fn render_autoconfig_xml(domain: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<clientConfig version="1.1">
  <emailProvider id="{domain}">
    <domain>{domain}</domain>
    <displayName>{domain} Mail</displayName>
    <incomingServer type="imap">
      <hostname>mail.{domain}</hostname>
      <port>993</port>
      <socketType>SSL</socketType>
      <authentication>password-cleartext</authentication>
      <username>%EMAILADDRESS%</username>
    </incomingServer>
    <outgoingServer type="smtp">
      <hostname>mail.{domain}</hostname>
      <port>465</port>
      <socketType>SSL</socketType>
      <authentication>password-cleartext</authentication>
      <username>%EMAILADDRESS%</username>
    </outgoingServer>
  </emailProvider>
</clientConfig>
"#
    )
}

pub fn render_mobileconfig_xml(domain: &str, email: &str) -> String {
    let profile_id = Uuid::new_v4().to_string().to_ascii_uppercase();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>PayloadContent</key>
  <array>
    <dict>
      <key>EmailAccountDescription</key>
      <string>{domain}</string>
      <key>EmailAccountType</key>
      <string>EmailTypeIMAP</string>
      <key>EmailAddress</key>
      <string>{email}</string>
      <key>IncomingMailServerHostName</key>
      <string>mail.{domain}</string>
      <key>IncomingMailServerPortNumber</key>
      <integer>993</integer>
      <key>IncomingMailServerUseSSL</key>
      <true/>
      <key>OutgoingMailServerHostName</key>
      <string>mail.{domain}</string>
      <key>OutgoingMailServerPortNumber</key>
      <integer>465</integer>
      <key>OutgoingMailServerUseSSL</key>
      <true/>
      <key>PayloadIdentifier</key>
      <string>dev.xpanel.mail.{domain}</string>
      <key>PayloadType</key>
      <string>com.apple.mail.managed</string>
      <key>PayloadUUID</key>
      <string>{profile_id}</string>
      <key>PayloadVersion</key>
      <integer>1</integer>
    </dict>
  </array>
  <key>PayloadDisplayName</key>
  <string>{email} Mail Profile</string>
  <key>PayloadIdentifier</key>
  <string>dev.xpanel.profile.{domain}</string>
  <key>PayloadType</key>
  <string>Configuration</string>
  <key>PayloadUUID</key>
  <string>{profile_id}</string>
  <key>PayloadVersion</key>
  <integer>1</integer>
</dict>
</plist>
"#
    )
}

pub fn render_calendar_ics(ctx: &ResolvedMailbox, calendar_id: &str) -> Result<String> {
    let events: Vec<serde_json::Value> =
        read_json_if_exists(&ctx.state_dir.join("calendar-events.json"))?.unwrap_or_default();
    let mut out = String::from("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//xPanel//DAV//EN\r\n");
    for ev in events {
        if ev
            .get("calendarId")
            .and_then(|v| v.as_str())
            .unwrap_or("default")
            != calendar_id
            && calendar_id != "all"
        {
            continue;
        }
        let uid = ev.get("id").and_then(|v| v.as_str()).unwrap_or("ev");
        let summary = ev.get("title").and_then(|v| v.as_str()).unwrap_or("Event");
        out.push_str(&format!(
            "BEGIN:VEVENT\r\nUID:{uid}\r\nSUMMARY:{summary}\r\nEND:VEVENT\r\n"
        ));
    }
    out.push_str("END:VCALENDAR\r\n");
    Ok(out)
}

pub fn render_contacts_vcf(ctx: &ResolvedMailbox, contact_id: Option<&str>) -> Result<String> {
    let contacts: Vec<serde_json::Value> =
        read_json_if_exists(&ctx.state_dir.join("contacts.json"))?.unwrap_or_default();
    let mut out = String::new();
    for c in contacts {
        if let Some(cid) = contact_id
            && c.get("id").and_then(|v| v.as_str()) != Some(cid)
        {
            continue;
        }
        let fn_val = c.get("displayName").and_then(|v| v.as_str()).unwrap_or("");
        let email = c.get("email").and_then(|v| v.as_str()).unwrap_or("");
        let phone = c.get("phone").and_then(|v| v.as_str()).unwrap_or("");
        out.push_str("BEGIN:VCARD\r\nVERSION:3.0\r\n");
        out.push_str(&format!("FN:{fn_val}\r\n"));
        if !email.is_empty() {
            out.push_str(&format!("EMAIL:{email}\r\n"));
        }
        if !phone.is_empty() {
            out.push_str(&format!("TEL:{phone}\r\n"));
        }
        out.push_str("END:VCARD\r\n");
    }
    Ok(out)
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn resolve_mfa_policy_from_xpanel_env(
    xpanel_env: Option<&str>,
) -> xpanel_core::authz::MfaRuntimePolicy {
    match xpanel_env.map(str::trim) {
        Some("development") | Some("test") => resolve_mfa_runtime_policy(Some("development")),
        _ => resolve_mfa_runtime_policy(Some("production")),
    }
}

#[cfg(test)]
mod tests {
    use super::{list_gate_address, resolve_mfa_policy_from_xpanel_env};
    use xpanel_core::authz::MfaRuntimeMode;

    #[test]
    fn xpanel_env_defaults_to_production_optional_mfa() {
        assert_eq!(
            resolve_mfa_policy_from_xpanel_env(None).mode,
            MfaRuntimeMode::Optional
        );
        assert_eq!(
            resolve_mfa_policy_from_xpanel_env(Some("production")).mode,
            MfaRuntimeMode::Optional
        );
        assert_eq!(
            resolve_mfa_policy_from_xpanel_env(Some("staging")).mode,
            MfaRuntimeMode::Optional
        );
        assert_eq!(
            resolve_mfa_policy_from_xpanel_env(Some("development")).mode,
            MfaRuntimeMode::Disabled
        );
        assert_eq!(
            resolve_mfa_policy_from_xpanel_env(Some("test")).mode,
            MfaRuntimeMode::Disabled
        );
    }

    #[test]
    fn list_gate_address_is_deterministic_invalid_domain() {
        let addr = list_gate_address("11111111-1111-4111-8111-111111111111", "News@Example.COM");
        assert!(addr.ends_with(".autoreply.xpanel.invalid"));
        assert!(addr.starts_with('r'));
        assert_eq!(
            addr,
            list_gate_address("11111111-1111-4111-8111-111111111111", "news@example.com")
        );
    }
}
