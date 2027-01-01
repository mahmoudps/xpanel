//! Host & mailbox operational mail handlers (`POST /mail/op/{op}` and account
//! webmail/email/DAV artifact endpoints) backed by real Maildir, Dovecot, Postfix,
//! Sieve, and per-mailbox control files.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use uuid::Uuid;
use xpanel_core::protocol::AccountFileRequest;
use xpanel_core::{AccountStatus, ErrorCode, Limit, Result, XpanelError};
use xpanel_lifecycle::account_calendars::{STORE, split_vcards};

use crate::account_files::AccountFileRunner;
use crate::crypto_util::{base64_encode, sha256_hex};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::mail_messages::Dovecot;
use crate::ports::{AccountRecord, is_valid_domain_name, now_iso_millis_utc, now_iso_utc};
use crate::state_store::{FileDesiredStateStore, atomic_write_json, read_json_if_exists};

pub const MAIL_STATE_ROOT: &str = "/var/lib/xpanel/mail";

pub(crate) fn mail_state_root(store_root: &Path) -> PathBuf {
    if let Ok(dir) = std::env::var("XPANEL_MAIL_STATE_ROOT")
        && !dir.trim().is_empty()
    {
        return PathBuf::from(dir.trim());
    }
    if unsafe { libc::geteuid() } == 0 {
        PathBuf::from(MAIL_STATE_ROOT)
    } else {
        store_root.join("mail")
    }
}

/// The agent's own state of one mailbox: settings, identities and preferences.
pub(crate) fn mailbox_state_dir(store_root: &Path, account_id: &str, mailbox: &str) -> PathBuf {
    mail_state_root(store_root)
        .join(account_id)
        .join(&sha256_hex(mailbox.as_bytes())[..24])
}

/// The plus addressing mode a mailbox saved, `create` or `existing`; settings saved for an
/// earlier mailbox of the same address stay out.
pub(crate) fn plus_folders_of(
    store_root: &Path,
    account_id: &str,
    service_user_id: &str,
    mailbox: &str,
) -> Option<&'static str> {
    let path = mailbox_state_dir(store_root, account_id, mailbox).join("mailbox-settings.json");
    let saved: serde_json::Value = read_json_if_exists(&path).ok().flatten()?;
    let owner = &saved["ownerAuthority"];
    if owner["accountId"] != account_id || owner["serviceUserId"] != service_user_id {
        return None;
    }
    xpanel_os::mail_spam::plus_folders_mode(&saved["plusFolders"])
}

#[derive(Debug, Clone)]
pub struct ResolvedMailbox {
    pub account: AccountRecord,
    pub email: String,
    pub local_part: String,
    pub domain: String,
    pub maildir: PathBuf,
    pub state_dir: PathBuf,
    /// What other mailboxes of the account share with this one.
    pub shared: crate::mail_messages::SharedFolders,
}

/// Whether the saved holds of outgoing mail name this mailbox, its domain or its account.
fn is_held(holds: &serde_json::Value, email: &str, domain: &str, uid: u32) -> bool {
    let has = |list: &str, one: serde_json::Value| {
        holds[list].as_array().is_some_and(|l| l.contains(&one))
    };
    has("senders", serde_json::json!(email))
        || has("senders", serde_json::json!(domain))
        || has("uids", serde_json::json!(uid))
}

/// The webmail hands its mail to Postfix as root, past the hold Postfix has for this sender.
fn refuse_while_held(store: &FileDesiredStateStore, ctx: &ResolvedMailbox) -> Result<()> {
    let path = xpanel_os::mail_policy::section_path("outbound");
    let saved = xpanel_state::ServerSettingsStore::from_root(store.root_dir())
        .read_value_if_exists(&path)?;
    let holds = saved.map_or(serde_json::Value::Null, |s| s["policy"].clone());
    let email = ctx.email.to_ascii_lowercase();
    if !is_held(&holds, &email, &ctx.domain, ctx.account.account.uid) {
        return Ok(());
    }
    Err(xpanel_err_detail(
        ErrorCode::Forbidden,
        "outgoing mail of this mailbox is held; ask your hosting provider",
        &[
            ("reason", serde_json::json!("sender_held")),
            ("stateChanged", serde_json::json!(false)),
        ],
    ))
}

/// The name and the domain of a mailbox address in small letters, each safe as a folder name.
fn mailbox_parts(mailbox: &str) -> Result<(&str, String)> {
    if !mailbox.contains('@') {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "A valid mailbox address is required",
        ));
    }
    let (local_part, domain_raw) = mailbox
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
    Ok((local_part, is_valid_domain_name(domain_raw)?))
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
    let (local_part, domain) = mailbox_parts(&mailbox_raw)?;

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
    let state_dir = mailbox_state_dir(store.root_dir(), &account.account.id, &mailbox_raw);

    let owners = snapshot
        .service_users
        .iter()
        .filter(|su| su.account_id == account.account.id && su.services.email)
        .map(|su| (su.login.as_str(), &su.mail_access));
    let shared = crate::mail_messages::SharedFolders::of(&mailbox_raw, owners);

    Ok(ResolvedMailbox {
        shared,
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

/// What a deleted mailbox left: its messages, its calendars and contacts (paths in the account's
/// home) and the folder of the agent's own settings of its address. Refused while a mailbox has
/// the address.
fn mailbox_leftovers(
    snapshot: crate::ports::StateSnapshot,
    store_root: &Path,
    payload: &serde_json::Value,
) -> Result<(AccountRecord, [String; 2], PathBuf)> {
    let text = |key: &str| payload[key].as_str().unwrap_or_default();
    let mailbox = text("mailbox").to_ascii_lowercase();
    let (local_part, domain) = mailbox_parts(&mailbox)?;
    let id = Uuid::parse_str(text("serviceUserId"))
        .map_err(|_| xpanel_err(ErrorCode::Validation, "serviceUserId must be a UUID"))?;
    if snapshot
        .service_users
        .iter()
        .any(|u| u.login.eq_ignore_ascii_case(&mailbox) || u.id == id.to_string())
    {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "the mailbox was not deleted; nothing of it was removed",
        ));
    }
    let account = snapshot
        .accounts
        .into_iter()
        .find(|a| a.account.id == text("accountId"))
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "Account not found"))?;
    let state_dir = mailbox_state_dir(store_root, &account.account.id, &mailbox);
    let in_home = [
        format!("mail/{domain}/{local_part}"),
        format!("{STORE}/{id}"),
    ];
    Ok((account, in_home, state_dir))
}

/// Removes what a deleted mailbox left, so that a mailbox made at its address later starts empty.
/// Everything leaves its place first, in one step. With `recoverable` it stays in the account's
/// trash: the login that was deleted had no email any more, and its page says that files stay.
pub async fn forget_mailbox(
    runner: &AccountFileRunner,
    store: &FileDesiredStateStore,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let (account, in_home, state_dir) =
        mailbox_leftovers(store.read_snapshot()?, store.root_dir(), payload)?;
    match fs::remove_dir_all(&state_dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!("the settings of the mailbox could not be removed: {e}"),
            ));
        }
        _ => {}
    }
    let mut trashed = Vec::new();
    for path in in_home {
        let request = AccountFileRequest::Trash { path };
        let home = &account.account.home;
        match runner
            .execute_request(&account, home, Limit::Unlimited, request)
            .await
        {
            Ok(item) => trashed.push(item),
            Err(e) if e.code == ErrorCode::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    if payload["recoverable"] != true {
        for item in &trashed {
            runner.purge_trashed(&account, item).await?;
        }
    }
    Ok(serde_json::json!({ "removed": trashed.len() }))
}

/// After a change of what opens a mailbox or who sees it: subscribes those it is shared with to
/// the folders they gained, and ends the open connections of every mailbox named, so that a
/// removed password or share holds nothing open. Mail programs connect again by themselves.
async fn access_changed(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let named = payload["mailboxes"].as_array().into_iter().flatten();
    let mut open = Vec::new();
    for mailbox in named.filter_map(serde_json::Value::as_str) {
        let ctx = match resolve_mailbox_context(store, payload, None, Some(mailbox)) {
            Ok(ctx) => ctx,
            Err(e) if e.code == ErrorCode::NotFound => continue,
            Err(e) => return Err(e),
        };
        let dovecot = Dovecot::new(executor, &ctx);
        let ended = dovecot.end_connections().await?;
        let shown = dovecot.subscribe_shared().await?;
        if !ended || !shown {
            open.push(ctx.email);
        }
    }
    Ok(serde_json::json!({ "unconfirmed": open }))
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
            return crate::mail_calendar::handle_account(store, &acc, op, payload).await;
        }
        "collaboration.collections.get" | "collaboration.collections.put" => {
            let acc = resolve_account_only(store, payload, None)?;
            return crate::mail_collections::handle(store, &acc, op, payload).await;
        }
        "account.email.connect_devices" | "account.email.connect_devices.send" => {
            let acc = resolve_account_only(store, payload, None)?;
            return handle_account_connect_devices(executor, store, &acc, op, payload).await;
        }
        // The webmail of the panel that an account came from.
        "webmail.carry.list" => return crate::cpanel_import::webmail::list(store, payload).await,
        "webmail.carry" => return crate::cpanel_import::webmail::carry(store, payload).await,
        "mailbox.access.changed" => return access_changed(executor, store, payload).await,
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
        "webmail.context" => handle_context(executor, store, &ctx).await,
        "webmail.mailbox_settings.read" | "webmail.mailbox_settings.update" => {
            handle_mailbox_settings(store, &ctx, op, payload)
        }
        "webmail.preferences.read" | "webmail.preferences.update" => {
            handle_preferences(&ctx, op, payload)
        }
        "webmail.identities.list"
        | "webmail.identities.create"
        | "webmail.identities.update"
        | "webmail.identities.delete" => handle_identities(&ctx, op, payload),
        "webmail.folders.list" => {
            crate::mail_messages::folders_view(&Dovecot::new(executor, &ctx), &ctx).await
        }
        "webmail.folders.create"
        | "webmail.folders.rename"
        | "webmail.folders.delete"
        | "webmail.folders.subscription" => {
            crate::mail_messages::folder_change(&Dovecot::new(executor, &ctx), &ctx, op, payload)
                .await
        }
        "webmail.inbox.list" | "webmail.messages.list" => {
            crate::mail_messages::list(&Dovecot::new(executor, &ctx), &ctx, payload).await
        }
        "webmail.inbox.read" => {
            crate::mail_messages::read(&Dovecot::new(executor, &ctx), &ctx, payload).await
        }
        "webmail.inbox.delete" => {
            crate::mail_messages::delete(&Dovecot::new(executor, &ctx), &ctx, payload).await
        }
        "webmail.inbox.move" => {
            crate::mail_messages::move_one(&Dovecot::new(executor, &ctx), &ctx, payload).await
        }
        "webmail.inbox.flag" => {
            crate::mail_messages::flag(&Dovecot::new(executor, &ctx), &ctx, payload).await
        }
        "webmail.inbox.report" => {
            crate::mail_messages::report(&Dovecot::new(executor, &ctx), store, &ctx, payload).await
        }
        "webmail.search" => {
            crate::mail_messages::search(&Dovecot::new(executor, &ctx), &ctx, payload).await
        }
        "webmail.search_message" => {
            crate::mail_messages::search_message(&Dovecot::new(executor, &ctx), &ctx, payload).await
        }
        "webmail.compose_draft" => {
            crate::mail_messages::compose_draft(&Dovecot::new(executor, &ctx), &ctx, payload).await
        }
        "webmail.drafts.save" => crate::mail_messages::save_draft(executor, &ctx, payload).await,
        "webmail.send" | "webmail.messages.create" => {
            refuse_while_held(store, &ctx)?;
            crate::mail_messages::send(executor, &ctx, payload).await
        }
        "webmail.contacts.list"
        | "webmail.contacts.create"
        | "webmail.contacts.import"
        | "webmail.contacts.read"
        | "webmail.contacts.update"
        | "webmail.contacts.delete"
        | "webmail.contacts.export"
        | "webmail.contacts.share"
        | "webmail.contacts.unshare"
        | "webmail.contact_groups"
        | "webmail.contacts.groups.update"
        | "webmail.contact_groups.rename"
        | "webmail.contact_groups.delete" => handle_contacts(store, &ctx, op, payload).await,
        op if op.starts_with("webmail.calendars.") => {
            crate::mail_calendar::handle(store, &ctx, op, payload).await
        }
        "webmail.connect_devices.read" | "webmail.connect_devices.send_instructions" => {
            handle_mailbox_connect_devices(executor, store, &ctx, op, payload).await
        }
        "webmail.dav_config.read" => build_dav_config(store, &ctx),
        "webmail.disk_usage.read"
        | "webmail.disk_usage.preview"
        | "webmail.disk_usage.cleanup"
        | "webmail.disk_usage.purge" => handle_disk_usage(executor, &ctx, op, payload).await,
        "webmail.mailing_lists.moderation" => {
            handle_mailing_lists_moderation(executor, store, &ctx, payload).await
        }
        "webmail.boxtrapper.read" => handle_boxtrapper_read(executor, store, &ctx).await,
        "webmail.boxtrapper.update" => {
            handle_boxtrapper_update(executor, store, &ctx, payload).await
        }
        "webmail.boxtrapper.queue" => handle_boxtrapper_queue(executor, &ctx, payload).await,
        "webmail.track_delivery" => {
            let journal = crate::journal::Journal::new(executor);
            crate::mail_policy::mailbox_log(&journal, &ctx.email, &payload["query"]).await
        }
        "webmail.attachment_workspace" => {
            crate::mail_messages::attachments_of(&Dovecot::new(executor, &ctx), &ctx, payload).await
        }
        _ => Err(xpanel_err(
            ErrorCode::NotFound,
            format!("Unsupported mailbox operation '{op}'"),
        )),
    }
}

/// `GET /api/webmail/context`: the mailbox's folder counts, storage use, quota, vacation state
/// and display preferences. Values the host cannot read stay null.
async fn handle_context(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    ctx: &ResolvedMailbox,
) -> Result<serde_json::Value> {
    let snapshot = store.read_snapshot()?;
    let quota_mb = snapshot
        .service_users
        .iter()
        .find(|su| {
            su.account_id == ctx.account.account.id && su.login.eq_ignore_ascii_case(&ctx.email)
        })
        .map(|su| su.mail_quota_mb);
    let vacation = snapshot.mail_routing.as_ref().map(|r| {
        r["vacations"].as_array().into_iter().flatten().any(|v| {
            v["mailbox"]
                .as_str()
                .is_some_and(|m| m.eq_ignore_ascii_case(&ctx.email))
                && v["accountId"] == ctx.account.account.id.as_str()
                && v["enabled"] == true
        })
    });
    let statuses = Dovecot::new(executor, ctx).statuses(&[]).await;
    let used_bytes = statuses
        .as_ref()
        .ok()
        .map(|s| s.iter().map(|(_, st)| st.vsize).sum::<u64>());
    let folder_counts = statuses.as_ref().ok().map(|s| {
        s.iter()
            .map(|(f, st)| serde_json::json!({ "folder": f, "total": st.messages, "unread": st.unseen }))
            .collect::<Vec<_>>()
    });
    let stored = read_json_if_exists::<serde_json::Value>(&ctx.state_dir.join("preferences.json"))?;
    let preferences = build_preferences_view(ctx, stored)?["preferences"].clone();
    let domain = ctx
        .email
        .rsplit_once('@')
        .map_or("", |(_, d)| d)
        .to_ascii_lowercase();
    let dkim_signed = executor
        .read_file(crate::opendkim::SIGNING_PATH)
        .await
        .ok()
        .map(|raw| crate::opendkim::parse_signing(raw.as_deref()).contains_key(&domain));
    let size_limit = xpanel_state::ServerSettingsStore::from_root(store.root_dir())
        .read_value_if_exists(&xpanel_os::mail_policy::section_path("server"))
        .ok()
        .map(|saved| {
            saved
                .as_ref()
                .and_then(|s| s["policy"]["postfix"]["message_size_limit"].as_str())
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(POSTFIX_MESSAGE_SIZE_LIMIT)
        });
    Ok(serde_json::json!({
        "mailbox": ctx.email,
        "quotaUsedBytes": used_bytes,
        "quotaUsedMb": used_bytes.map(|b| (b as f64 / 1_048_576.0 * 100.0).round() / 100.0),
        "quotaLimitMb": match quota_mb {
            Some(Some(xpanel_core::Limit::Bounded(mb))) if mb > 0 => serde_json::json!(mb),
            Some(_) => serde_json::json!("unlimited"),
            None => serde_json::Value::Null,
        },
        "folderCounts": folder_counts,
        "mailListFailed": statuses.is_err(),
        "vacationEnabled": vacation.unwrap_or(false),
        "identityDkim": dkim_signed,
        "identitySpf": spf_and_dmarc_published(&snapshot, &domain),
        "identitySizeBytes": size_limit,
        "preferences": preferences,
    }))
}

/// Postfix's own limit when the server settings leave `message_size_limit` unset (postconf(5)).
const POSTFIX_MESSAGE_SIZE_LIMIT: u64 = 10_240_000;

/// Whether the zone on this server that holds `domain` publishes both its SPF and its DMARC
/// record; `None` when no zone here holds it.
fn spf_and_dmarc_published(snapshot: &crate::ports::StateSnapshot, domain: &str) -> Option<bool> {
    let zone = snapshot
        .zones
        .iter()
        .filter(|z| {
            let apex = z.name.trim_end_matches('.').to_ascii_lowercase();
            domain == apex || domain.ends_with(&format!(".{apex}"))
        })
        .max_by_key(|z| z.name.len())?;
    let apex = zone.name.trim_end_matches('.').to_ascii_lowercase();
    let owner = |name: &str| {
        let n = name.trim_end_matches('.').to_ascii_lowercase();
        if n.is_empty() || n == "@" || n == apex {
            return "@".to_owned();
        }
        n.strip_suffix(&format!(".{apex}"))
            .map_or(n.clone(), str::to_owned)
    };
    let has = |name: &str, prefix: &str| {
        let at = owner(name);
        zone.records.iter().any(|r| {
            r.record_type.eq_ignore_ascii_case("TXT")
                && owner(&r.name) == at
                && r.content
                    .trim_matches('"')
                    .to_ascii_lowercase()
                    .starts_with(prefix)
        })
    };
    Some(has(domain, "v=spf1") && has(&format!("_dmarc.{domain}"), "v=dmarc1"))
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
    store: &FileDesiredStateStore,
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
        // the policy compile takes plus addressing only from the mailbox that saved it
        let service_user_id = store
            .read_snapshot()?
            .service_users
            .into_iter()
            .find(|su| {
                su.account_id == ctx.account.account.id
                    && su.services.email
                    && su.login.eq_ignore_ascii_case(&ctx.email)
            })
            .map(|su| su.id)
            .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "mailbox not found"))?;
        if let Some(obj) = settings.as_object_mut() {
            obj.insert(
                "ownerAuthority".to_owned(),
                serde_json::json!({
                    "accountId": ctx.account.account.id,
                    "serviceUserId": service_user_id,
                }),
            );
        }
        atomic_write_json(&path, &settings, 0o640)?;
    }
    if let Some(obj) = settings.as_object_mut() {
        obj.remove("ownerAuthority");
    }
    Ok(serde_json::json!({
        "context": { "mailbox": ctx.email },
        "settings": settings,
        "senderAvailable": true,
    }))
}

const IDENTITIES_PER_MAILBOX_MAX: usize = 50;
pub(crate) const SIGNATURE_MAX_BYTES: usize = 20_000;

fn identity_text(
    v: &serde_json::Value,
    field: &str,
    max: usize,
    single_line: bool,
) -> Result<String> {
    let s = v
        .as_str()
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, format!("{field} must be text")))?;
    let bad = |c: char| {
        (c.is_control() && !(matches!(c, '\n' | '\r' | '\t') && !single_line))
            || ('\u{2028}'..='\u{202e}').contains(&c)
            || ('\u{2066}'..='\u{2069}').contains(&c)
            || c == '\u{feff}'
    };
    if s.len() > max || s.chars().any(bad) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            format!("{field} must be text of at most {max} bytes without control characters"),
        ));
    }
    Ok(s.to_owned())
}

fn identity_address(v: &serde_json::Value, field: &str) -> Result<String> {
    let s = identity_text(v, field, 254, true)?
        .trim()
        .to_ascii_lowercase();
    if !crate::mail_messages::is_address(&s) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            format!("{field} must be one email address"),
        ));
    }
    Ok(s)
}

/// The HTML signature with scripts, event handlers and unsafe URLs removed.
fn sanitize_signature_html(html: &str) -> String {
    ammonia::clean(html)
}

/// The revision the compose page sends back with an identity: a digest of every saved field,
/// in the field order the page computes it in.
pub(crate) fn identity_revision(identity: &serde_json::Value) -> String {
    let field = |k: &str| identity.get(k).cloned().unwrap_or(serde_json::Value::Null);
    let lower = |k: &str| serde_json::json!(field(k).as_str().unwrap_or("").to_lowercase());
    let canonical = format!(
        "{{\"id\":{},\"mailbox\":{},\"email\":{},\"displayName\":{},\"replyTo\":{},\"textSignature\":{},\"htmlSignature\":{},\"isDefault\":{},\"createdAt\":{}}}",
        lower("id"),
        lower("mailbox"),
        lower("email"),
        field("displayName"),
        field("replyTo"),
        field("textSignature"),
        field("htmlSignature"),
        field("isDefault"),
        field("createdAt"),
    );
    sha256_hex(canonical.as_bytes())
}

fn project_identity(identity: &serde_json::Value) -> serde_json::Value {
    let mut out = identity.clone();
    out["revision"] = serde_json::json!(identity_revision(identity));
    out
}

/// The mailbox's own address, or one of a mailbox that lets it send in its name.
fn may_send_as(ctx: &ResolvedMailbox, address: &str) -> bool {
    address == ctx.email || ctx.shared.senders().contains(address)
}

pub(crate) fn read_identities(ctx: &ResolvedMailbox) -> Result<Vec<serde_json::Value>> {
    let list: Vec<serde_json::Value> =
        read_json_if_exists(&ctx.state_dir.join("identities.json"))?.unwrap_or_default();
    Ok(list
        .into_iter()
        .filter(|i| i["mailbox"].as_str() == Some(ctx.email.as_str()))
        .filter(|i| i["email"].as_str().is_none_or(|e| may_send_as(ctx, e)))
        .collect())
}

pub(crate) fn handle_identities(
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let path = ctx.state_dir.join("identities.json");
    let mut list = read_identities(ctx)?;
    let body = payload.get("body").unwrap_or(&serde_json::Value::Null);
    if op == "webmail.identities.list" {
        return Ok(serde_json::json!({
            "identities": list.iter().map(project_identity).collect::<Vec<_>>(),
            "addresses": std::iter::once(ctx.email.as_str()).chain(ctx.shared.senders()).collect::<Vec<_>>(),
        }));
    }
    let id = payload.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let position = list.iter().position(|i| i["id"].as_str() == Some(id));
    let is_default = |v: &serde_json::Value| -> Result<Option<bool>> {
        match v.get("isDefault") {
            None => Ok(None),
            Some(serde_json::Value::Bool(b)) => Ok(Some(*b)),
            Some(_) => Err(xpanel_err(
                ErrorCode::Validation,
                "isDefault must be a boolean",
            )),
        }
    };
    let display_name = |v: &serde_json::Value, fallback: &str| -> Result<String> {
        let name = identity_text(v, "displayName", 200, true)?;
        Ok(if name.trim().is_empty() {
            fallback.to_owned()
        } else {
            name.trim().to_owned()
        })
    };
    let reply_to = |v: &serde_json::Value| -> Result<String> {
        if v.as_str().is_some_and(|s| s.trim().is_empty()) {
            Ok(ctx.email.clone())
        } else {
            identity_address(v, "replyTo")
        }
    };
    let saved = match op {
        "webmail.identities.create" => {
            let email = identity_address(&body["email"], "email")?;
            if !may_send_as(ctx, &email) {
                return Err(xpanel_err(
                    ErrorCode::Forbidden,
                    "identity email must be the mailbox address or one shared with it for sending",
                ));
            }
            let default = is_default(body)?.unwrap_or(list.is_empty());
            let mut identity = serde_json::json!({
                "id": Uuid::new_v4().to_string(),
                "mailbox": ctx.email,
                "displayName": match body.get("displayName") {
                    Some(v) => display_name(v, &email)?,
                    None => email.clone(),
                },
                "email": email,
                "replyTo": match body.get("replyTo") {
                    Some(v) => reply_to(v)?,
                    None => email.clone(),
                },
                "textSignature": match body.get("textSignature") {
                    Some(v) => identity_text(v, "textSignature", SIGNATURE_MAX_BYTES, false)?,
                    None => String::new(),
                },
                "htmlSignature": match body.get("htmlSignature") {
                    Some(v) => sanitize_signature_html(&identity_text(v, "htmlSignature", SIGNATURE_MAX_BYTES, false)?),
                    None => String::new(),
                },
                "isDefault": default,
                "createdAt": now_iso_millis_utc(),
            });
            // One that says the same stays the one it is: an import that goes on after a stop sends
            // it again.
            let said = [
                "email",
                "displayName",
                "replyTo",
                "textSignature",
                "htmlSignature",
            ];
            if let Some(at) = (list.iter()).position(|i| said.iter().all(|k| i[k] == identity[k])) {
                let held = list.remove(at);
                identity["id"] = held["id"].clone();
                identity["createdAt"] = held["createdAt"].clone();
                identity["isDefault"] = serde_json::json!(default || held["isDefault"] == true);
            }
            if list.len() >= IDENTITIES_PER_MAILBOX_MAX {
                return Err(xpanel_err(
                    ErrorCode::LimitExceeded,
                    "a mailbox holds at most 50 identities",
                ));
            }
            if default {
                for other in &mut list {
                    other["isDefault"] = serde_json::json!(false);
                }
            }
            list.push(identity.clone());
            identity
        }
        "webmail.identities.update" => {
            let at =
                position.ok_or_else(|| xpanel_err(ErrorCode::NotFound, "identity not found"))?;
            let mut identity = list[at].clone();
            if let Some(v) = body.get("displayName") {
                let fallback = identity["displayName"]
                    .as_str()
                    .unwrap_or(&ctx.email)
                    .to_owned();
                identity["displayName"] = serde_json::json!(display_name(v, &fallback)?);
            }
            if let Some(v) = body.get("replyTo") {
                identity["replyTo"] = serde_json::json!(reply_to(v)?);
            }
            if let Some(v) = body.get("textSignature") {
                identity["textSignature"] = serde_json::json!(identity_text(
                    v,
                    "textSignature",
                    SIGNATURE_MAX_BYTES,
                    false
                )?);
            }
            if let Some(v) = body.get("htmlSignature") {
                identity["htmlSignature"] = serde_json::json!(sanitize_signature_html(
                    &identity_text(v, "htmlSignature", SIGNATURE_MAX_BYTES, false)?
                ));
            }
            match is_default(body)? {
                Some(true) => {
                    for other in &mut list {
                        other["isDefault"] = serde_json::json!(false);
                    }
                    identity["isDefault"] = serde_json::json!(true);
                }
                Some(false) if identity["isDefault"] == true => {
                    return Err(xpanel_err(
                        ErrorCode::Validation,
                        "make another identity the default first",
                    ));
                }
                _ => {}
            }
            list[at] = identity.clone();
            identity
        }
        "webmail.identities.delete" => {
            let at =
                position.ok_or_else(|| xpanel_err(ErrorCode::NotFound, "identity not found"))?;
            let removed = list.remove(at);
            if removed["isDefault"] == true
                && let Some(first) = list.first_mut()
            {
                first["isDefault"] = serde_json::json!(true);
            }
            removed
        }
        _ => unreachable!(),
    };
    atomic_write_json(&path, &list, 0o640)?;
    if read_identities(ctx)? != list {
        return Err(xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            "the identity change could not be read back; review it before retrying",
            &[("verificationRequired", serde_json::json!(true))],
        ));
    }
    if op == "webmail.identities.delete" {
        return Ok(serde_json::json!({ "ok": true, "id": saved["id"] }));
    }
    Ok(serde_json::json!({ "identity": project_identity(&saved) }))
}

const CONTACTS_PER_MAILBOX_MAX: usize = 10_000;
pub(crate) const CONTACT_GROUPS_PER_MAILBOX_MAX: usize = 256;
pub(crate) const CONTACT_GROUPS_PER_CONTACT_MAX: usize = 32;

pub(crate) fn is_forbidden_group_char(ch: char) -> bool {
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

pub(crate) fn normalize_contact_group_name(raw: &str) -> Result<String> {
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

/// A new contact record from a create or import body; the id is new and the groups are checked.
pub(crate) fn contact_entry(mailbox: &str, body: &serde_json::Value) -> Result<serde_json::Value> {
    let text = |k: &str, max: usize| -> Result<String> {
        let v = body.get(k).and_then(|v| v.as_str()).unwrap_or("").trim();
        if v.chars().count() > max || v.chars().any(char::is_control) {
            return Err(xpanel_err(
                ErrorCode::Validation,
                format!("{k} must be one line of at most {max} characters"),
            ));
        }
        Ok(v.to_owned())
    };
    let full_name = ["fullName", "displayName", "name"]
        .iter()
        .find(|k| body.get(**k).is_some_and(|v| v.is_string()))
        .map_or(Ok(String::new()), |k| text(k, 256))?;
    let group_single = body.get("group").and_then(|v| v.as_str());
    let mut groups: Vec<String> = Vec::new();
    if let Some(arr) = body.get("groups").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(s) = item.as_str() {
                let g = normalize_contact_group_name(s)?;
                if !groups.contains(&g) {
                    groups.push(g);
                }
            }
        }
    } else if let Some(g) = group_single.filter(|s| !s.trim().is_empty()) {
        groups.push(normalize_contact_group_name(g)?);
    }
    if groups.len() > CONTACT_GROUPS_PER_CONTACT_MAX {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "a contact belongs to at most 32 groups",
        ));
    }
    Ok(serde_json::json!({
        "id": Uuid::new_v4().to_string(),
        "owner": mailbox,
        "fullName": full_name,
        "displayName": full_name,
        "email": text("email", 254)?,
        "phone": text("phone", 64)?,
        "organization": text("organization", 256)?,
        "title": text("title", 256)?,
        "groups": groups,
        "createdAt": now_iso_utc(),
    }))
}

/// A contact says who it is: without one of these no list or search can show it.
fn assert_contact_has_content(contact: &serde_json::Value) -> Result<()> {
    let filled = |k: &&str| contact[*k].as_str().is_some_and(|v| !v.is_empty());
    if ["fullName", "email", "phone", "organization"]
        .iter()
        .any(filled)
    {
        return Ok(());
    }
    Err(xpanel_err(
        ErrorCode::Validation,
        "a contact needs a name, an email address, a phone number or an organization",
    ))
}

const CONTACTS_IMPORT_MAX_BYTES: usize = 1024 * 1024;

/// Each `BEGIN:VCARD` ... `END:VCARD` block of an import text.
fn find_contact<'a>(
    contacts: &'a [serde_json::Value],
    payload: &serde_json::Value,
) -> Result<&'a serde_json::Value> {
    let id = payload.get("id").and_then(|v| v.as_str()).unwrap_or("");
    contacts
        .iter()
        .find(|c| c["id"] == id)
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "contact not found"))
}

/// The mailbox's address book and the contacts shared with it, as the DAV server holds them.
async fn open_contacts(
    store: &FileDesiredStateStore,
    ctx: &ResolvedMailbox,
    peers: &[crate::mail_calendar::Session],
) -> Result<crate::mail_contacts::Book> {
    crate::mail_contacts::Book::open(crate::mail_calendar::mailbox_session(store, ctx)?, peers)
        .await
}

/// The address book as the DAV server holds it now, read again after a change.
async fn reopened_contacts(
    store: &FileDesiredStateStore,
    ctx: &ResolvedMailbox,
    peers: &[crate::mail_calendar::Session],
) -> Result<Vec<serde_json::Value>> {
    Ok(open_contacts(store, ctx, peers).await?.contacts())
}

fn contact_changed() -> xpanel_core::XpanelError {
    xpanel_err_detail(
        ErrorCode::Conflict,
        "the contact changed since it was read; reload it",
        &[("stateChanged", serde_json::json!(false))],
    )
}

fn contact_unverified() -> xpanel_core::XpanelError {
    xpanel_err_detail(
        ErrorCode::ServiceUnavailable,
        "the contact change could not be read back; review the address book before retrying",
        &[
            ("stateChanged", serde_json::json!(true)),
            ("verificationRequired", serde_json::json!(true)),
        ],
    )
}

async fn handle_contacts(
    store: &FileDesiredStateStore,
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let peers = crate::mail_calendar::account_sessions(store, &ctx.account)?;
    let mut book = open_contacts(store, ctx, &peers).await?;
    let mut contacts = book.contacts();
    let shared: Vec<serde_json::Value> = book.shared().iter().map(|c| c.record.clone()).collect();
    let body = payload.get("body").unwrap_or(payload);
    match op {
        // Each row carries the revision update and delete check.
        "webmail.contacts.list" => Ok(serde_json::json!({
            "contacts": contacts
                .iter()
                .chain(&shared)
                .map(|c| project_contact_record(&ctx.email, c))
                .collect::<Vec<_>>(),
        })),
        "webmail.contacts.create" => {
            if contacts.len() >= CONTACTS_PER_MAILBOX_MAX {
                return Err(xpanel_err(
                    ErrorCode::LimitExceeded,
                    "the mailbox holds the most contacts it may",
                ));
            }
            let entry = contact_entry(&ctx.email, body)?;
            assert_contact_has_content(&entry)?;
            contacts.push(entry.clone());
            book.save(&contacts).await?;
            Ok(serde_json::json!({
                "contact": project_contact_record(&ctx.email, &entry),
                "id": entry["id"],
                "displayName": entry["displayName"],
                "email": entry["email"],
                "phone": entry["phone"],
                "group": entry["groups"].get(0).cloned().unwrap_or(serde_json::Value::Null),
                "createdAt": entry["createdAt"],
            }))
        }
        "webmail.contacts.import" => {
            let text = body
                .get("vcard")
                .and_then(|v| v.as_str())
                .filter(|t| !t.trim().is_empty() && t.len() <= CONTACTS_IMPORT_MAX_BYTES)
                .ok_or_else(|| {
                    xpanel_err(
                        ErrorCode::Validation,
                        "vcard must hold vCard text of at most 1 MB",
                    )
                })?;
            let cards = split_vcards(text);
            if cards.is_empty() {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    "the text holds no vCard (BEGIN:VCARD ... END:VCARD)",
                ));
            }
            if contacts.len() + cards.len() > CONTACTS_PER_MAILBOX_MAX {
                return Err(xpanel_err(
                    ErrorCode::LimitExceeded,
                    "the import would exceed the mailbox contact limit",
                ));
            }
            let mut imported = Vec::new();
            for card in &cards {
                let parsed =
                    crate::mail_contacts::parse_card(card, "import.vcf").ok_or_else(|| {
                        xpanel_err(ErrorCode::Validation, "a card in the text is not a vCard")
                    })?;
                let mut entry = contact_entry(&ctx.email, &parsed)?;
                // What the panel does not show of a card, such as a second address, stays in it.
                entry["vcard"] = parsed["vcard"].clone();
                imported.push(entry);
            }
            contacts.extend(imported.iter().cloned());
            book.save(&contacts).await?;
            let saved = reopened_contacts(store, ctx, &peers).await?;
            let ids: BTreeSet<&str> = saved.iter().filter_map(|c| c["id"].as_str()).collect();
            if imported
                .iter()
                .any(|c| !c["id"].as_str().is_some_and(|id| ids.contains(id)))
            {
                return Err(contact_unverified());
            }
            Ok(serde_json::json!({
                "contacts": imported
                    .iter()
                    .map(|c| project_contact_record(&ctx.email, c))
                    .collect::<Vec<_>>(),
                "importedCount": imported.len(),
            }))
        }
        "webmail.contacts.read" => {
            let contact =
                find_contact(&contacts, payload).or_else(|_| find_contact(&shared, payload))?;
            Ok(serde_json::json!({ "contact": project_contact_record(&ctx.email, contact) }))
        }
        "webmail.contacts.export" => match payload.get("id").and_then(|v| v.as_str()) {
            Some(_) => {
                let contact =
                    find_contact(&contacts, payload).or_else(|_| find_contact(&shared, payload))?;
                Ok(serde_json::json!({
                    "contactId": contact["id"],
                    "vcard": crate::mail_contacts::render_card(contact, contact["vcard"].as_str()),
                }))
            }
            None => Ok(serde_json::json!({
                "vcard": contacts
                    .iter()
                    .map(|c| crate::mail_contacts::render_card(c, c["vcard"].as_str()))
                    .collect::<String>(),
                "count": contacts.len(),
            })),
        },
        "webmail.contacts.share" | "webmail.contacts.unshare" => {
            if find_contact(&contacts, payload).is_err() && find_contact(&shared, payload).is_ok() {
                return Err(xpanel_err(
                    ErrorCode::Forbidden,
                    "only the contact owner may change its sharing",
                ));
            }
            let mut current = find_contact(&contacts, payload)?.clone();
            let expected = body.get("expectedRevision").and_then(|v| v.as_str());
            if expected != Some(contact_revision_hex(&current).as_str()) {
                return Err(contact_changed());
            }
            let id = current["id"].as_str().unwrap_or("").to_owned();
            current["shares"] = serde_json::json!(
                book.share(
                    &id,
                    body,
                    op == "webmail.contacts.unshare",
                    &peers,
                    &ctx.account.account.id,
                    &now_iso_utc(),
                )
                .await?
            );
            Ok(serde_json::json!({ "contact": project_contact_record(&ctx.email, &current) }))
        }
        "webmail.contacts.update" | "webmail.contacts.delete"
            if find_contact(&contacts, payload).is_err() =>
        {
            // a contact another mailbox shared: its grant decides, and only the owner deletes it
            let current = find_contact(&shared, payload)?.clone();
            if op == "webmail.contacts.delete" {
                return Err(xpanel_err(
                    ErrorCode::Forbidden,
                    "only the contact owner may delete a shared contact",
                ));
            }
            let id = current["id"].as_str().unwrap_or("").to_owned();
            if book
                .shared()
                .iter()
                .any(|c| c.record["id"] == id.as_str() && c.permission != "read-write")
            {
                return Err(xpanel_err(
                    ErrorCode::Forbidden,
                    "contact share is read-only",
                ));
            }
            let expected = body.get("expectedRevision").and_then(|v| v.as_str());
            if expected != Some(contact_revision_hex(&current).as_str()) {
                return Err(contact_changed());
            }
            let fields = contact_entry(&ctx.email, body)?;
            let mut updated = current.clone();
            for key in ["fullName", "email", "phone", "organization", "title"] {
                if body.get(key).is_some() {
                    updated[key] = fields[key].clone();
                }
            }
            updated["displayName"] = updated["fullName"].clone();
            assert_contact_has_content(&updated)?;
            book.save_shared(&updated).await?;
            let revision = contact_revision_hex(&updated);
            let saved = open_contacts(store, ctx, &peers).await?;
            let stored = saved
                .shared()
                .iter()
                .map(|c| &c.record)
                .find(|c| c["id"] == id.as_str() && contact_revision_hex(c) == revision)
                .ok_or_else(contact_unverified)?;
            Ok(serde_json::json!({ "contact": project_contact_record(&ctx.email, stored) }))
        }
        "webmail.contacts.update" | "webmail.contacts.delete" => {
            let current = find_contact(&contacts, payload)?.clone();
            let expected = body.get("expectedRevision").and_then(|v| v.as_str());
            if expected != Some(contact_revision_hex(&current).as_str()) {
                return Err(contact_changed());
            }
            let id = current["id"].as_str().unwrap_or("").to_owned();
            if op == "webmail.contacts.delete" {
                contacts.retain(|c| c["id"] != id.as_str());
                book.save(&contacts).await?;
                if reopened_contacts(store, ctx, &peers)
                    .await?
                    .iter()
                    .any(|c| c["id"] == id.as_str())
                {
                    return Err(contact_unverified());
                }
                return Ok(serde_json::json!({ "ok": true, "id": id }));
            }
            let fields = contact_entry(&ctx.email, body)?;
            let mut updated = current.clone();
            for key in ["fullName", "email", "phone", "organization", "title"] {
                if body.get(key).is_some() {
                    updated[key] = fields[key].clone();
                }
            }
            updated["displayName"] = updated["fullName"].clone();
            assert_contact_has_content(&updated)?;
            for c in &mut contacts {
                if c["id"] == id.as_str() {
                    *c = updated.clone();
                }
            }
            book.save(&contacts).await?;
            let revision = contact_revision_hex(&updated);
            let saved = reopened_contacts(store, ctx, &peers).await?;
            let stored = saved
                .iter()
                .find(|c| c["id"] == id.as_str() && contact_revision_hex(c) == revision)
                .ok_or_else(contact_unverified)?;
            Ok(serde_json::json!({ "contact": project_contact_record(&ctx.email, stored) }))
        }
        "webmail.contact_groups" => {
            let mut groups: Vec<serde_json::Value> = book.groups();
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
                    book.save(&contacts).await?;
                }
                book.save_groups(&groups).await?;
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
            let groups_doc: Vec<serde_json::Value> = book.groups();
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
            book.save(&contacts).await?;
            Ok(serde_json::json!({
                "contact": project_contact_record(&ctx.email, &contacts[idx]),
            }))
        }
        "webmail.contact_groups.rename" => {
            let current_name = normalize_contact_group_name(
                payload.get("name").and_then(|v| v.as_str()).unwrap_or(""),
            )?;
            let mut groups_doc: Vec<serde_json::Value> = book.groups();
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
            book.save(&contacts).await?;
            book.save_groups(&groups_doc).await?;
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
            let mut groups_doc: Vec<serde_json::Value> = book.groups();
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
                book.save(&contacts).await?;
            }
            book.save_groups(&groups_doc).await?;
            Ok(serde_json::json!({
                "deletedGroup": group_name,
                "deleted": true,
            }))
        }
        _ => unreachable!(),
    }
}

const DAV_PORT: u16 = 2080;
const INSTRUCTIONS_PER_HOUR: usize = 5;

/// Where the mailbox's calendars and contacts are served: its own domain when that name serves
/// DAV, else the account's first served name. Every field is null when no name serves DAV.
fn build_dav_config(
    store: &FileDesiredStateStore,
    ctx: &ResolvedMailbox,
) -> Result<serde_json::Value> {
    let snapshot = store.read_snapshot()?;
    let principal_id = crate::mail_calendar::mailbox_session(store, ctx)?.principal;
    let names = crate::compiler::account_dav_names(&snapshot, &ctx.account);
    let server = names
        .iter()
        .find(|n| n.eq_ignore_ascii_case(&ctx.domain))
        .or(names.first())
        .cloned();
    let principal = server
        .as_ref()
        .map(|s| format!("https://{s}:{DAV_PORT}/{principal_id}/"));
    Ok(serde_json::json!({
        "mailbox": ctx.email,
        "port": DAV_PORT,
        "kind": "mailbox",
        "login": ctx.email,
        "server": server,
        "principal": principal,
        "calendar": principal.as_ref().map(|p| format!("{p}calendar/")),
        "addressBook": principal.as_ref().map(|p| format!("{p}addressbook/")),
        "profile": server.as_ref().map(|_| "/api/webmail/dav-config/apple.mobileconfig"),
        "authentication": "basic-over-tls",
        "discovery": "srv-and-well-known",
    }))
}

fn profile_uuid(seed: &str) -> String {
    let h = sha256_hex(seed.as_bytes()).to_ascii_uppercase();
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

fn xml_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// An Apple configuration profile with the mailbox's CalDAV and CardDAV accounts.
pub fn render_dav_mobileconfig(login: &str, host: &str, principal: &str) -> String {
    let (login, host, principal) = (xml_text(login), xml_text(host), xml_text(principal));
    let id = format!(
        "xpanel.dav.{}",
        &sha256_hex(format!("{login}\0{host}").as_bytes())[..32]
    );
    let payload = |kind: &str| {
        let lower = kind.to_ascii_lowercase();
        format!(
            "    <dict>\n      <key>{kind}AccountDescription</key><string>{login}</string>\n      <key>{kind}HostName</key><string>{host}</string>\n      <key>{kind}Port</key><integer>{DAV_PORT}</integer>\n      <key>{kind}PrincipalURL</key><string>{principal}</string>\n      <key>{kind}UseSSL</key><true/>\n      <key>{kind}Username</key><string>{login}</string>\n      <key>PayloadDisplayName</key><string>{kind}: {login}</string>\n      <key>PayloadIdentifier</key><string>{id}.{lower}</string>\n      <key>PayloadType</key><string>com.apple.{lower}.account</string>\n      <key>PayloadUUID</key><string>{}</string>\n      <key>PayloadVersion</key><integer>1</integer>\n    </dict>\n",
            profile_uuid(&format!("dav-{lower}\0{login}\0{host}"))
        )
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>PayloadContent</key>\n  <array>\n{}{}  </array>\n  <key>PayloadDisplayName</key><string>Calendars and contacts: {login}</string>\n  <key>PayloadIdentifier</key><string>{id}</string>\n  <key>PayloadType</key><string>Configuration</string>\n  <key>PayloadUUID</key><string>{}</string>\n  <key>PayloadVersion</key><integer>1</integer>\n</dict>\n</plist>\n",
        payload("CalDAV"),
        payload("CardDAV"),
        profile_uuid(&format!("dav-profile\0{login}\0{host}"))
    )
}

/// The DAV profile of the mailbox, when a name serves its calendars and contacts.
pub fn mailbox_dav_mobileconfig(
    store: &FileDesiredStateStore,
    ctx: &ResolvedMailbox,
) -> Result<String> {
    let config = build_dav_config(store, ctx)?;
    match (config["server"].as_str(), config["principal"].as_str()) {
        (Some(server), Some(principal)) => {
            Ok(render_dav_mobileconfig(&ctx.email, server, principal))
        }
        _ => Err(no_dav_name()),
    }
}

fn no_dav_name() -> XpanelError {
    crate::error::host_gated(
        "no domain of this account has a certificate that serves calendars and contacts",
    )
}

/// The DAV profile of one login of the account: a mailbox by its id, or `main`, the account itself.
pub fn account_dav_mobileconfig(
    store: &FileDesiredStateStore,
    account: &AccountRecord,
    principal: &str,
) -> Result<String> {
    let snapshot = store.read_snapshot()?;
    let username = account.account.username.as_str();
    if principal != "main" {
        let mut users = snapshot.service_users.iter();
        let mailbox = users
            .find(|u| u.account_id == account.account.id && u.services.email && u.id == principal)
            .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "mailbox not found"))?;
        let none = serde_json::json!({});
        let ctx = resolve_mailbox_context(store, &none, Some(username), Some(&mailbox.login))?;
        return mailbox_dav_mobileconfig(store, &ctx);
    }
    let names = crate::compiler::account_dav_names(&snapshot, account);
    let server = names.first().ok_or_else(no_dav_name)?;
    let principal = format!("https://{server}:{DAV_PORT}/main/");
    Ok(render_dav_mobileconfig(username, server, &principal))
}

/// The fixed mail client settings for the mailbox; no password and no caller text.
/// `sending` is the state [`crate::mail_certificate::client_access`] gives.
pub fn client_instructions(mailbox: &str, hostname: &str, sending: &str) -> (String, String) {
    let mut lines = vec![
        "Use these settings in your mail client.".to_owned(),
        String::new(),
        format!("Username: {mailbox}"),
        "Password: your mailbox password".to_owned(),
        format!("Incoming mail (IMAP): {hostname}, port 993, SSL/TLS"),
        format!("Outgoing mail (SMTP): {hostname}, port 465, SSL/TLS"),
    ];
    if sending == "closed" {
        lines.push(String::new());
        lines.push(
            "Outgoing mail is not open on this server yet, so a mail client can only receive. Until then, send from the webmail pages."
                .to_owned(),
        );
    }
    (
        format!("{INSTRUCTIONS_SUBJECT}{mailbox}"),
        lines.join("\n") + "\n",
    )
}

/// Sends the settings to one address through the local mail server, at most five times an hour.
async fn send_client_instructions(
    executor: &LinuxHostExecutor,
    ctx: &ResolvedMailbox,
    (subject, text): (String, String),
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let body = payload.get("body").unwrap_or(&serde_json::Value::Null);
    let to = body
        .get("email")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| crate::mail_messages::is_address(s))
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "email must be one email address"))?;
    let log = ctx.state_dir.join("instructions-sent.json");
    let now = now_unix_secs();
    let mut sent: Vec<u64> = read_json_if_exists(&log)?.unwrap_or_default();
    sent.retain(|at| now.saturating_sub(*at) < 3600);
    if sent.len() >= INSTRUCTIONS_PER_HOUR {
        return Err(xpanel_err_detail(
            ErrorCode::LimitExceeded,
            "at most 5 instruction messages can be sent per hour",
            &[("stateChanged", serde_json::json!(false))],
        ));
    }
    let message_id = crate::mail_messages::send_plain(executor, ctx, &to, &subject, &text).await?;
    sent.push(now);
    atomic_write_json(&log, &sent, 0o640)?;
    Ok(serde_json::json!({ "sent": true, "email": to, "messageId": message_id }))
}

/// The server name in the settings of the mailbox.
pub(crate) fn client_host_of(
    store: &FileDesiredStateStore,
    ctx: &ResolvedMailbox,
) -> Result<String> {
    let host = crate::mail_certificate::client_host(store, &ctx.domain)?;
    Ok(host.unwrap_or_else(|| format!("mail.{}", ctx.domain)))
}

async fn handle_mailbox_connect_devices(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let (host, sending) =
        crate::mail_certificate::client_access(executor, store, &ctx.domain).await?;
    let host = host.unwrap_or_else(|| format!("mail.{}", ctx.domain));
    if op == "webmail.connect_devices.send_instructions" {
        let state = sending["state"].as_str().unwrap_or_default();
        let message = client_instructions(&ctx.email, &host, state);
        return send_client_instructions(executor, ctx, message, payload).await;
    }
    Ok(serde_json::json!({
        "mailbox": ctx.email,
        "email": ctx.email,
        "username": ctx.email,
        "hostname": host,
        "sending": sending,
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
    }))
}

const CONNECT_DEVICES_PATH: &str = "/api/account/email/connect-devices";
const INSTRUCTIONS_SUBJECT: &str = "Mail client settings for ";

/// The saved server hostname, when it is a full name.
pub(crate) fn mail_client_hostname(store: &FileDesiredStateStore) -> Option<String> {
    store
        .get_server_settings()
        .ok()
        .flatten()
        .map(|s| s.hostname.trim().trim_end_matches('.').to_ascii_lowercase())
        .filter(|h| is_valid_domain_name(h).is_ok())
}

/// The account's email logins, lowercased and sorted.
fn account_mailboxes(store: &FileDesiredStateStore, account_id: &str) -> Result<Vec<String>> {
    let mut out: Vec<String> = store
        .read_snapshot()?
        .service_users
        .into_iter()
        .filter(|u| u.account_id == account_id && u.services.email)
        .map(|u| u.login.trim().to_ascii_lowercase())
        .collect();
    out.sort();
    Ok(out)
}

/// Client settings for one mailbox, from saved configuration; no password is ever part of it.
/// `sending` tells whether mail programs outside this server can send now.
pub fn connect_devices_view(
    username: &str,
    mailboxes: &[String],
    mailbox: Option<&str>,
    hostname: Option<&str>,
    sending: serde_json::Value,
) -> serde_json::Value {
    let downloads = match (mailbox, hostname) {
        (Some(m), Some(_)) => {
            let q = format!("?mailbox={}", urlencoding_component(m));
            serde_json::json!([
                { "kind": "autoconfig", "path": format!("{CONNECT_DEVICES_PATH}/autoconfig.xml{q}"),
                  "filename": "config-v1.1.xml", "contentType": "application/xml; charset=utf-8" },
                { "kind": "apple", "path": format!("{CONNECT_DEVICES_PATH}/apple.mobileconfig{q}"),
                  "filename": "mail-account.mobileconfig", "contentType": "application/x-apple-aspen-config" },
            ])
        }
        _ => serde_json::json!([]),
    };
    serde_json::json!({
        "context": { "username": username, "mailboxes": mailboxes },
        "mailbox": mailbox,
        "username": mailbox,
        "hostname": hostname,
        "incoming": [
            { "protocol": "imap", "port": 993, "security": "implicit-tls" },
            { "protocol": "imap", "port": 143, "security": "starttls" },
        ],
        "outgoing": [
            { "protocol": "smtp", "port": 465, "security": "implicit-tls" },
            { "protocol": "smtp", "port": 587, "security": "starttls" },
        ],
        "pop3": "not-offered",
        "authentication": "password",
        "passwordIncluded": false,
        "sending": sending,
        "downloads": downloads,
    })
}

fn urlencoding_component(v: &str) -> String {
    v.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// The fixed instructions mail for one mailbox; `to` must be one of the account's own mailboxes
/// or its contact address, so this route can never carry a caller's message to a stranger. `sender`
/// is the host name of this server.
pub fn connect_devices_instructions(
    mailbox: &str,
    hostname: &str,
    sending: &str,
    sender: &str,
    to: &str,
    allowed: &[String],
) -> Result<(Vec<String>, String)> {
    let to = to.trim().to_ascii_lowercase();
    if !allowed.iter().any(|a| a.eq_ignore_ascii_case(&to)) {
        return Err(xpanel_err_detail(
            ErrorCode::Forbidden,
            "instructions go only to one of this account's mailboxes or its contact address",
            &[("stateChanged", serde_json::json!(false))],
        ));
    }
    let (subject, text) = client_instructions(mailbox, hostname, sending);
    crate::schedulers::mail_message("xPanel", &format!("xpanel@{sender}"), &to, &subject, &text)
}

async fn handle_account_connect_devices(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    account: &AccountRecord,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let refuse = |code, msg: &str| {
        xpanel_err_detail(code, msg, &[("stateChanged", serde_json::json!(false))])
    };
    let mailboxes = account_mailboxes(store, &account.account.id)?;
    let domain_of = |mailbox: &str| {
        let parts = mailbox.split_once('@');
        parts.map_or_else(String::new, |(_, domain)| domain.to_owned())
    };
    let owned = |raw: &str| {
        let m = raw.trim().to_ascii_lowercase();
        mailboxes
            .contains(&m)
            .then_some(m)
            .ok_or_else(|| refuse(ErrorCode::NotFound, "mailbox not found"))
    };
    if op == "account.email.connect_devices" {
        let mailbox = match payload.get("mailbox").and_then(|v| v.as_str()) {
            Some(raw) => Some(owned(raw)?),
            None => mailboxes.first().cloned(),
        };
        let (hostname, sending) = match &mailbox {
            Some(mailbox) => {
                let domain = domain_of(mailbox);
                crate::mail_certificate::client_access(executor, store, &domain).await?
            }
            None => (mail_client_hostname(store), serde_json::Value::Null),
        };
        return Ok(connect_devices_view(
            &account.account.username,
            &mailboxes,
            mailbox.as_deref(),
            hostname.as_deref(),
            sending,
        ));
    }
    let body = &payload["body"];
    let keys = body.as_object().map(|o| o.len()).unwrap_or(0);
    let (Some(raw), Some(to)) = (body["mailbox"].as_str(), body["email"].as_str()) else {
        return Err(refuse(
            ErrorCode::Validation,
            "a JSON body with mailbox and email is required",
        ));
    };
    if keys != 2 {
        return Err(refuse(
            ErrorCode::Validation,
            "a JSON body with mailbox and email is required",
        ));
    }
    let mailbox = owned(raw)?;
    let Some(sender) = mail_client_hostname(store) else {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "the server hostname has not been saved, so no instructions can be sent",
            &[
                ("stateChanged", serde_json::json!(false)),
                ("reason", serde_json::json!("hostname_unavailable")),
            ],
        ));
    };
    let mut allowed = mailboxes.clone();
    allowed.push(account.account.contact_email.trim().to_ascii_lowercase());
    let domain = domain_of(&mailbox);
    let (hostname, sending) =
        crate::mail_certificate::client_access(executor, store, &domain).await?;
    let hostname = hostname.unwrap_or_else(|| sender.clone());
    let state = sending["state"].as_str().unwrap_or_default();
    let message = connect_devices_instructions(&mailbox, &hostname, state, &sender, to, &allowed)?;
    if !Path::new(crate::schedulers::SENDMAIL).exists() {
        return Err(crate::error::host_gated(
            "the local mail server is not installed, so instructions cannot be sent",
        ));
    }
    crate::schedulers::deliver(executor, message).await?;
    Ok(serde_json::json!({
        "sent": true,
        "mailbox": mailbox,
        "to": to.trim().to_ascii_lowercase(),
        "submissionStatus": "accepted_by_mta",
    }))
}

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

/// `/api/webmail/disk-usage`: storage per folder, and cleanups of the messages the page selected.
async fn handle_disk_usage(
    executor: &LinuxHostExecutor,
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    use crate::mail_messages::{
        ACTION_MAX, cleanup_apply, cleanup_preview, criteria_query, folder_name, usage,
    };
    let dovecot = Dovecot::new(executor, ctx);
    if op == "webmail.disk_usage.read" {
        return usage(&dovecot, ctx).await;
    }
    let src = ["query", "body"]
        .iter()
        .find_map(|k| payload.get(*k).filter(|v| v.is_object()))
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "a cleanup request is required"))?;
    let folder = folder_name(src.get("folder").and_then(|v| v.as_str()).unwrap_or(""))?;
    let criteria = parse_cleanup_criteria(src, true)?;
    let query = criteria_query(
        criteria.older_than_days,
        criteria.larger_than_mb,
        criteria.seen == Some(true),
    );
    if op == "webmail.disk_usage.preview" {
        let mut shown = serde_json::Map::new();
        if let Some(d) = criteria.older_than_days {
            shown.insert("olderThanDays".into(), serde_json::json!(d));
        }
        if let Some(m) = criteria.larger_than_mb {
            shown.insert("largerThanMb".into(), serde_json::json!(m));
        }
        if criteria.seen == Some(true) {
            shown.insert("seen".into(), serde_json::json!(true));
        }
        return cleanup_preview(&dovecot, ctx, &folder, &query, shown.into()).await;
    }
    let purge = op == "webmail.disk_usage.purge";
    if purge != (folder == "Trash") {
        return Err(xpanel_err(
            ErrorCode::Validation,
            if purge {
                "permanent deletion is available only in Trash"
            } else {
                "messages in Trash are removed with permanent deletion"
            },
        ));
    }
    let validity = src
        .get("uidValidity")
        .and_then(|v| v.as_u64())
        .and_then(|v| u32::try_from(v).ok())
        .filter(|v| *v > 0)
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "uidValidity must be a positive integer",
            )
        })?;
    let uids: Vec<u32> = src
        .get("uids")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .map(|u| {
                    u.as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                        .filter(|n| *n > 0)
                })
                .collect::<Option<Vec<u32>>>()
        })
        .unwrap_or(None)
        .filter(|u| !u.is_empty() && u.len() <= ACTION_MAX)
        .filter(|u| u.iter().collect::<BTreeSet<_>>().len() == u.len())
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "uids must list 1 to 5000 distinct messages from the preview",
            )
        })?;
    cleanup_apply(&dovecot, &folder, validity, &uids, &query, purge).await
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

/// Sieve `execute` during delivery: the extprograms plugin and the compiler that checks scripts.
pub fn sieve_execute_host_ready() -> bool {
    Path::new("/usr/bin/sievec").is_file()
        && BOXTRAPPER_PLUGINS.iter().any(|p| Path::new(p).exists())
}

fn sieve_extprograms_ready(binary: &str) -> bool {
    BOXTRAPPER_PLUGINS.iter().any(|p| Path::new(p).exists()) && Path::new(binary).exists()
}

fn boxtrapper_config_path(state_root: &Path, ctx: &ResolvedMailbox) -> PathBuf {
    state_root.join(xpanel_state::paths::account_mailbox_boxtrapper(
        &ctx.account.account.username,
        &ctx.domain,
        &ctx.email,
    ))
}

pub fn boxtrapper_store_path(home: &str, domain: &str, local_part: &str) -> String {
    format!("{home}/mail/{domain}/{local_part}/boxtrapper")
}

pub fn boxtrapper_script_path(domain: &str, local_part: &str) -> String {
    format!("{MAILX_SIEVE_DIR}/{domain}/{local_part}.boxtrapper.sieve")
}

pub use xpanel_os::mail_routing::list_gate_address;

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

/// What the delivery program reads. A notice without its own text gets the one the page shows as
/// the default: the program refuses an incomplete file, and mail then skips the hold.
pub(crate) fn boxtrapper_rules(
    mailbox: &str,
    store: &str,
    config: &serde_json::Value,
) -> serde_json::Value {
    let standard = default_boxtrapper_config();
    let mut templates = default_boxtrapper_templates();
    for (name, text) in templates.as_object_mut().into_iter().flatten() {
        if let Some(own) = config["templates"].get(name).filter(|t| t.is_object()) {
            *text = own.clone();
        }
    }
    let field = |name: &str| config.get(name).unwrap_or(&standard[name]);
    serde_json::json!({
        "mailbox": mailbox,
        "store": store,
        "extraAddresses": field("extraAddresses"),
        "displayName": field("displayName"),
        "retentionDays": field("retentionDays"),
        "spamBypass": field("spamBypass"),
        "autoAllowSent": field("autoAllowSent"),
        "allowByAssociation": field("allowByAssociation"),
        "dailyNotices": 100,
        "templates": templates,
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
    let record_path = boxtrapper_config_path(store.root_dir(), ctx);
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
        "host": {
            "state": host_state,
            "ready": ready,
            "active": active,
        },
        "lists": lists,
        "listsRevision": lists_revision,
    }))
}

/// Where the settings of the mailbox a call names are saved, and the account that owns it.
pub(crate) fn boxtrapper_record(
    store: &FileDesiredStateStore,
    payload: &serde_json::Value,
) -> Result<(PathBuf, AccountRecord)> {
    let ctx = resolve_mailbox_context(store, payload, None, None)?;
    let path = boxtrapper_config_path(store.root_dir(), &ctx);
    Ok((path, ctx.account))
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
    let record_path = boxtrapper_config_path(store.root_dir(), ctx);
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
        // The line may have a longer letter where the prefix ends.
        if line.len() > prefix.len()
            && line
                .get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        {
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

    let (_, list_domain) = address
        .split_once('@')
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "a mailing list address is required"))?;
    let snap = store.read_snapshot()?;
    let domain_active = snap.domains.iter().any(|d| {
        d.account_id == ctx.account.account.id
            && !d.suspended
            && d.name.eq_ignore_ascii_case(list_domain)
    });
    let routing = xpanel_state::account_mail::read(store.root_dir())
        .ok()
        .flatten();
    let authorized_moderator = domain_active
        && routing
            .as_ref()
            .and_then(|r| r.mailing_lists.as_ref())
            .is_some_and(|lists| {
                lists.iter().any(|rec| {
                    rec.get("accountId").and_then(|v| v.as_str()) == Some(&ctx.account.account.id)
                        && rec
                            .get("address")
                            .and_then(|v| v.as_str())
                            .is_some_and(|a| a.eq_ignore_ascii_case(&address))
                        && xpanel_os::mail_routing::list_policy(rec.get("policy"))
                            .ok()
                            .and_then(|pol| {
                                pol.get("moderators").and_then(|m| m.as_array()).cloned()
                            })
                            .is_some_and(|mods| {
                                mods.iter().any(|m| {
                                    m.as_str()
                                        .is_some_and(|addr| addr.eq_ignore_ascii_case(&ctx.email))
                                })
                            })
                })
            });
    if !authorized_moderator {
        return Err(xpanel_err_detail(
            ErrorCode::NotFound,
            "mailing list not found",
            &[("stateChanged", serde_json::json!(false))],
        ));
    }

    execute_list_gate_call(executor, &ctx.account, &address, call.as_ref()).await
}

pub fn render_mobileconfig_xml(domain: &str, email: &str, host: &str) -> String {
    let (domain, email, host) = (xml_text(domain), xml_text(email), xml_text(host));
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
      <string>{host}</string>
      <key>IncomingMailServerPortNumber</key>
      <integer>993</integer>
      <key>IncomingMailServerUseSSL</key>
      <true/>
      <key>OutgoingMailServerHostName</key>
      <string>{host}</string>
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

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::{
        client_instructions, connect_devices_instructions, connect_devices_view, identity_revision,
        list_gate_address, render_dav_mobileconfig, render_mobileconfig_xml,
        sanitize_signature_html, split_vcards,
    };
    use crate::{FileDesiredStateStore, LinuxHostExecutor};
    use xpanel_core::ErrorCode;

    #[test]
    fn a_hold_covers_a_mailbox_its_domain_and_its_account() {
        let held =
            |holds: serde_json::Value| super::is_held(&holds, "ann@shop.test", "shop.test", 20001);
        for (holds, covered) in [
            (
                serde_json::json!({ "senders": ["ann@shop.test"], "uids": [] }),
                true,
            ),
            (
                serde_json::json!({ "senders": ["shop.test"], "uids": [] }),
                true,
            ),
            (serde_json::json!({ "senders": [], "uids": [20001] }), true),
            (
                serde_json::json!({ "senders": ["bob@shop.test"], "uids": [20002] }),
                false,
            ),
            (serde_json::Value::Null, false),
        ] {
            assert_eq!(held(holds.clone()), covered, "{holds}");
        }
    }

    #[test]
    fn only_a_deleted_mailbox_leaves_something_to_remove() {
        let (acc, gone) = (
            "11111111-1111-4111-8111-111111111111",
            "22222222-2222-4222-8222-222222222222",
        );
        let snapshot = |login: &str| -> crate::ports::StateSnapshot {
            serde_json::from_value(serde_json::json!({
                "accounts": [{ "id": acc, "username": "alice", "uid": 20001, "gid": 20001,
                    "home": "/home/alice", "primaryDomain": "shop.test", "status": "active",
                    "planId": "p", "contactEmail": "a@shop.test", "ipv4": "192.0.2.10",
                    "shell": "none", "createdAt": "2026-01-01T00:00:00.000Z" }],
                "serviceUsers": [{ "id": "33333333-3333-4333-8333-333333333333",
                    "accountId": acc, "domainId": "d", "login": login, "passwordHash": "x",
                    "services": { "email": true, "ftp": false, "webdisk": false },
                    "mailboxQuotaMb": 100, "ftpDir": "public_html" }],
            }))
            .unwrap()
        };
        let root = std::path::Path::new("/state");
        let ask = |login: &str, mailbox: &str, id: &str| {
            let body =
                serde_json::json!({ "accountId": acc, "mailbox": mailbox, "serviceUserId": id });
            super::mailbox_leftovers(snapshot(login), root, &body)
        };
        let (account, in_home, state) = ask("sales@shop.test", "Info@shop.test", gone).unwrap();
        assert_eq!(account.account.username, "alice");
        assert_eq!(
            in_home,
            [
                "mail/shop.test/info".to_owned(),
                format!(".caldav/collection-root/{gone}")
            ]
        );
        assert_eq!(state, super::mailbox_state_dir(root, acc, "info@shop.test"));
        // A mailbox that is there, was made again meanwhile, or is not an address keeps all of it.
        let kept = ask("info@shop.test", "info@shop.test", gone).unwrap_err();
        assert_eq!(kept.code, ErrorCode::Conflict);
        for (mailbox, id) in [
            ("../x@shop.test", gone),
            ("info@..", gone),
            ("info@shop.test", ".."),
        ] {
            assert_eq!(
                ask("sales@shop.test", mailbox, id).unwrap_err().code,
                ErrorCode::Validation,
                "{mailbox} {id}"
            );
        }
    }

    #[test]
    fn a_boxtrapper_rule_takes_letters_of_any_length() {
        for rule in ["abcdé", "from é*@a.test", "sübject"] {
            assert!(super::is_valid_boxtrapper_list_rule(rule), "{rule}");
        }
        assert!(!super::is_valid_boxtrapper_list_rule("two wörds"));
    }

    /// Mail of a stranger reached the inbox when the saved settings had no notice text of their own.
    #[test]
    fn default_boxtrapper_settings_hold_the_mail_of_a_stranger() {
        use xpanel_host_programs::{boxtrapper, sendmail};
        struct Sent(Vec<String>);
        impl sendmail::SendmailRunner for Sent {
            fn send(&mut self, args: &[String], _: sendmail::SendmailInput<'_>) -> bool {
                self.0.push(args.join(" "));
                true
            }
        }
        let dir = crate::test_dir::TestDir::new("xpanel-boxtrapper");
        let store = dir.join("boxtrapper").display().to_string();
        let mut own = super::default_boxtrapper_config();
        own["templates"]["deny"] = serde_json::json!({ "subject": "No", "body": "No mail\n" });
        let saved = super::boxtrapper_rules("info@a.test", &store, &own);
        assert_eq!(saved["templates"]["deny"]["subject"], "No");
        let rules = dir.join("rules.json");
        std::fs::write(&rules, saved.to_string()).unwrap();
        let mail = "From: ann@b.test\r\nTo: info@a.test\r\nSubject: Hello\r\n\r\nHi\r\n";
        let env = [("SENDER".to_owned(), "ann@b.test".to_owned())].into();
        let mut sent = Sent(Vec::new());
        let answer = boxtrapper::filter(
            &rules,
            &mut mail.as_bytes(),
            &env,
            &mut sent,
            time::OffsetDateTime::now_utc(),
        );
        assert_eq!(answer.unwrap(), "hold");
        assert_eq!(sent.0.len(), 1, "the sender is asked to confirm");
    }

    #[test]
    fn spf_and_dmarc_are_read_from_the_zone_that_holds_the_domain() {
        let snapshot: crate::ports::StateSnapshot = serde_json::from_value(serde_json::json!({
            "zones": [{ "id": "z", "name": "example.com", "records": [
                { "name": "@", "type": "TXT", "content": "\"v=spf1 a mx -all\"" },
                { "name": "_dmarc", "type": "TXT", "content": "v=DMARC1; p=quarantine" },
                { "name": "shop.example.com.", "type": "TXT", "content": "v=spf1 -all" },
            ]}],
        }))
        .unwrap();
        assert_eq!(
            super::spf_and_dmarc_published(&snapshot, "example.com"),
            Some(true)
        );
        // The subdomain has SPF but no DMARC record of its own.
        assert_eq!(
            super::spf_and_dmarc_published(&snapshot, "shop.example.com"),
            Some(false)
        );
        assert_eq!(
            super::spf_and_dmarc_published(&snapshot, "other.test"),
            None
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

    #[test]
    fn connect_devices_view_names_the_mailbox_and_its_server() {
        let boxes = vec!["info@a.test".to_owned(), "x+y@a.test".to_owned()];
        let sending = serde_json::json!({ "state": "closed", "missingName": "mail.a.test" });
        let host = Some("host.a.test");
        let v = connect_devices_view("alice", &boxes, Some("x+y@a.test"), host, sending.clone());
        assert_eq!(v["sending"], sending);
        assert_eq!(v["mailbox"], "x+y@a.test");
        assert_eq!(v["username"], "x+y@a.test");
        assert_eq!(v["hostname"], "host.a.test");
        assert_eq!(v["context"]["mailboxes"], serde_json::json!(boxes));
        assert_eq!(
            v["incoming"][0],
            serde_json::json!({ "protocol": "imap", "port": 993, "security": "implicit-tls" })
        );
        assert_eq!(v["outgoing"][0]["port"], 465);
        assert_eq!(
            v["downloads"][0]["path"],
            "/api/account/email/connect-devices/autoconfig.xml?mailbox=x%2By%40a.test"
        );
        assert_eq!(v["downloads"][1]["kind"], "apple");
        // Without a saved hostname no setup file can name the server.
        let v = connect_devices_view("alice", &boxes, Some("info@a.test"), None, sending);
        assert_eq!(v["downloads"], serde_json::json!([]));
        assert_eq!(v["hostname"], serde_json::Value::Null);
    }

    #[tokio::test]
    async fn the_calendar_profile_of_an_account_is_that_of_the_chosen_login() {
        const ALICE: &str = "11111111-1111-4111-8111-111111111111";
        let dir = crate::test_dir::TestDir::new("xpanel-dav-profile");
        let (state, _db) = crate::routes::tests::test_state(&dir);
        crate::routes::tests::test_domains(&dir, &["s000.test".to_owned()]);
        let mailbox = serde_json::from_value(serde_json::json!({
            "accountId": ALICE, "login": "info@s000.test",
            "passwordHash": format!("$6$salt$salt${}", "a".repeat(86)),
            "services": { "email": true, "ftp": false, "webdisk": false },
            "mailboxQuotaMb": 100, "ftpDir": "public_html",
        }))
        .unwrap();
        let mailbox = crate::autossl::open_store(&state)
            .create_service_user(&mailbox, &xpanel_state::MutationOptions::default())
            .unwrap();
        let accounts = state.store.read_snapshot().unwrap().accounts;
        let account = accounts.iter().find(|a| a.account.id == ALICE).unwrap();
        let refused = |login: &str| {
            super::account_dav_mobileconfig(&state.store, account, login)
                .unwrap_err()
                .message
        };
        // No name of this account serves calendars: neither login gets a profile for mail instead.
        for login in ["main", &mailbox.id] {
            assert!(refused(login).contains("serves calendars"), "{login}");
        }
        assert_eq!(refused(ALICE), "mailbox not found");
    }

    #[test]
    fn instructions_go_only_to_the_accounts_own_addresses_in_a_fixed_text() {
        let allowed = vec!["info@a.test".to_owned(), "owner@b.test".to_owned()];
        let (argv, msg) = connect_devices_instructions(
            "info@a.test",
            "mail.a.test",
            "open",
            "host.test",
            " Owner@B.test ",
            &allowed,
        )
        .unwrap();
        assert_eq!(
            argv,
            [
                "/usr/sbin/sendmail",
                "-i",
                "-f",
                "xpanel@host.test",
                "--",
                "owner@b.test"
            ]
        );
        assert!(
            msg.contains("\nTo: <owner@b.test>\nSubject: Mail client settings for info@a.test\n")
        );
        assert!(msg.contains("Incoming mail (IMAP): mail.a.test, port 993, SSL/TLS"));
        assert!(!msg.to_ascii_lowercase().contains("password:  "));
        assert!(!msg.contains("not open"));
        let err = connect_devices_instructions(
            "info@a.test",
            "mail.a.test",
            "open",
            "host.test",
            "stranger@c.test",
            &allowed,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Forbidden);
    }

    #[test]
    fn identity_revision_matches_the_compose_page_digest() {
        let identity = serde_json::json!({
            "id": "0B6F7D4E-1C2A-4B3D-8E9F-0A1B2C3D4E5F", "mailbox": "a@x.test", "email": "a@x.test",
            "displayName": "Ann \"A\"", "replyTo": "a@x.test", "textSignature": "-- \nسلام",
            "htmlSignature": "<b>A</b>", "isDefault": true, "createdAt": "2026-12-16T00:00:00.000Z",
        });
        assert_eq!(
            identity_revision(&identity),
            "e51f5acf7e042f6872aa011c8049c4448c532b7109448b846c28c86ad1062d65"
        );
        // SVG animation can set a link's address after the clean: nothing of it may stay (RUSTSEC-2026-0716).
        let drawn = sanitize_signature_html(
            "<svg><a><set attributeName=\"href\" to=\"javascript:x()\"/><text>B</text></a></svg><math><set></math>",
        );
        for left in ["svg", "set", "javascript", "math"] {
            assert!(!drawn.contains(left), "{drawn}");
        }
        let clean = sanitize_signature_html("<b onclick=\"x()\">A</b><script>x()</script>");
        assert_eq!(clean, "<b>A</b>");
    }

    #[test]
    fn an_identity_sent_again_stays_one() {
        let dir = crate::test_dir::TestDir::new("xpanel-identities");
        let account = serde_json::json!({ "id": "a1", "username": "alice", "uid": 2001, "gid": 2001,
            "home": "/home/alice", "primaryDomain": "a.test", "planId": "p1", "ownerId": null,
            "status": "active", "suspendReason": null, "contactEmail": "a@a.test",
            "ipv4": "192.0.2.5", "shell": "none", "createdAt": "2026-01-01T00:00:00Z" });
        let ctx = super::ResolvedMailbox {
            account: serde_json::from_value(account).unwrap(),
            email: "a@a.test".into(),
            local_part: "a".into(),
            domain: "a.test".into(),
            maildir: dir.to_path_buf(),
            state_dir: dir.to_path_buf(),
            shared: Default::default(),
        };
        let create = |name: &str, html: &str| {
            let body = serde_json::json!({ "email": "a@a.test", "displayName": name, "htmlSignature": html });
            let payload = serde_json::json!({ "body": body });
            super::handle_identities(&ctx, "webmail.identities.create", &payload).unwrap()
        };
        create("Ann", "<b onclick=\"x()\">A</b>");
        create("Shop", "");
        let before = super::read_identities(&ctx).unwrap();
        create("Ann", "<b onclick=\"x()\">A</b>");
        let mut after = super::read_identities(&ctx).unwrap();
        after.sort_by_key(|i| i["displayName"].to_string());
        assert_eq!(after, before);
    }

    #[test]
    fn a_listed_contact_carries_the_revision_delete_checks() {
        let stored = serde_json::json!({
            "id": "c1", "fullName": "Ann", "email": "ann@x.test", "createdAt": "2026-12-16T00:00:00Z",
        });
        let row = super::project_contact_record("box@x.test", &stored);
        assert_eq!(row["revision"], super::contact_revision_hex(&stored));
        assert_eq!(row["owner"], "box@x.test");
    }

    #[test]
    fn a_contact_that_says_nothing_is_refused() {
        let check = |body: serde_json::Value| {
            super::assert_contact_has_content(&super::contact_entry("box@x.test", &body).unwrap())
        };
        let empty = check(serde_json::json!({})).unwrap_err();
        assert_eq!(empty.code, xpanel_core::ErrorCode::Validation);
        assert!(check(serde_json::json!({ "fullName": "  ", "groups": ["Work"] })).is_err());
        for key in ["fullName", "email", "phone", "organization"] {
            assert!(check(serde_json::json!({ key: "x" })).is_ok(), "{key}");
        }
    }

    #[test]
    fn vcard_imports_split_into_cards() {
        let text = "junk\nBEGIN:VCARD\r\nFN:Ann\r\nEND:VCARD\r\nBEGIN:VCARD\nFN:Bob\nEND:VCARD\n";
        let cards = split_vcards(text);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[1], "BEGIN:VCARD\r\nFN:Bob\r\nEND:VCARD\r\n");
        let parsed = crate::mail_contacts::parse_card(&cards[0], "import.vcf").unwrap();
        assert_eq!(parsed["fullName"], "Ann");
    }

    #[test]
    fn dav_profile_and_instructions_carry_no_secret() {
        let p = render_dav_mobileconfig("a@x.test", "x.test", "https://x.test:2080/p1/");
        assert!(
            p.contains("<key>CalDAVPrincipalURL</key><string>https://x.test:2080/p1/</string>")
        );
        assert!(p.contains("<key>CardDAVPort</key><integer>2080</integer>"));
        assert!(p.contains("com.apple.carddav.account"));
        let (subject, text) = client_instructions("a@x.test", "mail.x.test", "closed");
        assert_eq!(subject, "Mail client settings for a@x.test");
        assert!(text.contains("Password: your mailbox password"));
        assert!(text.contains("mail.x.test, port 993"));
        assert!(text.contains("Outgoing mail is not open on this server yet"));
        let mail_prof = render_mobileconfig_xml("a.test", "a&b<c>@a.test", "mail.a.test");
        assert!(mail_prof.contains("<string>a&amp;b&lt;c&gt;@a.test</string>"));
        assert!(!mail_prof.contains("<c>"));
    }

    #[tokio::test]
    async fn webmail_list_moderation_refuses_non_moderators_and_unknown_lists() {
        let dir = crate::test_dir::TestDir::new("xpanel-list-mod-authz");
        let store = FileDesiredStateStore::new(dir.to_path_buf());
        std::fs::create_dir_all(dir.join("accounts")).unwrap();
        std::fs::create_dir_all(dir.join("domains")).unwrap();
        std::fs::create_dir_all(dir.join("mail")).unwrap();
        let account = serde_json::json!({
            "id": "a1", "username": "alice", "uid": 2001, "gid": 2001,
            "home": "/home/alice", "primaryDomain": "a.test", "planId": "p1", "ownerId": null,
            "status": "active", "suspendReason": null, "contactEmail": "a@a.test",
            "ipv4": "192.0.2.5", "shell": "none", "createdAt": "2026-01-01T00:00:00Z"
        });
        std::fs::write(
            dir.join("accounts/alice.json"),
            serde_json::to_vec(&account).unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.join("domains/a.test.json"),
            serde_json::to_vec(&serde_json::json!({
                "id": "11111111-1111-4111-8111-111111111111",
                "accountId": "a1",
                "name": "a.test",
                "kind": "primary",
                "documentRoot": "public_html",
                "suspended": false,
                "createdAt": "2026-01-01T00:00:00Z"
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.join("mail/routing.json"),
            serde_json::to_vec(&serde_json::json!({
                "forwarders": [],
                "domainForwarders": [],
                "defaultAddresses": [],
                "mailingLists": [{
                    "id": "22222222-2222-4222-8222-222222222222",
                    "accountId": "a1",
                    "domain": "a.test",
                    "address": "board@a.test",
                    "name": "Board",
                    "members": ["mod@a.test"],
                    "moderation": "moderated",
                    "selfSubscription": "closed",
                    "policy": { "moderators": ["mod@a.test"] }
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let exec = LinuxHostExecutor::default();
        let make_ctx = |email: &str, local: &str| super::ResolvedMailbox {
            account: serde_json::from_value(account.clone()).unwrap(),
            email: email.into(),
            local_part: local.into(),
            domain: "a.test".into(),
            maildir: dir.to_path_buf(),
            state_dir: dir.to_path_buf(),
            shared: Default::default(),
        };
        let intern = make_ctx("intern@a.test", "intern");
        for op in ["queue", "message", "act", "purge"] {
            let err = super::handle_mailing_lists_moderation(
                &exec,
                &store,
                &intern,
                &serde_json::json!({ "body": { "address": "board@a.test", "op": op } }),
            )
            .await
            .unwrap_err();
            assert_eq!(err.code, xpanel_core::ErrorCode::NotFound, "{op}");
        }
        let moderator = make_ctx("mod@a.test", "mod");
        let purge_missing = super::handle_mailing_lists_moderation(
            &exec,
            &store,
            &moderator,
            &serde_json::json!({ "body": { "address": "missing@a.test", "op": "purge" } }),
        )
        .await
        .unwrap_err();
        assert_eq!(purge_missing.code, xpanel_core::ErrorCode::NotFound);
    }
}
