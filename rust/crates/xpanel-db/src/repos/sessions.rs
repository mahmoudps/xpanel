use crate::client::Db;
use crate::errors::{SqliteResultExt, fail_validation};
use crate::repos::util::must_exist;
use crate::validation::{
    assert_argon2_hash, assert_id, assert_ip, assert_iso_date, assert_line, assert_sha256_hex,
    is_uuid, now_iso, parse_iso_ms,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use xpanel_core::{Id, Result};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRecord {
    pub id: Id,
    pub principal_id: Id,
    pub token_hash: String,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
    pub mfa_verified: bool,
    pub created_at: String,
    pub last_seen_at: String,
    pub expires_at: String,
    pub revoked_at: Option<String>,
    pub impersonator_principal_id: Option<Id>,
    pub impersonator_login: Option<String>,
    pub impersonator_team_member_id: Option<Id>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionImpersonator {
    pub principal_id: Id,
    pub login: String,
    pub team_member_id: Option<Id>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSession {
    pub principal_id: Id,
    pub token_hash: String,
    pub expires_at: String,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
    pub mfa_verified: bool,
    pub impersonator: Option<SessionImpersonator>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedSessionInput {
    pub session: NewSession,
    pub expected_password_hash: String,
    pub expected_totp_enabled: bool,
    pub expected_sealed_secret: Option<Vec<u8>>,
}

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionRecord> {
    let mfa_verified: i64 = row.get(5)?;
    Ok(SessionRecord {
        id: row.get(0)?,
        principal_id: row.get(1)?,
        token_hash: row.get(2)?,
        ip: row.get(3)?,
        user_agent: row.get(4)?,
        mfa_verified: mfa_verified != 0,
        created_at: row.get(6)?,
        last_seen_at: row.get(7)?,
        expires_at: row.get(8)?,
        revoked_at: row.get(9)?,
        impersonator_principal_id: row.get(10)?,
        impersonator_login: row.get(11)?,
        impersonator_team_member_id: row.get(12)?,
    })
}

fn prepare_session(input: &NewSession) -> Result<SessionRecord> {
    let principal_id = assert_id(&input.principal_id, "principalId")?;
    let token_hash = assert_sha256_hex(&input.token_hash, "tokenHash")?;
    let expires_at = assert_iso_date(&input.expires_at, "expiresAt")?;
    let now = now_iso();
    if parse_iso_ms(&expires_at, "expiresAt")? <= parse_iso_ms(&now, "now")? {
        return Err(fail_validation("session expiresAt must be in the future"));
    }
    let ip = match input.ip.as_deref() {
        None => None,
        Some(raw) => Some(assert_ip(raw.trim(), "ip")?),
    };
    let user_agent = match input.user_agent.as_deref() {
        None => None,
        Some(ua) => {
            let truncated: String = ua.chars().take(512).collect();
            Some(assert_line(&truncated, 512, "userAgent", true)?)
        }
    };
    let (imp_pid, imp_login, imp_member) = match &input.impersonator {
        None => (None, None, None),
        Some(imp) => {
            let pid = assert_id(&imp.principal_id, "impersonatorPrincipalId")?;
            let login = assert_line(&imp.login, 254, "impersonatorLogin", false)?;
            let member = imp
                .team_member_id
                .as_deref()
                .map(|m| assert_id(m, "impersonatorTeamMemberId"))
                .transpose()?;
            if pid == principal_id && !login.starts_with("temporary:") {
                return Err(fail_validation(
                    "a session cannot impersonate its own principal",
                ));
            }
            (Some(pid), Some(login), member)
        }
    };

    Ok(SessionRecord {
        id: Uuid::new_v4().to_string(),
        principal_id,
        token_hash,
        ip,
        user_agent,
        mfa_verified: input.mfa_verified,
        created_at: now.clone(),
        last_seen_at: now,
        expires_at,
        revoked_at: None,
        impersonator_principal_id: imp_pid,
        impersonator_login: imp_login,
        impersonator_team_member_id: imp_member,
    })
}

const SESSION_COLS: &str = "id, principal_id, token_hash, ip, user_agent, mfa_verified, created_at, last_seen_at, expires_at, revoked_at, impersonator_principal_id, impersonator_login, impersonator_team_member_id";

pub fn create_session(db: &Db, input: &NewSession) -> Result<SessionRecord> {
    let s = prepare_session(input)?;
    db.transaction(|tx| {
        tx.query_row(
            &format!(
                "INSERT INTO sessions (
                   id, principal_id, token_hash, ip, user_agent, mfa_verified, created_at, last_seen_at, expires_at,
                   impersonator_principal_id, impersonator_login, impersonator_team_member_id
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 RETURNING {SESSION_COLS}"
            ),
            params![
                s.id,
                s.principal_id,
                s.token_hash,
                s.ip,
                s.user_agent,
                if s.mfa_verified { 1i64 } else { 0i64 },
                s.created_at,
                s.last_seen_at,
                s.expires_at,
                s.impersonator_principal_id,
                s.impersonator_login,
                s.impersonator_team_member_id,
            ],
            from_row,
        )
        .map_db()
    })
}

pub fn create_authenticated_session(
    db: &Db,
    input: &AuthenticatedSessionInput,
) -> Result<Option<SessionRecord>> {
    let s = prepare_session(&input.session)?;
    let password_hash = assert_argon2_hash(&input.expected_password_hash)?;
    match (input.expected_totp_enabled, &input.expected_sealed_secret) {
        (true, Some(sec)) if (16..=1024).contains(&sec.len()) => {}
        (false, None) => {}
        _ => {
            return Err(fail_validation(
                "expected MFA state and sealed key must agree",
            ));
        }
    }

    db.transaction(|tx| {
        tx.query_row(
            &format!(
                "INSERT INTO sessions (
                   id, principal_id, token_hash, ip, user_agent, mfa_verified, created_at, last_seen_at, expires_at,
                   impersonator_principal_id, impersonator_login, impersonator_team_member_id
                 )
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12
                 FROM principals
                 WHERE id = ?2 AND password_hash = ?13 AND disabled = 0
                   AND (totp_enabled_at IS NOT NULL) = ?14 AND totp_secret_enc IS ?15
                 RETURNING {SESSION_COLS}"
            ),
            params![
                s.id,
                s.principal_id,
                s.token_hash,
                s.ip,
                s.user_agent,
                if s.mfa_verified { 1i64 } else { 0i64 },
                s.created_at,
                s.last_seen_at,
                s.expires_at,
                s.impersonator_principal_id,
                s.impersonator_login,
                s.impersonator_team_member_id,
                password_hash,
                if input.expected_totp_enabled { 1i64 } else { 0i64 },
                input.expected_sealed_secret,
            ],
            from_row,
        )
        .optional()
        .map_db()
    })
}

pub fn find_active_session_by_token_hash(
    db: &Db,
    token_hash: &str,
    now: Option<&str>,
) -> Result<Option<SessionRecord>> {
    if token_hash.len() != 64 || !token_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let at = match now {
        Some(n) => n.to_string(),
        None => now_iso(),
    };
    let lower = token_hash.to_ascii_lowercase();
    db.with_conn(|conn| {
        conn.query_row(
            &format!(
                "SELECT {SESSION_COLS} FROM sessions WHERE token_hash = ?1 AND revoked_at IS NULL AND expires_at > ?2"
            ),
            params![lower, at],
            from_row,
        )
        .optional()
        .map_db()
    })
}

pub fn touch_session(db: &Db, id: &str, now: Option<&str>) -> Result<()> {
    let sid = assert_id(id, "id")?;
    let at = match now {
        Some(n) => assert_iso_date(n, "now")?,
        None => now_iso(),
    };
    db.transaction(|tx| {
        tx.execute(
            "UPDATE sessions SET last_seen_at = ?1 WHERE id = ?2",
            params![at, sid],
        )
        .map_db()?;
        Ok(())
    })
}

pub fn mark_session_mfa_verified(db: &Db, id: &str) -> Result<SessionRecord> {
    let sid = assert_id(id, "id")?;
    let now = now_iso();
    db.transaction(|tx| {
        let row = tx
            .query_row(
                &format!(
                    "UPDATE sessions SET mfa_verified = 1, last_seen_at = ?1 WHERE id = ?2 AND revoked_at IS NULL RETURNING {SESSION_COLS}"
                ),
                params![now, sid],
                from_row,
            )
            .optional()
            .map_db()?;
        must_exist(row, "session", id)
    })
}

/// Ending access to an account in the trash must not erase enrolments or API tokens.
pub fn revoke_account_sessions(db: &Db, account_id: &str) -> Result<usize> {
    let aid = assert_id(account_id, "accountId")?;
    db.transaction(|tx| {
        tx.execute(
            "UPDATE sessions SET revoked_at = ?1 WHERE revoked_at IS NULL AND principal_id IN (SELECT id FROM principals WHERE account_id = ?2)",
            params![now_iso(), aid],
        ).map_db()
    })
}

pub fn revoke_session(db: &Db, id: &str) -> Result<()> {
    let sid = assert_id(id, "id")?;
    let now = now_iso();
    db.transaction(|tx| {
        let updated: Option<String> = tx
            .query_row(
                "UPDATE sessions SET revoked_at = coalesce(revoked_at, ?1) WHERE id = ?2 RETURNING id",
                params![now, sid],
                |r| r.get(0),
            )
            .optional()
            .map_db()?;
        must_exist(updated, "session", id)?;
        Ok(())
    })
}

pub fn revoke_all_sessions_for_principal_tx(
    conn: &Connection,
    principal_id: &str,
) -> Result<usize> {
    let pid = assert_id(principal_id, "principalId")?;
    let now = now_iso();
    conn.execute(
        "UPDATE sessions SET revoked_at = ?1 WHERE principal_id = ?2 AND revoked_at IS NULL",
        params![now, pid],
    )
    .map_db()
}

pub fn revoke_all_sessions_for_principal(db: &Db, principal_id: &str) -> Result<usize> {
    db.transaction(|tx| revoke_all_sessions_for_principal_tx(tx, principal_id))
}

pub fn revoke_other_sessions_for_principal_tx(
    conn: &Connection,
    principal_id: &str,
    except_session_id: &str,
) -> Result<usize> {
    let pid = assert_id(principal_id, "principalId")?;
    let sid = assert_id(except_session_id, "exceptSessionId")?;
    let now = now_iso();
    conn.execute(
        "UPDATE sessions SET revoked_at = ?1 WHERE principal_id = ?2 AND id <> ?3 AND revoked_at IS NULL",
        params![now, pid, sid],
    )
    .map_db()
}

pub fn revoke_other_sessions_for_principal(
    db: &Db,
    principal_id: &str,
    except_session_id: &str,
) -> Result<usize> {
    db.transaction(|tx| revoke_other_sessions_for_principal_tx(tx, principal_id, except_session_id))
}

pub fn list_sessions_for_principal(db: &Db, principal_id: &str) -> Result<Vec<SessionRecord>> {
    if !is_uuid(principal_id) {
        return Ok(Vec::new());
    }
    let pid = principal_id.to_ascii_lowercase();
    db.with_conn(|conn| {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {SESSION_COLS} FROM sessions WHERE principal_id = ?1 ORDER BY last_seen_at DESC"
            ))
            .map_db()?;
        let rows = stmt.query_map(params![pid], from_row).map_db()?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_db()?);
        }
        Ok(out)
    })
}
