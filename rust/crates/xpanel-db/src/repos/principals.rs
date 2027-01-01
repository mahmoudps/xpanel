use crate::NewAuditEntry;
use crate::client::Db;
use crate::errors::{SqliteResultExt, fail_precondition, fail_validation};
use crate::repos::api_tokens::revoke_all_api_tokens_for_principal_tx;
use crate::repos::audit::append_audit_tx;
use crate::repos::sessions::{
    revoke_all_sessions_for_principal_tx, revoke_other_sessions_for_principal_tx,
};
use crate::repos::util::must_exist;
use crate::validation::{
    assert_argon2_hash, assert_id, assert_id_or_null, assert_iso_date, assert_moved_password_hash,
    assert_principal_username, assert_sha256_hex, format_iso_ms, is_uuid, now_iso, parse_iso_ms,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use time::Duration;
use uuid::Uuid;
use xpanel_core::authz::is_mailbox_principal_username;
use xpanel_core::{Id, Result};

pub const SESSION_IDLE_TIMEOUT_MS: i64 = 30 * 60_000;
pub const SESSION_ABSOLUTE_TIMEOUT_MS: i64 = 24 * 60 * 60_000;
pub const TOTP_ENROLLMENT_TTL_MS: i64 = 5 * 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrincipalKind {
    Root,
    Reseller,
    User,
}

impl PrincipalKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Reseller => "reseller",
            Self::User => "user",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrincipalRecord {
    pub id: Id,
    pub kind: PrincipalKind,
    pub username: String,
    pub password_hash: String,
    pub force_password_change: bool,
    pub totp_secret_enc: Option<Vec<u8>>,
    pub totp_enabled: bool,
    pub totp_recovery_hashes: Vec<String>,
    pub totp_last_step: Option<u64>,
    pub account_id: Option<Id>,
    pub disabled: bool,
    pub last_login_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatePrincipalInput {
    pub id: Option<Id>,
    pub kind: PrincipalKind,
    pub username: String,
    pub password_hash: String,
    pub force_password_change: Option<bool>,
    pub account_id: Option<Id>,
    pub disabled: bool,
    /// The password hash an account kept from the panel it moved from, saved with the principal
    /// or not at all.
    pub moved_password_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountAccessRevocationResult {
    pub principal_ids: Vec<Id>,
    pub revoked_sessions: usize,
    pub revoked_api_tokens: usize,
    pub removed_totp_enrollments: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswordChangeForSessionInput {
    pub principal_id: Id,
    pub session_id: Id,
    pub expected_password_hash: String,
    pub new_password_hash: String,
    pub expected_totp_enabled: bool,
    pub expected_sealed_secret: Option<Vec<u8>>,
    pub expected_force_password_change: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingTotpEnrollment {
    pub enrollment_id: Id,
    pub sealed_secret: Vec<u8>,
    pub recovery_hashes: Vec<String>,
    pub expires_at: String,
}

const PRINCIPAL_COLS: &str = "id, kind, username, password_hash, force_password_change, password_changed_at, totp_secret_enc, totp_enabled_at, totp_recovery_hashes, totp_last_step, account_id, disabled, last_login_at, created_at, updated_at";

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PrincipalRecord> {
    let kind_str: String = row.get(1)?;
    let kind = match kind_str.as_str() {
        "root" => PrincipalKind::Root,
        "reseller" => PrincipalKind::Reseller,
        _ => PrincipalKind::User,
    };
    let force: i64 = row.get(4)?;
    let totp_secret_enc: Option<Vec<u8>> = row.get(6)?;
    let totp_enabled_at: Option<String> = row.get(7)?;
    let rec_json: String = row.get(8)?;
    let totp_last_step: Option<i64> = row.get(9)?;
    let disabled: i64 = row.get(11)?;

    Ok(PrincipalRecord {
        id: row.get(0)?,
        kind,
        username: row.get(2)?,
        password_hash: row.get(3)?,
        force_password_change: force != 0,
        totp_secret_enc,
        totp_enabled: totp_enabled_at.is_some(),
        totp_recovery_hashes: serde_json::from_str(&rec_json).unwrap_or_default(),
        totp_last_step: totp_last_step.and_then(|v| u64::try_from(v).ok()),
        account_id: row.get(10)?,
        disabled: disabled != 0,
        last_login_at: row.get(12)?,
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
    })
}

fn enrollment_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PendingTotpEnrollment> {
    let rec_json: String = row.get(2)?;
    Ok(PendingTotpEnrollment {
        enrollment_id: row.get(0)?,
        sealed_secret: row.get(1)?,
        recovery_hashes: serde_json::from_str(&rec_json).unwrap_or_default(),
        expires_at: row.get(3)?,
    })
}

fn assert_sealed_totp_secret(sealed: &[u8]) -> Result<()> {
    if sealed.len() < 16 || sealed.len() > 1024 {
        Err(fail_validation("sealed TOTP secret must be 16..1024 bytes"))
    } else {
        Ok(())
    }
}

fn enrollment_session_bounds(now: &str) -> Result<(String, String, String)> {
    let dt = parse_iso_ms(now, "now")?;
    let idle = format_iso_ms(dt - Duration::milliseconds(SESSION_IDLE_TIMEOUT_MS));
    let abs = format_iso_ms(dt - Duration::milliseconds(SESSION_ABSOLUTE_TIMEOUT_MS));
    Ok((format_iso_ms(dt), idle, abs))
}

fn active_enrollment_session(
    conn: &Connection,
    principal_id: &str,
    session_id: &str,
    now: &str,
    expected_password_hash: &str,
) -> Result<bool> {
    let (at, idle, abs) = enrollment_session_bounds(now)?;
    let found: Option<String> = conn
        .query_row(
            "SELECT s.id FROM sessions s JOIN principals p ON p.id = s.principal_id
             WHERE s.id = ?1 AND s.principal_id = ?2 AND s.revoked_at IS NULL
               AND s.expires_at > ?3 AND p.disabled = 0 AND s.last_seen_at > ?4 AND s.created_at > ?5
               AND p.password_hash = ?6",
            params![session_id, principal_id, at, idle, abs, expected_password_hash],
            |r| r.get(0),
        )
        .optional()
        .map_db()?;
    Ok(found.is_some())
}

pub fn create_principal(db: &Db, input: &CreatePrincipalInput) -> Result<PrincipalRecord> {
    let id = match input.id.as_deref() {
        Some(raw) => assert_id(raw, "id")?,
        None => Uuid::new_v4().to_string(),
    };
    let username = assert_principal_username(&input.username)?;
    let password_hash = assert_argon2_hash(&input.password_hash)?;
    let force_password_change = input
        .force_password_change
        .unwrap_or(input.kind == PrincipalKind::Root);
    let account_id = assert_id_or_null(input.account_id.as_deref(), "accountId")?;
    if input.kind == PrincipalKind::User && account_id.is_none() {
        return Err(fail_validation("user principal requires accountId"));
    }
    if input.kind != PrincipalKind::User && account_id.is_some() {
        return Err(fail_validation(format!(
            "{} principal must not have accountId",
            input.kind.as_str()
        )));
    }
    let moved = input
        .moved_password_hash
        .as_deref()
        .map(assert_moved_password_hash)
        .transpose()?;
    let now = now_iso();

    db.transaction(|tx| {
        let principal = tx.query_row(
            &format!(
                "INSERT INTO principals (
                   id, kind, username, password_hash, force_password_change,
                   password_changed_at, account_id, disabled, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 RETURNING {PRINCIPAL_COLS}"
            ),
            params![
                id,
                input.kind.as_str(),
                username,
                password_hash,
                if force_password_change { 1i64 } else { 0i64 },
                now,
                account_id,
                if input.disabled { 1i64 } else { 0i64 },
                now,
                now,
            ],
            from_row,
        )
        .map_db()?;
        if let Some(hash) = &moved {
            tx.execute(
                "INSERT INTO moved_password_hashes (principal_id, password_hash, created_at) VALUES (?1, ?2, ?3)",
                params![principal.id, hash, now],
            )
            .map_db()?;
        }
        Ok(principal)
    })
}

pub fn create_root_principal(
    db: &Db,
    id: Option<Id>,
    username: &str,
    password_hash: &str,
    force_password_change: Option<bool>,
) -> Result<PrincipalRecord> {
    create_principal(
        db,
        &CreatePrincipalInput {
            id,
            kind: PrincipalKind::Root,
            username: username.to_string(),
            password_hash: password_hash.to_string(),
            force_password_change: Some(force_password_change.unwrap_or(true)),
            account_id: None,
            disabled: false,
            moved_password_hash: None,
        },
    )
}

pub fn create_reseller_principal(
    db: &Db,
    id: Option<Id>,
    username: &str,
    password_hash: &str,
    force_password_change: Option<bool>,
    disabled: bool,
) -> Result<PrincipalRecord> {
    create_principal(
        db,
        &CreatePrincipalInput {
            id,
            kind: PrincipalKind::Reseller,
            username: username.to_string(),
            password_hash: password_hash.to_string(),
            force_password_change: Some(force_password_change.unwrap_or(false)),
            account_id: None,
            disabled,
            moved_password_hash: None,
        },
    )
}

pub fn create_user_principal(
    db: &Db,
    id: Option<Id>,
    username: &str,
    password_hash: &str,
    account_id: &str,
    force_password_change: Option<bool>,
    disabled: bool,
) -> Result<PrincipalRecord> {
    create_principal(
        db,
        &CreatePrincipalInput {
            id,
            kind: PrincipalKind::User,
            username: username.to_string(),
            password_hash: password_hash.to_string(),
            force_password_change: Some(force_password_change.unwrap_or(false)),
            account_id: Some(account_id.to_string()),
            disabled,
            moved_password_hash: None,
        },
    )
}

pub fn get_principal_tx(conn: &Connection, id: &str) -> Result<Option<PrincipalRecord>> {
    if !is_uuid(id) {
        return Ok(None);
    }
    conn.query_row(
        &format!("SELECT {PRINCIPAL_COLS} FROM principals WHERE id = ?1"),
        params![id.to_ascii_lowercase()],
        from_row,
    )
    .optional()
    .map_db()
}

pub fn get_principal(db: &Db, id: &str) -> Result<Option<PrincipalRecord>> {
    if !is_uuid(id) {
        return Ok(None);
    }
    db.with_conn(|conn| get_principal_tx(conn, id))
}

pub fn find_principal_by_username(db: &Db, username: &str) -> Result<Option<PrincipalRecord>> {
    if username.is_empty() || username.len() > 64 {
        return Ok(None);
    }
    let lower = username.to_ascii_lowercase();
    db.with_conn(|conn| {
        conn.query_row(
            &format!("SELECT {PRINCIPAL_COLS} FROM principals WHERE lower(username) = ?1"),
            params![lower],
            from_row,
        )
        .optional()
        .map_db()
    })
}

/// The account's own panel login; the logins of its mailboxes carry its id too.
pub fn find_principal_by_account_id(db: &Db, account_id: &str) -> Result<Option<PrincipalRecord>> {
    if !is_uuid(account_id) {
        return Ok(None);
    }
    let aid = account_id.to_ascii_lowercase();
    db.with_conn(|conn| {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {PRINCIPAL_COLS} FROM principals WHERE account_id = ?1"
            ))
            .map_db()?;
        let logins = stmt.query_map(params![aid], from_row).map_db()?;
        for login in logins {
            let login = login.map_db()?;
            if !is_mailbox_principal_username(&login.username) {
                return Ok(Some(login));
            }
        }
        Ok(None)
    })
}

/// Gives the account's own panel login another user name. Its id stays, and with it its password,
/// its two-factor authentication, its open sessions and its API tokens.
pub fn rename_account_principal(db: &Db, account_id: &str, username: &str) -> Result<()> {
    let username = assert_principal_username(username)?;
    let Some(login) = find_principal_by_account_id(db, account_id)? else {
        return Ok(());
    };
    if login.username == username {
        return Ok(());
    }
    if find_principal_by_username(db, &username)?.is_some() {
        return Err(xpanel_core::XpanelError::new(
            xpanel_core::ErrorCode::Conflict,
            "another sign-in has this user name",
        ));
    }
    let now = now_iso();
    db.with_conn(|conn| {
        conn.execute(
            "UPDATE principals SET username = ?1, updated_at = ?2 WHERE id = ?3",
            params![username, now, login.id],
        )
        .map_db()?;
        Ok(())
    })
}

/// The login record of the mailbox `username` stands for, made at its first sign-in. A record of
/// another account is what a removed mailbox of the same address left: it is replaced.
pub fn mailbox_principal(
    db: &Db,
    username: &str,
    password_hash: &str,
    account_id: &str,
) -> Result<PrincipalRecord> {
    let aid = assert_id(account_id, "accountId")?;
    if let Some(login) = find_principal_by_username(db, username)? {
        if login.account_id.as_deref() == Some(aid.as_str()) {
            return Ok(login);
        }
        delete_principal(db, &login.id)?;
    }
    create_user_principal(db, None, username, password_hash, &aid, Some(false), false)
}

/// Hands the login records of mailboxes to the account their domain moved to, with their
/// two-factor authentication. Their open sessions and tokens name the old account and end.
pub fn move_mailbox_principals(db: &Db, usernames: &[String], account_id: &str) -> Result<()> {
    let aid = assert_id(account_id, "accountId")?;
    let now = now_iso();
    db.transaction(|tx| {
        for username in usernames {
            let moved: Option<String> = tx
                .query_row(
                    "UPDATE principals SET account_id = ?1, updated_at = ?2
                     WHERE lower(username) = ?3 RETURNING id",
                    params![aid, now, username],
                    |r| r.get(0),
                )
                .optional()
                .map_db()?;
            if let Some(id) = moved {
                revoke_all_sessions_for_principal_tx(tx, &id)?;
                revoke_all_api_tokens_for_principal_tx(tx, &id)?;
            }
        }
        Ok(())
    })
}

/// Every account sign-in of the control database at `db_path`, principal id to account id;
/// empty before the database or its schema exists (no sign-in can exist yet).
pub fn user_principal_accounts(
    db_path: &std::path::Path,
) -> Result<std::collections::BTreeMap<Id, Id>> {
    if !db_path.exists() {
        return Ok(std::collections::BTreeMap::new());
    }
    Db::open_path(db_path)?.with_conn(|conn| {
        let schema: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'principals'",
                [],
                |row| row.get(0),
            )
            .map_db()?;
        if schema == 0 {
            return Ok(std::collections::BTreeMap::new());
        }
        let mut stmt = conn
            .prepare("SELECT id, account_id FROM principals WHERE account_id IS NOT NULL")
            .map_db()?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_db()?;
        rows.collect::<std::result::Result<_, _>>().map_db()
    })
}

pub fn revoke_account_sessions_and_tokens(
    db: &Db,
    account_id: &str,
) -> Result<AccountAccessRevocationResult> {
    let aid = assert_id(account_id, "accountId")?;
    db.transaction(|tx| {
        let mut principal_ids = Vec::new();
        {
            let mut stmt = tx
                .prepare("SELECT id FROM principals WHERE account_id = ?1 ORDER BY id")
                .map_db()?;
            let rows = stmt
                .query_map(params![aid], |r| r.get::<_, String>(0))
                .map_db()?;
            for r in rows {
                principal_ids.push(r.map_db()?);
            }
        }
        if principal_ids.is_empty() {
            return Ok(AccountAccessRevocationResult {
                principal_ids,
                revoked_sessions: 0,
                revoked_api_tokens: 0,
                removed_totp_enrollments: 0,
            });
        }
        let now = now_iso();
        let removed_totp_enrollments = tx
            .execute(
                "DELETE FROM totp_enrollments WHERE principal_id IN (SELECT id FROM principals WHERE account_id = ?1)",
                params![aid],
            )
            .map_db()?;
        let revoked_sessions = tx
            .execute(
                "UPDATE sessions SET revoked_at = ?1 WHERE revoked_at IS NULL AND principal_id IN (SELECT id FROM principals WHERE account_id = ?2)",
                params![now, aid],
            )
            .map_db()?;
        let revoked_api_tokens = tx
            .execute(
                "UPDATE api_tokens SET revoked_at = ?1 WHERE revoked_at IS NULL AND principal_id IN (SELECT id FROM principals WHERE account_id = ?2)",
                params![now, aid],
            )
            .map_db()?;
        Ok(AccountAccessRevocationResult {
            principal_ids,
            revoked_sessions,
            revoked_api_tokens,
            removed_totp_enrollments,
        })
    })
}

pub fn set_password_hash(
    db: &Db,
    id: &str,
    password_hash: &str,
    force_change: bool,
    clear_lockout: bool,
    audit: Option<&NewAuditEntry>,
) -> Result<()> {
    let pid = assert_id(id, "id")?;
    let hash = assert_argon2_hash(password_hash)?;
    let now = now_iso();
    db.transaction(|tx| {
        let username: Option<String> = tx
            .query_row(
                "UPDATE principals
                 SET password_hash = ?1, force_password_change = ?2, password_changed_at = ?3, updated_at = ?4
                 WHERE id = ?5
                 RETURNING username",
                params![hash, if force_change { 1i64 } else { 0i64 }, now, now, pid],
                |r| r.get(0),
            )
            .optional()
            .map_db()?;
        let uname = must_exist(username, "principal", id)?.to_ascii_lowercase();
        tx.execute(
            "DELETE FROM totp_enrollments WHERE principal_id = ?1",
            params![pid],
        )
        .map_db()?;
        // A password set here replaces any password kept from the panel the account moved from.
        tx.execute(
            "DELETE FROM moved_password_hashes WHERE principal_id = ?1",
            params![pid],
        )
        .map_db()?;
        // Whoever knew the old password may have added a passkey with it.
        tx.execute(
            "DELETE FROM passkeys WHERE principal_id = ?1",
            params![pid],
        )
        .map_db()?;
        revoke_all_sessions_for_principal_tx(tx, &pid)?;
        revoke_all_api_tokens_for_principal_tx(tx, &pid)?;
        if clear_lockout {
            tx.execute(
                "DELETE FROM login_failure_counters WHERE subject_kind = 'username' AND subject_value = ?1",
                params![uname],
            )
            .map_db()?;
            tx.execute(
                "DELETE FROM lockouts WHERE lower(username) = ?1",
                params![uname],
            )
            .map_db()?;
        }
        if let Some(entry) = audit {
            append_audit_tx(tx, entry)?;
        }
        Ok(())
    })
}

/// Replaces every sealed two-factor key by what `again` answers for it (none: it stays), and ends
/// every session and started enrollment, in one step.
pub fn seal_totp_again(db: &Db, mut again: impl FnMut(&[u8]) -> Option<Vec<u8>>) -> Result<()> {
    db.transaction(|tx| {
        let sealed = tx
            .prepare("SELECT id, totp_secret_enc FROM principals WHERE totp_secret_enc IS NOT NULL")
            .map_db()?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_db()?
            .collect::<rusqlite::Result<Vec<(String, Vec<u8>)>>>()
            .map_db()?;
        for (id, old) in sealed {
            if let Some(new) = again(&old) {
                assert_sealed_totp_secret(&new)?;
                tx.execute(
                    "UPDATE principals SET totp_secret_enc = ?1 WHERE id = ?2",
                    params![new, id],
                )
                .map_db()?;
            }
        }
        tx.execute("DELETE FROM totp_enrollments", []).map_db()?;
        tx.execute(
            "UPDATE sessions SET revoked_at = ?1 WHERE revoked_at IS NULL",
            params![now_iso()],
        )
        .map_db()?;
        Ok(())
    })
}

/// The moved password hash a principal still has, if its owner has not signed in since.
pub fn moved_password_hash(db: &Db, id: &str) -> Result<Option<String>> {
    let pid = assert_id(id, "id")?;
    db.with_conn(|conn| {
        conn.query_row(
            "SELECT password_hash FROM moved_password_hashes WHERE principal_id = ?1",
            params![pid],
            |r| r.get(0),
        )
        .optional()
        .map_db()
    })
}

/// After a sign-in matched the moved hash, stores the same password as argon2id and forgets the
/// moved hash, only while both are still the ones read. Sessions and tokens stay as they are.
pub fn adopt_moved_password(
    db: &Db,
    id: &str,
    expected_hash: &str,
    expected_moved: &str,
    replacement: &str,
) -> Result<bool> {
    let pid = assert_id(id, "id")?;
    let expected_hash = assert_argon2_hash(expected_hash)?;
    let expected_moved = assert_moved_password_hash(expected_moved)?;
    let replacement = assert_argon2_hash(replacement)?;
    db.transaction(|tx| {
        let now = now_iso();
        let changed = tx
            .execute(
                "UPDATE principals SET password_hash = ?1, password_changed_at = ?2, updated_at = ?2
                 WHERE id = ?3 AND password_hash = ?4 AND EXISTS (
                   SELECT 1 FROM moved_password_hashes WHERE principal_id = ?3 AND password_hash = ?5)",
                params![replacement, now, pid, expected_hash, expected_moved],
            )
            .map_db()?;
        if changed == 1 {
            tx.execute(
                "DELETE FROM moved_password_hashes WHERE principal_id = ?1",
                params![pid],
            )
            .map_db()?;
        }
        Ok(changed == 1)
    })
}

pub fn change_password_for_session(db: &Db, input: &PasswordChangeForSessionInput) -> Result<bool> {
    let pid = assert_id(&input.principal_id, "principalId")?;
    let sid = assert_id(&input.session_id, "sessionId")?;
    let expected_hash = assert_argon2_hash(&input.expected_password_hash)?;
    let replacement = assert_argon2_hash(&input.new_password_hash)?;
    match (input.expected_totp_enabled, &input.expected_sealed_secret) {
        (true, Some(sec)) => assert_sealed_totp_secret(sec)?,
        (false, None) => {}
        _ => {
            return Err(fail_validation(
                "expected MFA state and sealed key must agree",
            ));
        }
    }
    let now = now_iso();
    let (_, idle_after, created_after) = enrollment_session_bounds(&now)?;

    db.transaction(|tx| {
        let updated: Option<String> = tx
            .query_row(
                "UPDATE principals SET password_hash = ?1, force_password_change = 0,
                   password_changed_at = ?2, updated_at = ?2
                 WHERE id = ?3 AND disabled = 0 AND password_hash = ?4 AND force_password_change = ?5
                   AND (totp_enabled_at IS NOT NULL) = ?6 AND totp_secret_enc IS ?7
                   AND EXISTS (SELECT 1 FROM sessions s WHERE s.id = ?8 AND s.principal_id = principals.id
                     AND s.revoked_at IS NULL AND s.expires_at > ?2 AND s.last_seen_at > ?9 AND s.created_at > ?10
                     AND (principals.totp_enabled_at IS NULL OR s.mfa_verified = 1))
                 RETURNING id",
                params![
                    replacement,
                    now,
                    pid,
                    expected_hash,
                    if input.expected_force_password_change { 1i64 } else { 0i64 },
                    if input.expected_totp_enabled { 1i64 } else { 0i64 },
                    input.expected_sealed_secret,
                    sid,
                    idle_after,
                    created_after,
                ],
                |r| r.get(0),
            )
            .optional()
            .map_db()?;
        if updated.is_none() {
            return Ok(false);
        }
        tx.execute(
            "DELETE FROM totp_enrollments WHERE principal_id = ?1",
            params![pid],
        )
        .map_db()?;
        tx.execute(
            "DELETE FROM moved_password_hashes WHERE principal_id = ?1",
            params![pid],
        )
        .map_db()?;
        // Whoever knew the old password may have added a passkey with it.
        tx.execute(
            "DELETE FROM passkeys WHERE principal_id = ?1",
            params![pid],
        )
        .map_db()?;
        revoke_all_sessions_for_principal_tx(tx, &pid)?;
        revoke_all_api_tokens_for_principal_tx(tx, &pid)?;
        Ok(true)
    })
}

pub fn consume_totp_step(
    db: &Db,
    principal_id: &str,
    step: u64,
    expected_sealed_secret: &[u8],
) -> Result<bool> {
    let pid = assert_id(principal_id, "principalId")?;
    if step > 9_007_199_254_740_991 {
        return Err(fail_validation(
            "TOTP step must be a non-negative safe integer",
        ));
    }
    assert_sealed_totp_secret(expected_sealed_secret)?;
    let now = now_iso();
    db.transaction(|tx| {
        let updated: Option<String> = tx
            .query_row(
                "UPDATE principals SET totp_last_step = ?1, updated_at = ?2
                 WHERE id = ?3 AND disabled = 0 AND totp_enabled_at IS NOT NULL AND totp_secret_enc = ?4
                   AND (totp_last_step IS NULL OR totp_last_step < ?1)
                 RETURNING id",
                params![step as i64, now, pid, expected_sealed_secret],
                |r| r.get(0),
            )
            .optional()
            .map_db()?;
        Ok(updated.is_some())
    })
}

pub fn start_totp_enrollment(
    db: &Db,
    principal_id: &str,
    session_id: &str,
    sealed_secret: &[u8],
    recovery_hashes: &[String],
    expected_password_hash: &str,
    now: Option<&str>,
) -> Result<PendingTotpEnrollment> {
    let pid = assert_id(principal_id, "principalId")?;
    let sid = assert_id(session_id, "sessionId")?;
    let expected_pw = assert_argon2_hash(expected_password_hash)?;
    assert_sealed_totp_secret(sealed_secret)?;
    if recovery_hashes.len() > 32 {
        return Err(fail_validation("at most 32 recovery hashes are supported"));
    }
    let mut set = BTreeSet::new();
    for h in recovery_hashes {
        set.insert(assert_sha256_hex(h, "recoveryHash")?);
    }
    let hashes: Vec<String> = set.into_iter().collect();
    let hashes_json = serde_json::to_string(&hashes).unwrap_or_else(|_| "[]".to_string());
    let at = match now {
        Some(n) => assert_iso_date(n, "now")?,
        None => now_iso(),
    };
    let at_dt = parse_iso_ms(&at, "now")?;
    let expires_at = format_iso_ms(at_dt + Duration::milliseconds(TOTP_ENROLLMENT_TTL_MS));
    let enrollment_id = Uuid::new_v4().to_string();

    db.transaction(|tx| {
        if !active_enrollment_session(tx, &pid, &sid, &at, &expected_pw)? {
            return Err(fail_precondition(
                "TOTP enrollment requires an active session belonging to the principal",
            ));
        }
        tx.query_row(
            "INSERT INTO totp_enrollments (principal_id, enrollment_id, session_id, sealed_secret, recovery_hashes, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (principal_id) DO UPDATE SET
               enrollment_id = excluded.enrollment_id,
               session_id = excluded.session_id,
               sealed_secret = excluded.sealed_secret,
               recovery_hashes = excluded.recovery_hashes,
               created_at = excluded.created_at,
               expires_at = excluded.expires_at
             RETURNING enrollment_id, sealed_secret, recovery_hashes, expires_at",
            params![pid, enrollment_id, sid, sealed_secret, hashes_json, at, expires_at],
            enrollment_from_row,
        )
        .map_db()
    })
}

fn get_pending_totp_enrollment_tx(
    conn: &Connection,
    principal_id: &str,
    session_id: &str,
    now: &str,
) -> Result<Option<PendingTotpEnrollment>> {
    let pid = assert_id(principal_id, "principalId")?;
    let sid = assert_id(session_id, "sessionId")?;
    let (at, idle, abs) = enrollment_session_bounds(now)?;
    conn.query_row(
        "SELECT e.enrollment_id, e.sealed_secret, e.recovery_hashes, e.expires_at
         FROM totp_enrollments e
         JOIN sessions s ON s.id = e.session_id AND s.principal_id = e.principal_id
         JOIN principals p ON p.id = e.principal_id
         WHERE e.principal_id = ?1 AND e.session_id = ?2 AND e.expires_at > ?3
           AND s.revoked_at IS NULL AND s.expires_at > ?3 AND p.disabled = 0
           AND s.last_seen_at > ?4 AND s.created_at > ?5",
        params![pid, sid, at, idle, abs],
        enrollment_from_row,
    )
    .optional()
    .map_db()
}

pub fn get_pending_totp_enrollment(
    db: &Db,
    principal_id: &str,
    session_id: &str,
    now: Option<&str>,
) -> Result<Option<PendingTotpEnrollment>> {
    let at = match now {
        Some(n) => assert_iso_date(n, "now")?,
        None => now_iso(),
    };
    db.with_conn(|conn| get_pending_totp_enrollment_tx(conn, principal_id, session_id, &at))
}

pub fn complete_totp_enrollment(
    db: &Db,
    principal_id: &str,
    session_id: &str,
    enrollment_id: &str,
    step: u64,
    now: Option<&str>,
) -> Result<bool> {
    let pid = assert_id(principal_id, "principalId")?;
    let sid = assert_id(session_id, "sessionId")?;
    let eid = assert_id(enrollment_id, "enrollmentId")?;
    if step > 9_007_199_254_740_991 {
        return Err(fail_validation(
            "TOTP step must be a non-negative safe integer",
        ));
    }
    let at = match now {
        Some(n) => assert_iso_date(n, "now")?,
        None => now_iso(),
    };
    db.transaction(|tx| {
        let Some(pending) = get_pending_totp_enrollment_tx(tx, &pid, &sid, &at)? else {
            return Ok(false);
        };
        if pending.enrollment_id != eid {
            return Ok(false);
        }
        let hashes_json =
            serde_json::to_string(&pending.recovery_hashes).unwrap_or_else(|_| "[]".to_string());
        let updated: Option<String> = tx
            .query_row(
                "UPDATE principals SET totp_secret_enc = ?1, totp_enabled_at = ?2,
                   totp_recovery_hashes = ?3, totp_last_step = ?4, updated_at = ?2
                 WHERE id = ?5 AND disabled = 0 RETURNING id",
                params![pending.sealed_secret, at, hashes_json, step as i64, pid],
                |r| r.get(0),
            )
            .optional()
            .map_db()?;
        if updated.is_none() {
            return Ok(false);
        }
        tx.execute(
            "DELETE FROM totp_enrollments WHERE principal_id = ?1 AND enrollment_id = ?2",
            params![pid, eid],
        )
        .map_db()?;
        revoke_other_sessions_for_principal_tx(tx, &pid, &sid)?;
        revoke_all_api_tokens_for_principal_tx(tx, &pid)?;
        tx.execute(
            "UPDATE sessions SET mfa_verified = 1, last_seen_at = ?1 WHERE id = ?2",
            params![at, sid],
        )
        .map_db()?;
        Ok(true)
    })
}

pub fn disable_totp_for_session(
    db: &Db,
    principal_id: &str,
    session_id: &str,
    expected_sealed_secret: &[u8],
    expected_password_hash: &str,
) -> Result<bool> {
    let pid = assert_id(principal_id, "principalId")?;
    let sid = assert_id(session_id, "sessionId")?;
    let expected_pw = assert_argon2_hash(expected_password_hash)?;
    assert_sealed_totp_secret(expected_sealed_secret)?;
    let now = now_iso();

    db.transaction(|tx| {
        if !active_enrollment_session(tx, &pid, &sid, &now, &expected_pw)? {
            return Ok(false);
        }
        let updated: Option<String> = tx
            .query_row(
                "UPDATE principals SET totp_secret_enc = NULL, totp_enabled_at = NULL,
                   totp_recovery_hashes = '[]', totp_last_step = NULL, updated_at = ?1
                 WHERE id = ?2 AND totp_secret_enc = ?3 AND disabled = 0 RETURNING id",
                params![now, pid, expected_sealed_secret],
                |r| r.get(0),
            )
            .optional()
            .map_db()?;
        if updated.is_none() {
            return Ok(false);
        }
        tx.execute(
            "DELETE FROM totp_enrollments WHERE principal_id = ?1",
            params![pid],
        )
        .map_db()?;
        revoke_other_sessions_for_principal_tx(tx, &pid, &sid)?;
        revoke_all_api_tokens_for_principal_tx(tx, &pid)?;
        Ok(true)
    })
}

pub fn consume_recovery_hash(
    db: &Db,
    id: &str,
    hash: &str,
    expected_sealed_secret: Option<&[u8]>,
) -> Result<bool> {
    let pid = assert_id(id, "id")?;
    let target = assert_sha256_hex(hash, "recoveryHash")?;
    if let Some(sec) = expected_sealed_secret {
        assert_sealed_totp_secret(sec)?;
    }

    db.transaction(|tx| {
        let Some(current) = get_principal_tx(tx, &pid)? else {
            return Ok(false);
        };
        if current.disabled || !current.totp_enabled {
            return Ok(false);
        }
        let Some(ref secret_enc) = current.totp_secret_enc else {
            return Ok(false);
        };
        if let Some(expected) = expected_sealed_secret
            && secret_enc.as_slice() != expected
        {
            return Ok(false);
        }
        if !current.totp_recovery_hashes.contains(&target) {
            return Ok(false);
        }
        let remaining: Vec<&String> = current
            .totp_recovery_hashes
            .iter()
            .filter(|h| *h != &target)
            .collect();
        let current_json = serde_json::to_string(&current.totp_recovery_hashes)
            .unwrap_or_else(|_| "[]".to_string());
        let remaining_json =
            serde_json::to_string(&remaining).unwrap_or_else(|_| "[]".to_string());
        let now = now_iso();
        let updated: Option<String> = tx
            .query_row(
                "UPDATE principals
                 SET totp_recovery_hashes = ?1, updated_at = ?2
                 WHERE id = ?3 AND disabled = 0 AND totp_enabled_at IS NOT NULL AND totp_recovery_hashes = ?4
                 RETURNING id",
                params![remaining_json, now, pid, current_json],
                |r| r.get(0),
            )
            .optional()
            .map_db()?;
        Ok(updated.is_some())
    })
}

pub fn record_login(db: &Db, id: &str) -> Result<()> {
    let pid = assert_id(id, "id")?;
    let now = now_iso();
    db.transaction(|tx| {
        tx.execute(
            "UPDATE principals SET last_login_at = ?1, updated_at = ?2 WHERE id = ?3",
            params![now, now, pid],
        )
        .map_db()?;
        Ok(())
    })
}

pub fn set_principal_disabled(db: &Db, id: &str, disabled: bool) -> Result<()> {
    let pid = assert_id(id, "id")?;
    let now = now_iso();
    db.transaction(|tx| {
        let updated: Option<String> = tx
            .query_row(
                "UPDATE principals SET disabled = ?1, updated_at = ?2 WHERE id = ?3 RETURNING id",
                params![if disabled { 1i64 } else { 0i64 }, now, pid],
                |r| r.get(0),
            )
            .optional()
            .map_db()?;
        must_exist(updated, "principal", id)?;
        if disabled {
            tx.execute(
                "DELETE FROM totp_enrollments WHERE principal_id = ?1",
                params![pid],
            )
            .map_db()?;
            revoke_all_sessions_for_principal_tx(tx, &pid)?;
            revoke_all_api_tokens_for_principal_tx(tx, &pid)?;
        }
        Ok(())
    })
}

pub fn delete_principal(db: &Db, id: &str) -> Result<()> {
    let pid = assert_id(id, "id")?;
    db.transaction(|tx| {
        let deleted: Option<String> = tx
            .query_row(
                "DELETE FROM principals WHERE id = ?1 RETURNING id",
                params![pid],
                |r| r.get(0),
            )
            .optional()
            .map_db()?;
        must_exist(deleted, "principal", id)?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARGON_A: &str = "$argon2id$v=19$m=65536,t=3,p=4$QkJCQkJCQkJCQkJCQkJCQg$02+8XtfLLaSCZqlfA84rmzJ5VytASY+ko8Y0KCBMjk8";
    const ARGON_B: &str = "$argon2id$v=19$m=65536,t=3,p=4$Q0NDQ0NDQ0NDQ0NDQ0NDQw$02+8XtfLLaSCZqlfA84rmzJ5VytASY+ko8Y0KCBMjk8";

    const SHA_KEPT: &str = "{SHA512-CRYPT}$6$saltsalt$aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn moved_principal(db: &Db, kept: &str) -> Result<PrincipalRecord> {
        create_principal(
            db,
            &CreatePrincipalInput {
                id: None,
                kind: PrincipalKind::User,
                username: "moved".to_owned(),
                password_hash: ARGON_A.to_owned(),
                force_password_change: Some(false),
                account_id: Some("11111111-1111-4111-8111-111111111111".to_owned()),
                disabled: false,
                moved_password_hash: Some(kept.to_owned()),
            },
        )
    }

    #[test]
    fn an_account_login_takes_a_free_name_and_stays_the_same_login() {
        let db = Db::open_test().unwrap();
        let account = "11111111-1111-4111-8111-111111111111";
        let login = moved_principal(&db, SHA_KEPT).unwrap();
        rename_account_principal(&db, account, "renamed").unwrap();
        let renamed = find_principal_by_username(&db, "renamed").unwrap().unwrap();
        assert_eq!(renamed.id, login.id);
        assert!(find_principal_by_username(&db, "moved").unwrap().is_none());
        // Asked again, and for an account that has no sign-in, it changes nothing.
        rename_account_principal(&db, account, "renamed").unwrap();
        rename_account_principal(&db, &Uuid::new_v4().to_string(), "nobody").unwrap();
        assert!(find_principal_by_username(&db, "nobody").unwrap().is_none());

        let other = Uuid::new_v4().to_string();
        create_user_principal(&db, None, "taken", ARGON_A, &other, Some(false), false).unwrap();
        assert!(rename_account_principal(&db, account, "taken").is_err());
    }

    #[test]
    fn a_mailbox_login_follows_its_mailbox_and_not_its_address() {
        let db = Db::open_test().unwrap();
        let (first, second) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
        let name = format!("mbx{}", "a".repeat(28));
        let mailbox = |account: &str| mailbox_principal(&db, &name, ARGON_A, account).unwrap();
        let old = mailbox(&first);
        assert_eq!(mailbox(&first).id, old.id);

        // The account's own login is never one of its mailboxes'.
        assert!(find_principal_by_account_id(&db, &first).unwrap().is_none());
        let owner = create_user_principal(&db, None, "owner", ARGON_A, &first, None, false);
        let found = find_principal_by_account_id(&db, &first).unwrap().unwrap();
        assert_eq!(found.id, owner.unwrap().id);

        // The domain became an account of its own: the same record goes with its mailbox.
        let names = [name.clone(), format!("mbx{}", "b".repeat(28))];
        move_mailbox_principals(&db, &names, &second).unwrap();
        assert_eq!(mailbox(&second).id, old.id);

        // The mailbox was made again in another account: nothing of the old one stays.
        let new = mailbox(&first);
        assert_ne!(new.id, old.id);
        assert_eq!(new.account_id.as_deref(), Some(first.as_str()));
        assert!(get_principal(&db, &old.id).unwrap().is_none());
    }

    #[test]
    fn a_moved_password_is_adopted_once_and_only_while_unchanged() {
        let db = Db::open_test().unwrap();
        let (id, kept) = (moved_principal(&db, SHA_KEPT).unwrap().id, SHA_KEPT);
        assert_eq!(
            moved_password_hash(&db, &id).unwrap().as_deref(),
            Some(kept)
        );
        assert!(!adopt_moved_password(&db, &id, ARGON_B, kept, ARGON_B).unwrap());
        assert!(moved_password_hash(&db, &id).unwrap().is_some());
        assert!(adopt_moved_password(&db, &id, ARGON_A, kept, ARGON_B).unwrap());
        assert_eq!(
            get_principal(&db, &id).unwrap().unwrap().password_hash,
            ARGON_B
        );
        assert!(moved_password_hash(&db, &id).unwrap().is_none());
        assert!(!adopt_moved_password(&db, &id, ARGON_B, kept, ARGON_A).unwrap());
    }

    #[test]
    fn a_moved_bcrypt_or_yescrypt_password_is_kept_and_adopted_like_sha512_crypt() {
        // CyberPanel's form of a panel user's password, and HestiaCP's on a current Ubuntu.
        for kept in [
            format!("{{BLF-CRYPT}}$2b$12${}", "b".repeat(53)),
            format!("{{CRYPT}}$y$j9T$F5Jx5fExrKuPp53xLKQ..1${}", "c".repeat(43)),
        ] {
            let db = Db::open_test().unwrap();
            let id = moved_principal(&db, &kept).unwrap().id;
            assert_eq!(
                moved_password_hash(&db, &id).unwrap().as_deref(),
                Some(kept.as_str())
            );
            assert!(adopt_moved_password(&db, &id, ARGON_A, &kept, ARGON_B).unwrap());
            assert!(moved_password_hash(&db, &id).unwrap().is_none());
        }
    }

    #[test]
    fn a_login_whose_moved_password_is_refused_is_not_made() {
        let db = Db::open_test().unwrap();
        for refused in [
            ARGON_A.to_owned(),
            format!("{{BLF-CRYPT}}$2b$12${}", "b".repeat(52)),
            format!("{{BLF-CRYPT}}$2x$12${}", "b".repeat(53)),
            format!("$2b$12${}", "b".repeat(53)),
            format!("{{CRYPT}}$y$j9T$salt${}", "c".repeat(42)),
            format!("$y$j9T$salt${}", "c".repeat(43)),
        ] {
            assert!(moved_principal(&db, &refused).is_err(), "{refused}");
            assert!(find_principal_by_username(&db, "moved").unwrap().is_none());
        }
        // A write the table refuses takes the principal with it: nobody gets a login whose
        // password nobody knows and nothing asks to reset.
        db.with_conn(|c| {
            c.execute_batch("DROP TABLE moved_password_hashes")
                .map_db()?;
            Ok(())
        })
        .unwrap();
        assert!(moved_principal(&db, SHA_KEPT).is_err());
        assert!(find_principal_by_username(&db, "moved").unwrap().is_none());
    }

    #[test]
    fn a_password_set_here_forgets_the_moved_one() {
        let db = Db::open_test().unwrap();
        let id = moved_principal(&db, SHA_KEPT).unwrap().id;
        set_password_hash(&db, &id, ARGON_B, false, false, None).unwrap();
        assert!(moved_password_hash(&db, &id).unwrap().is_none());
    }
}
