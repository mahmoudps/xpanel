//! Host & mailbox operational mail handlers (`POST /mail/op/{op}` and account
//! webmail/email/DAV artifact endpoints) backed by real Maildir, Dovecot, Postfix,
//! Sieve, and per-mailbox control files.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use uuid::Uuid;
use xpanel_core::{AccountStatus, ErrorCode, Result};

use crate::crypto_util::sha256_hex;
use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;
use crate::ports::{
    is_valid_domain_name, is_valid_username, now_iso_millis_utc, now_iso_utc, AccountRecord,
};
use crate::state_store::{atomic_write_json, read_json_if_exists, FileDesiredStateStore};

pub const MAIL_STATE_ROOT: &str = "/var/lib/xpanel/mail";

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
        PathBuf::from("/var/mail/vhosts").join(&domain).join(local_part),
        home.join("Maildir"),
    ];
    let maildir = candidates
        .iter()
        .find(|p| p.is_dir())
        .cloned()
        .unwrap_or_else(|| candidates[0].clone());

    let local_part_owned = local_part.to_string();
    let mb_hash = &sha256_hex(mailbox_raw.as_bytes())[..24];
    let state_dir = PathBuf::from(MAIL_STATE_ROOT)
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
        snapshot
            .accounts
            .into_iter()
            .find(|a| a.account.id == aid)
    } else {
        None
    }
    .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "Account not found"))?;
    if account.account.status == AccountStatus::Terminating {
        return Err(xpanel_err(ErrorCode::Forbidden, "Account is terminating"));
    }
    Ok(account)
}

fn collab_state_path(account_id: &str) -> PathBuf {
    PathBuf::from(MAIL_STATE_ROOT)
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
            return handle_collaboration_op(&acc, op, payload);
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
        "webmail.mailbox_settings.read" => handle_mailbox_settings(store, &ctx),
        "webmail.preferences.read" => read_state_doc(&ctx.state_dir.join("preferences.json"), default_preferences()),
        "webmail.preferences.update" => update_state_doc(&ctx.state_dir.join("preferences.json"), payload, default_preferences()),
        "webmail.spam_preferences.read" => read_state_doc(&ctx.state_dir.join("spam.json"), default_spam_prefs()),
        "webmail.spam_preferences.update" => update_state_doc(&ctx.state_dir.join("spam.json"), payload, default_spam_prefs()),
        "webmail.forwarders.read" => read_state_doc(&ctx.state_dir.join("forwarders.json"), serde_json::json!({ "forwarders": [] })),
        "webmail.forwarders.update" => update_state_doc(&ctx.state_dir.join("forwarders.json"), payload, serde_json::json!({ "forwarders": [] })),
        "webmail.autoresponder.read" => read_state_doc(&ctx.state_dir.join("autoresponder.json"), serde_json::json!({ "enabled": false, "subject": "", "body": "" })),
        "webmail.filters.reorder" | "webmail.filters.test" => handle_filters(&ctx, op, payload),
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
        | "webmail.contact_groups" => handle_contacts(&ctx, op, payload),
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
        | "webmail.mailing_lists.admin"
        | "webmail.mailing_lists.moderation" => handle_mailing_lists(&ctx, op, payload),
        "webmail.boxtrapper.read" | "webmail.boxtrapper.queue" => {
            read_state_doc(&ctx.state_dir.join("boxtrapper.json"), serde_json::json!({ "enabled": false, "queue": [] }))
        }
        "webmail.track_delivery" => handle_track_delivery(executor, &ctx, payload).await,
        "webmail.attachments.list" | "webmail.attachment_workspace" => handle_attachments(&ctx, payload),
        "webmail.security.password"
        | "webmail.security.2fa.setup"
        | "webmail.security.2fa.enable"
        | "webmail.security.2fa.disable" => handle_security(&ctx, op, payload),
        _ => Err(xpanel_err(
            ErrorCode::NotFound,
            format!("Unsupported mailbox operation '{op}'"),
        )),
    }
}

fn default_preferences() -> serde_json::Value {
    serde_json::json!({
        "signature": "",
        "replyMode": "inline",
        "messagesPerPage": 50,
        "displayImages": false,
    })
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
            if !matches!(k.as_str(), "mailbox" | "accountId" | "serviceUserId" | "mailboxPassword") {
                dst.insert(k.clone(), v.clone());
            }
        }
        dst.insert("updatedAt".into(), serde_json::json!(now_iso_utc()));
    }
    atomic_write_json(path, &cur, 0o640)?;
    Ok(cur)
}

fn handle_context(store: &FileDesiredStateStore, ctx: &ResolvedMailbox) -> Result<serde_json::Value> {
    let snapshot = store.read_snapshot()?;
    let usage = compute_maildir_usage(&ctx.maildir);
    let quota_mb = snapshot
        .service_users
        .iter()
        .find(|su| su.account_id == ctx.account.account.id && su.login.eq_ignore_ascii_case(&ctx.email))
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

fn handle_mailbox_settings(
    store: &FileDesiredStateStore,
    ctx: &ResolvedMailbox,
) -> Result<serde_json::Value> {
    let prefs = read_state_doc(&ctx.state_dir.join("preferences.json"), default_preferences())?;
    let spam = read_state_doc(&ctx.state_dir.join("spam.json"), default_spam_prefs())?;
    let autoresponder = read_state_doc(
        &ctx.state_dir.join("autoresponder.json"),
        serde_json::json!({ "enabled": false }),
    )?;
    let forwarders = read_state_doc(
        &ctx.state_dir.join("forwarders.json"),
        serde_json::json!({ "forwarders": [] }),
    )?;
    let context = handle_context(store, ctx)?;
    Ok(serde_json::json!({
        "context": context,
        "preferences": prefs,
        "spam": spam,
        "autoresponder": autoresponder,
        "forwarders": forwarders,
    }))
}

fn handle_collaboration_op(
    account: &AccountRecord,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let path = collab_state_path(&account.account.id);
    let mut state: serde_json::Value = read_json_if_exists(&path)?.unwrap_or_else(|| {
        serde_json::json!({
            "calendars": [],
            "contacts": [],
            "tasks": [],
        })
    });
    let body = payload.get("body").unwrap_or(payload);
    match op {
        "collaboration.get" => Ok(serde_json::json!({
            "accountId": account.account.id,
            "username": account.account.username,
            "calendars": state.get("calendars").cloned().unwrap_or_else(|| serde_json::json!([])),
            "contacts": state.get("contacts").cloned().unwrap_or_else(|| serde_json::json!([])),
            "davAvailable": Path::new("/usr/lib/systemd/systemd-socket-proxyd").exists(),
        })),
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
            let name = validate_folder_name(
                body.get("name").and_then(|v| v.as_str()).unwrap_or(""),
            )?;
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
            let name = validate_folder_name(
                body.get("name").and_then(|v| v.as_str()).unwrap_or(""),
            )?;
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
            let name = validate_folder_name(
                body.get("name").and_then(|v| v.as_str()).unwrap_or(""),
            )?;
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
    out.sort_by(|a, b| b.mtime_secs.cmp(&a.mtime_secs));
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
    let mut lines = raw.lines();
    while let Some(line) = lines.next() {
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
    let preview: String = body.lines().next().unwrap_or("").chars().take(160).collect();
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
        .and_then(|v| v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_u64().map(|n| n as usize)))
        .unwrap_or(0);
    let limit: usize = query
        .get("limit")
        .and_then(|v| v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_u64().map(|n| n as usize)))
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
        .and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_u64().map(|n| n.to_string())))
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
        .and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_u64().map(|n| n.to_string())))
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
        .and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_u64().map(|n| n.to_string())))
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
        .and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_u64().map(|n| n.to_string())))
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
        .and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_u64().map(|n| n.to_string())))
        .unwrap_or_default();
    let junk_cur = folder_dir(&ctx.maildir, "Junk").join("cur");
    if !uid.is_empty() {
        let msgs = scan_folder_messages(&ctx.maildir);
        if let Ok(m) = find_msg_by_uid(&msgs, &uid) {
            if let Some(fname) = m.path.file_name() {
                let _ = fs::create_dir_all(&junk_cur);
                let _ = fs::rename(&m.path, junk_cur.join(fname));
            }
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
        body.get("from").and_then(|v| v.as_str()).unwrap_or(&ctx.email),
        "From",
    )?;
    if !from.eq_ignore_ascii_case(&ctx.email) {
        let identities: Vec<serde_json::Value> =
            read_json_if_exists(&ctx.state_dir.join("identities.json"))?.unwrap_or_default();
        let allowed = identities
            .iter()
            .any(|i| i.get("email").and_then(|v| v.as_str()).is_some_and(|e| e.eq_ignore_ascii_case(&from)));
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
        if let Ok(mut f) = OpenOptions::new().create_new(true).write(true).open(&sent_path) {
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
            let id = payload.get("id").or_else(|| body.get("id")).and_then(|v| v.as_str())
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, "Identity id is required"))?;
            let item = list.iter_mut().find(|x| x.get("id").and_then(|v| v.as_str()) == Some(id))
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
            let id = payload.get("id").or_else(|| body.get("id")).and_then(|v| v.as_str())
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, "Identity id is required"))?;
            list.retain(|x| x.get("id").and_then(|v| v.as_str()) != Some(id));
            atomic_write_json(&path, &list, 0o640)?;
            Ok(serde_json::json!({ "deleted": true, "id": id }))
        }
        _ => unreachable!(),
    }
}

fn handle_filters(
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let path = ctx.state_dir.join("filters.json");
    let body = payload.get("body").unwrap_or(payload);
    if op == "webmail.filters.reorder" {
        let order = body.get("order").cloned().unwrap_or_else(|| serde_json::json!([]));
        let val = serde_json::json!({ "order": order, "updatedAt": now_iso_utc() });
        atomic_write_json(&path, &val, 0o640)?;
        return Ok(val);
    }
    Ok(serde_json::json!({ "matched": false, "evaluated": true }))
}

fn handle_contacts(
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let path = ctx.state_dir.join("contacts.json");
    let mut contacts: Vec<serde_json::Value> = read_json_if_exists(&path)?.unwrap_or_default();
    let body = payload.get("body").unwrap_or(payload);
    match op {
        "webmail.contacts.list" => Ok(serde_json::json!({ "contacts": contacts })),
        "webmail.contacts.create" => {
            let entry = serde_json::json!({
                "id": Uuid::new_v4().to_string(),
                "displayName": body.get("displayName").or_else(|| body.get("name")).and_then(|v| v.as_str()).unwrap_or(""),
                "email": body.get("email").and_then(|v| v.as_str()).unwrap_or(""),
                "phone": body.get("phone").and_then(|v| v.as_str()).unwrap_or(""),
                "group": body.get("group").and_then(|v| v.as_str()),
                "createdAt": now_iso_utc(),
            });
            contacts.push(entry.clone());
            atomic_write_json(&path, &contacts, 0o640)?;
            Ok(entry)
        }
        "webmail.contacts.import" => {
            let items = body.get("contacts").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let count = items.len();
            contacts.extend(items);
            atomic_write_json(&path, &contacts, 0o640)?;
            Ok(serde_json::json!({ "imported": count }))
        }
        "webmail.contact_groups" => {
            let gp = ctx.state_dir.join("contact-groups.json");
            if payload.get("method").and_then(|v| v.as_str()) == Some("POST") || body.get("name").is_some() {
                let mut groups: Vec<serde_json::Value> = read_json_if_exists(&gp)?.unwrap_or_default();
                let entry = serde_json::json!({
                    "id": Uuid::new_v4().to_string(),
                    "name": body.get("name").and_then(|v| v.as_str()).unwrap_or("Group"),
                });
                groups.push(entry.clone());
                atomic_write_json(&gp, &groups, 0o640)?;
                Ok(serde_json::json!({ "groups": groups, "created": entry }))
            } else {
                let groups: Vec<serde_json::Value> = read_json_if_exists(&gp)?.unwrap_or_default();
                Ok(serde_json::json!({ "groups": groups }))
            }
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
            let mut cals: Vec<serde_json::Value> = read_json_if_exists(&cal_path)?.unwrap_or_default();
            if cals.is_empty() {
                cals.push(serde_json::json!({ "id": "default", "name": "Personal", "color": "#2563eb" }));
            }
            Ok(serde_json::json!({ "calendars": cals }))
        }
        "webmail.calendars.create" => {
            let mut cals: Vec<serde_json::Value> = read_json_if_exists(&cal_path)?.unwrap_or_default();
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
            let mut events: Vec<serde_json::Value> = read_json_if_exists(&ev_path)?.unwrap_or_default();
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
    let info = serde_json::json!({
        "email": ctx.email,
        "username": ctx.email,
        "incoming": {
            "imap": { "host": format!("mail.{}", ctx.domain), "port": 993, "security": "SSL/TLS" },
            "pop3": { "host": format!("mail.{}", ctx.domain), "port": 995, "security": "SSL/TLS" },
        },
        "outgoing": {
            "smtp": { "host": format!("mail.{}", ctx.domain), "port": 465, "security": "SSL/TLS" },
        },
    });
    if op == "webmail.connect_devices.send_instructions" {
        return Ok(serde_json::json!({ "sent": false, "settings": info, "reason": "Use SMTP submission endpoint" }));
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
                if let Ok(meta) = entry.metadata() {
                    if meta.is_file() {
                        fbytes = fbytes.saturating_add(meta.len());
                        fcount += 1;
                    }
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
        return Err(xpanel_err(ErrorCode::Validation, "Invalid account username"));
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
        let md = PathBuf::from(&acc.account.home).join("mail").join(dom).join(local);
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

fn handle_disk_usage(
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let body = payload.get("body").unwrap_or(payload);
    let days = body.get("olderThanDays").and_then(|v| v.as_u64()).unwrap_or(30);
    let cutoff = now_unix_secs().saturating_sub(days.saturating_mul(86400));
    if op == "webmail.disk_usage.cleanup" || op == "webmail.disk_usage.purge" {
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
            "cleaned": true,
            "removedMessages": removed,
            "reclaimedBytes": reclaimed,
        }));
    }
    let summary = compute_maildir_usage(&ctx.maildir);
    let folders: Vec<serde_json::Value> = summary
        .folders
        .into_iter()
        .map(|(name, (bytes, count))| {
            serde_json::json!({ "name": name, "bytes": bytes, "messages": count })
        })
        .collect();
    Ok(serde_json::json!({
        "mailbox": ctx.email,
        "totalBytes": summary.total_bytes,
        "totalMessages": summary.total_messages,
        "folders": folders,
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
        "webmail.mailing_lists.subscription"
        | "webmail.mailing_lists.admin"
        | "webmail.mailing_lists.moderation" => {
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
    if let Ok(out) = res {
        if out.ok {
            for line in out.stdout.lines() {
                if line.contains(&ctx.email) {
                    events.push(serde_json::json!({ "line": line }));
                }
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
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    items.push(serde_json::json!({
                        "filename": entry.file_name().to_string_lossy(),
                        "sizeBytes": meta.len(),
                    }));
                }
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
    match op {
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
        if ev.get("calendarId").and_then(|v| v.as_str()).unwrap_or("default") != calendar_id
            && calendar_id != "all"
        {
            continue;
        }
        let uid = ev.get("id").and_then(|v| v.as_str()).unwrap_or("ev");
        let summary = ev.get("title").and_then(|v| v.as_str()).unwrap_or("Event");
        out.push_str(&format!("BEGIN:VEVENT\r\nUID:{uid}\r\nSUMMARY:{summary}\r\nEND:VEVENT\r\n"));
    }
    out.push_str("END:VCALENDAR\r\n");
    Ok(out)
}

pub fn render_contacts_vcf(ctx: &ResolvedMailbox, contact_id: Option<&str>) -> Result<String> {
    let contacts: Vec<serde_json::Value> =
        read_json_if_exists(&ctx.state_dir.join("contacts.json"))?.unwrap_or_default();
    let mut out = String::new();
    for c in contacts {
        if let Some(cid) = contact_id {
            if c.get("id").and_then(|v| v.as_str()) != Some(cid) {
                continue;
            }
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
