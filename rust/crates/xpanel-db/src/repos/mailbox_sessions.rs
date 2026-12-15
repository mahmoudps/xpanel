use crate::client::Db;
use crate::errors::{SqliteResultExt, fail_validation};
use crate::validation::{assert_id, now_iso};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use xpanel_core::{Id, Result};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailboxSessionRecord {
    pub session_id: Id,
    pub mailbox: String,
    pub service_user_id: Id,
    pub account_id: Id,
    pub sealed_password: Option<Vec<u8>>,
    pub created_at: String,
}

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MailboxSessionRecord> {
    Ok(MailboxSessionRecord {
        session_id: row.get(0)?,
        mailbox: row.get(1)?,
        service_user_id: row.get(2)?,
        account_id: row.get(3)?,
        sealed_password: row.get(4)?,
        created_at: row.get(5)?,
    })
}

fn validate_mailbox_address(raw: &str) -> Result<String> {
    let m = raw.trim().to_ascii_lowercase();
    if !m.contains('@') || m.len() < 3 || m.len() > 254 {
        return Err(fail_validation("mailbox address is invalid"));
    }
    Ok(m)
}

pub fn save_mailbox_session(
    db: &Db,
    session_id: &str,
    mailbox: &str,
    service_user_id: &str,
    account_id: &str,
    sealed_password: &[u8],
) -> Result<MailboxSessionRecord> {
    let sid = assert_id(session_id, "sessionId")?;
    let suid = assert_id(service_user_id, "serviceUserId")?;
    let aid = assert_id(account_id, "accountId")?;
    let clean_mailbox = validate_mailbox_address(mailbox)?;
    if sealed_password.len() < 29 || sealed_password.len() > 1024 {
        return Err(fail_validation("sealed mailbox secret is invalid"));
    }
    let created_at = now_iso();
    db.transaction(|tx| {
        tx.query_row(
            "INSERT INTO mailbox_sessions (session_id, mailbox, service_user_id, account_id, sealed_password, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             RETURNING session_id, mailbox, service_user_id, account_id, sealed_password, created_at",
            params![sid, clean_mailbox, suid, aid, sealed_password, created_at],
            from_row,
        )
        .map_db()
    })
}

pub fn save_handoff_mailbox_session(
    db: &Db,
    session_id: &str,
    mailbox: &str,
    service_user_id: &str,
    account_id: &str,
) -> Result<MailboxSessionRecord> {
    let sid = assert_id(session_id, "sessionId")?;
    let suid = assert_id(service_user_id, "serviceUserId")?;
    let aid = assert_id(account_id, "accountId")?;
    let clean_mailbox = validate_mailbox_address(mailbox)?;
    let created_at = now_iso();
    db.transaction(|tx| {
        tx.query_row(
            "INSERT INTO handoff_mailbox_sessions (session_id, mailbox, service_user_id, account_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             RETURNING session_id, mailbox, service_user_id, account_id, NULL AS sealed_password, created_at",
            params![sid, clean_mailbox, suid, aid, created_at],
            from_row,
        )
        .map_db()
    })
}

pub fn get_mailbox_session(db: &Db, session_id: &str) -> Result<Option<MailboxSessionRecord>> {
    let sid = session_id.trim();
    if sid.is_empty() {
        return Ok(None);
    }
    db.with_conn(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT session_id, mailbox, service_user_id, account_id, sealed_password, created_at
                 FROM mailbox_sessions WHERE session_id = ?1
                 UNION ALL
                 SELECT session_id, mailbox, service_user_id, account_id, NULL, created_at
                 FROM handoff_mailbox_sessions WHERE session_id = ?1",
            )
            .map_db()?;
        let rows = stmt.query_map(params![sid], from_row).map_db()?;
        let mut collected = Vec::new();
        for r in rows {
            collected.push(r.map_db()?);
        }
        if collected.len() == 1 {
            Ok(collected.into_iter().next())
        } else {
            Ok(None)
        }
    })
}

pub fn delete_mailbox_session(db: &Db, session_id: &str) -> Result<()> {
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM mailbox_sessions WHERE session_id = ?1",
            params![session_id],
        )
        .map_db()?;
        tx.execute(
            "DELETE FROM handoff_mailbox_sessions WHERE session_id = ?1",
            params![session_id],
        )
        .map_db()?;
        Ok(())
    })
}
