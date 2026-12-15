use crate::client::Db;
use crate::errors::{SqliteResultExt, fail_conflict, fail_validation};
use crate::validation::{
    assert_argon2_hash, assert_id, assert_ip, assert_iso_date, assert_line, assert_sha256_hex,
    now_iso, parse_iso_ms,
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use xpanel_core::{Id, Result};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamCredential {
    pub member_id: Id,
    pub account_id: Id,
    pub password_hash: Option<String>,
    pub password_set_at: Option<String>,
    pub link_expires_at: Option<String>,
    pub last_login_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamSessionRecord {
    pub id: Id,
    pub member_id: Id,
    pub account_id: Id,
    pub owner_principal_id: Id,
    pub login: String,
    pub ip: Option<String>,
    pub created_at: String,
    pub last_seen_at: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTeamSession {
    pub member_id: Id,
    pub account_id: Id,
    pub owner_principal_id: Id,
    pub login: String,
    pub token_hash: String,
    pub expected_password_hash: String,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
    pub now: Option<String>,
    pub expires_at: String,
}

fn credential_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TeamCredential> {
    Ok(TeamCredential {
        member_id: row.get(0)?,
        account_id: row.get(1)?,
        password_hash: row.get(2)?,
        password_set_at: row.get(3)?,
        link_expires_at: row.get(4)?,
        last_login_at: row.get(5)?,
    })
}

fn session_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TeamSessionRecord> {
    Ok(TeamSessionRecord {
        id: row.get(0)?,
        member_id: row.get(1)?,
        account_id: row.get(2)?,
        owner_principal_id: row.get(3)?,
        login: row.get(4)?,
        ip: row.get(5)?,
        created_at: row.get(6)?,
        last_seen_at: row.get(7)?,
        expires_at: row.get(8)?,
    })
}

pub fn get_team_credential(db: &Db, member_id: &str) -> Result<Option<TeamCredential>> {
    let mid = assert_id(member_id, "memberId")?;
    db.with_conn(|conn| {
        conn.query_row(
            "SELECT member_id, account_id, password_hash, password_set_at, link_expires_at, last_login_at
             FROM team_credentials WHERE member_id = ?1",
            params![mid],
            credential_from_row,
        )
        .optional()
        .map_db()
    })
}

pub fn list_team_credentials(db: &Db, account_id: &str) -> Result<Vec<TeamCredential>> {
    let aid = assert_id(account_id, "accountId")?;
    db.with_conn(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT member_id, account_id, password_hash, password_set_at, link_expires_at, last_login_at
                 FROM team_credentials WHERE account_id = ?1 ORDER BY member_id",
            )
            .map_db()?;
        let rows = stmt
            .query_map(params![aid], credential_from_row)
            .map_db()?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_db()?);
        }
        Ok(out)
    })
}

pub fn save_team_password_link(
    db: &Db,
    member_id: &str,
    account_id: &str,
    link_hash: &str,
    expires_at: &str,
    now: Option<&str>,
) -> Result<()> {
    let mid = assert_id(member_id, "memberId")?;
    let aid = assert_id(account_id, "accountId")?;
    let lhash = assert_sha256_hex(link_hash, "linkHash")?;
    let exp = assert_iso_date(expires_at, "expiresAt")?;
    let at = match now {
        Some(n) => assert_iso_date(n, "now")?,
        None => now_iso(),
    };
    if parse_iso_ms(&exp, "expiresAt")? <= parse_iso_ms(&at, "now")? {
        return Err(fail_validation(
            "the password link must expire in the future",
        ));
    }
    db.transaction(|tx| {
        let updated: Option<String> = tx
            .query_row(
                "INSERT INTO team_credentials (member_id, account_id, link_hash, link_expires_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5)
                 ON CONFLICT (member_id) DO UPDATE SET
                   link_hash = excluded.link_hash,
                   link_expires_at = excluded.link_expires_at,
                   updated_at = excluded.updated_at
                 WHERE team_credentials.account_id = excluded.account_id
                 RETURNING member_id",
                params![mid, aid, lhash, exp, at],
                |r| r.get(0),
            )
            .optional()
            .map_db()?;
        if updated.is_none() {
            return Err(fail_conflict(
                "the team credential belongs to another account",
            ));
        }
        Ok(())
    })
}

pub fn find_team_password_link(
    db: &Db,
    link_hash: &str,
    now: Option<&str>,
) -> Result<Option<(Id, Id)>> {
    let lhash = assert_sha256_hex(link_hash, "linkHash")?;
    let at = match now {
        Some(n) => assert_iso_date(n, "now")?,
        None => now_iso(),
    };
    db.with_conn(|conn| {
        conn.query_row(
            "SELECT member_id, account_id FROM team_credentials WHERE link_hash = ?1 AND link_expires_at > ?2",
            params![lhash, at],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_db()
    })
}

pub fn consume_team_password_link(
    db: &Db,
    member_id: &str,
    link_hash: &str,
    password_hash: &str,
    now: Option<&str>,
) -> Result<bool> {
    let mid = assert_id(member_id, "memberId")?;
    let lhash = assert_sha256_hex(link_hash, "linkHash")?;
    let phash = assert_argon2_hash(password_hash)?;
    let at = match now {
        Some(n) => assert_iso_date(n, "now")?,
        None => now_iso(),
    };
    db.transaction(|tx| {
        let updated: Option<String> = tx
            .query_row(
                "UPDATE team_credentials
                 SET password_hash = ?1, password_set_at = ?2, link_hash = NULL, link_expires_at = NULL, updated_at = ?2
                 WHERE member_id = ?3 AND link_hash = ?4 AND link_expires_at > ?2
                 RETURNING member_id",
                params![phash, at, mid, lhash],
                |r| r.get(0),
            )
            .optional()
            .map_db()?;
        if updated.is_none() {
            return Ok(false);
        }
        tx.execute(
            "UPDATE team_sessions SET revoked_at = ?1 WHERE member_id = ?2 AND revoked_at IS NULL",
            params![at, mid],
        )
        .map_db()?;
        Ok(true)
    })
}

pub fn create_team_session(db: &Db, input: &NewTeamSession) -> Result<Option<TeamSessionRecord>> {
    let mid = assert_id(&input.member_id, "memberId")?;
    let aid = assert_id(&input.account_id, "accountId")?;
    let owner_pid = assert_id(&input.owner_principal_id, "ownerPrincipalId")?;
    let login = assert_line(&input.login, 128, "login", false)?.to_ascii_lowercase();
    let token_hash = assert_sha256_hex(&input.token_hash, "tokenHash")?;
    let expected_ph = assert_argon2_hash(&input.expected_password_hash)?;
    let ip = input
        .ip
        .as_deref()
        .map(|s| assert_ip(s, "ip"))
        .transpose()?;
    let user_agent = input
        .user_agent
        .as_deref()
        .map(|s| {
            let t: String = s.chars().take(512).collect();
            assert_line(&t, 512, "userAgent", true)
        })
        .transpose()?;
    let at = match input.now.as_deref() {
        Some(n) => assert_iso_date(n, "now")?,
        None => now_iso(),
    };
    let exp = assert_iso_date(&input.expires_at, "expiresAt")?;
    let id = Uuid::new_v4().to_string();

    db.transaction(|tx| {
        let session = tx
            .query_row(
                "INSERT INTO team_sessions (
                   id, member_id, account_id, owner_principal_id, login, token_hash, ip, user_agent,
                   created_at, last_seen_at, expires_at
                 )
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?10
                 FROM team_credentials
                 WHERE member_id = ?2 AND account_id = ?3 AND password_hash = ?11
                 RETURNING id, member_id, account_id, owner_principal_id, login, ip, created_at, last_seen_at, expires_at",
                params![id, mid, aid, owner_pid, login, token_hash, ip, user_agent, at, exp, expected_ph],
                session_from_row,
            )
            .optional()
            .map_db()?;
        let Some(rec) = session else {
            return Ok(None);
        };
        tx.execute(
            "UPDATE team_credentials SET last_login_at = ?1 WHERE member_id = ?2",
            params![at, mid],
        )
        .map_db()?;
        Ok(Some(rec))
    })
}

pub fn find_active_team_session(
    db: &Db,
    token_hash: &str,
    now: Option<&str>,
) -> Result<Option<TeamSessionRecord>> {
    if token_hash.len() != 64 || !token_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let lower = token_hash.to_ascii_lowercase();
    let at = match now {
        Some(n) => assert_iso_date(n, "now")?,
        None => now_iso(),
    };
    db.with_conn(|conn| {
        conn.query_row(
            "SELECT id, member_id, account_id, owner_principal_id, login, ip, created_at, last_seen_at, expires_at
             FROM team_sessions
             WHERE token_hash = ?1 AND revoked_at IS NULL AND expires_at > ?2",
            params![lower, at],
            session_from_row,
        )
        .optional()
        .map_db()
    })
}

pub fn touch_team_session(db: &Db, id: &str, now: Option<&str>) -> Result<()> {
    let sid = assert_id(id, "id")?;
    let at = match now {
        Some(n) => assert_iso_date(n, "now")?,
        None => now_iso(),
    };
    db.transaction(|tx| {
        tx.execute(
            "UPDATE team_sessions SET last_seen_at = ?1 WHERE id = ?2 AND revoked_at IS NULL",
            params![at, sid],
        )
        .map_db()?;
        Ok(())
    })
}

pub fn revoke_team_session(db: &Db, id: &str, now: Option<&str>) -> Result<()> {
    let sid = assert_id(id, "id")?;
    let at = match now {
        Some(n) => assert_iso_date(n, "now")?,
        None => now_iso(),
    };
    db.transaction(|tx| {
        tx.execute(
            "UPDATE team_sessions SET revoked_at = coalesce(revoked_at, ?1) WHERE id = ?2",
            params![at, sid],
        )
        .map_db()?;
        Ok(())
    })
}

pub fn revoke_team_member_sessions(db: &Db, member_id: &str, now: Option<&str>) -> Result<usize> {
    let mid = assert_id(member_id, "memberId")?;
    let at = match now {
        Some(n) => assert_iso_date(n, "now")?,
        None => now_iso(),
    };
    db.transaction(|tx| {
        tx.execute(
            "UPDATE team_sessions SET revoked_at = ?1 WHERE member_id = ?2 AND revoked_at IS NULL",
            params![at, mid],
        )
        .map_db()
    })
}

pub fn clear_team_password_link(db: &Db, member_id: &str, now: Option<&str>) -> Result<()> {
    let mid = assert_id(member_id, "memberId")?;
    let at = match now {
        Some(n) => assert_iso_date(n, "now")?,
        None => now_iso(),
    };
    db.transaction(|tx| {
        tx.execute(
            "UPDATE team_credentials SET link_hash = NULL, link_expires_at = NULL, updated_at = ?1
             WHERE member_id = ?2 AND link_hash IS NOT NULL",
            params![at, mid],
        )
        .map_db()?;
        Ok(())
    })
}

pub fn delete_team_credential(db: &Db, member_id: &str) -> Result<()> {
    let mid = assert_id(member_id, "memberId")?;
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM team_credentials WHERE member_id = ?1",
            params![mid],
        )
        .map_db()?;
        Ok(())
    })
}
