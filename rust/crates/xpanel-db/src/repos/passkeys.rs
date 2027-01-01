use crate::client::Db;
use crate::errors::{SqliteResultExt, fail_conflict, fail_limit, fail_validation};
use crate::validation::{assert_id, assert_line, now_iso};
use rusqlite::{OptionalExtension, params};
use uuid::Uuid;
use xpanel_core::{Id, Result};

pub const MAX_PASSKEYS: usize = 16;
pub const MAX_PASSKEY_NAME: usize = 64;

/// The mailbox a passkey opens, as it was when the passkey was added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasskeyMailbox {
    pub address: String,
    pub service_user_id: Id,
    /// SHA-256 of the mailbox's saved password hash.
    pub password_digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasskeyRecord {
    pub id: Id,
    pub principal_id: Id,
    pub credential_id: String,
    pub credential: String,
    pub host: String,
    pub name: String,
    pub mailbox: Option<PasskeyMailbox>,
    pub created_at: String,
    pub last_used_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NewPasskey {
    pub principal_id: Id,
    pub credential_id: String,
    pub credential: String,
    pub host: String,
    pub name: String,
    pub mailbox: Option<PasskeyMailbox>,
}

const COLUMNS: &str = "id, principal_id, credential_id, credential, host, name, mailbox, service_user_id, password_digest, created_at, last_used_at";

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PasskeyRecord> {
    let mailbox: (Option<String>, Option<String>, Option<String>) =
        (row.get(6)?, row.get(7)?, row.get(8)?);
    Ok(PasskeyRecord {
        id: row.get(0)?,
        principal_id: row.get(1)?,
        credential_id: row.get(2)?,
        credential: row.get(3)?,
        host: row.get(4)?,
        name: row.get(5)?,
        mailbox: match mailbox {
            (Some(address), Some(service_user_id), Some(password_digest)) => Some(PasskeyMailbox {
                address,
                service_user_id,
                password_digest,
            }),
            _ => None,
        },
        created_at: row.get(9)?,
        last_used_at: row.get(10)?,
    })
}

/// A user's passkeys, or everybody's.
pub fn list_passkeys(db: &Db, principal_id: Option<&str>) -> Result<Vec<PasskeyRecord>> {
    let pid = principal_id
        .map(|p| assert_id(p, "principalId"))
        .transpose()?;
    db.with_conn(|conn| {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {COLUMNS} FROM passkeys WHERE ?1 IS NULL OR principal_id = ?1
                 ORDER BY created_at, id LIMIT 5000"
            ))
            .map_db()?;
        let rows = stmt.query_map(params![pid], from_row).map_db()?;
        rows.map(|r| r.map_db()).collect()
    })
}

pub fn find_passkey(db: &Db, credential_id: &str) -> Result<Option<PasskeyRecord>> {
    db.with_conn(|conn| {
        conn.query_row(
            &format!("SELECT {COLUMNS} FROM passkeys WHERE credential_id = ?1"),
            params![credential_id],
            from_row,
        )
        .optional()
        .map_db()
    })
}

pub fn add_passkey(db: &Db, new: &NewPasskey) -> Result<PasskeyRecord> {
    let pid = assert_id(&new.principal_id, "principalId")?;
    let name = assert_line(new.name.trim(), MAX_PASSKEY_NAME, "passkey name", false)?;
    if name.is_empty() {
        return Err(fail_validation("passkey name is invalid"));
    }
    db.transaction(|tx| {
        let (taken, count): (i64, i64) = tx
            .query_row(
                "SELECT count(*) FILTER (WHERE credential_id = ?1), count(*) FILTER (WHERE principal_id = ?2)
                 FROM passkeys",
                params![new.credential_id, pid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_db()?;
        if taken > 0 {
            return Err(fail_conflict("this passkey is already added"));
        }
        if count as usize >= MAX_PASSKEYS {
            return Err(fail_limit(format!(
                "at most {MAX_PASSKEYS} passkeys can be added"
            )));
        }
        let mailbox = new.mailbox.as_ref();
        tx.query_row(
            &format!(
                "INSERT INTO passkeys ({COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL)
                 RETURNING {COLUMNS}"
            ),
            params![
                Uuid::new_v4().to_string(),
                pid,
                new.credential_id,
                new.credential,
                new.host,
                name,
                mailbox.map(|m| &m.address),
                mailbox.map(|m| &m.service_user_id),
                mailbox.map(|m| &m.password_digest),
                now_iso(),
            ],
            from_row,
        )
        .map_db()
    })
}

/// Writes down a use and the counter the device gave with it. False when the passkey was removed,
/// or used by someone else, since `seen` was read.
pub fn use_passkey(db: &Db, seen: &PasskeyRecord, credential: &str) -> Result<bool> {
    db.transaction(|tx| {
        let changed = tx
            .execute(
                "UPDATE passkeys SET credential = ?1, last_used_at = ?2 WHERE id = ?3 AND credential = ?4",
                params![credential, now_iso(), seen.id, seen.credential],
            )
            .map_db()?;
        Ok(changed == 1)
    })
}

/// Removes one passkey, only of `principal_id` when it is given.
pub fn remove_passkey(
    db: &Db,
    id: &str,
    principal_id: Option<&str>,
) -> Result<Option<PasskeyRecord>> {
    let id = assert_id(id, "id")?;
    let pid = principal_id
        .map(|p| assert_id(p, "principalId"))
        .transpose()?;
    db.transaction(|tx| {
        tx.query_row(
            &format!(
                "DELETE FROM passkeys WHERE id = ?1 AND (?2 IS NULL OR principal_id = ?2) RETURNING {COLUMNS}"
            ),
            params![id, pid],
            from_row,
        )
        .optional()
        .map_db()
    })
}
