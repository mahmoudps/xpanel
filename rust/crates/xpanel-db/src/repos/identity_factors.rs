use crate::client::Db;
use crate::errors::{SqliteResultExt, fail_conflict, fail_limit, fail_validation};
use crate::validation::{assert_argon2_hash, assert_id, assert_iso_date, assert_line, now_iso};
use regex::Regex;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;
use uuid::Uuid;
use xpanel_core::{Id, Result};

pub const MAX_SECURITY_QUESTIONS: usize = 5;
pub const MAX_VERIFIED_IPS: usize = 64;
pub const MAX_EXTERNAL_IDENTITIES: usize = 16;

static PROVIDER_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9-]{1,32}$").unwrap());
static VERIFIED_IP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:(?:25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])\.){3}(?:25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9]|\*)$|^[0-9a-f:]{3,45}$").unwrap()
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecurityQuestionRecord {
    pub position: i64,
    pub question: String,
    pub answer_hash: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityQuestionInput {
    pub question: String,
    pub answer_hash: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VerifiedIpSource {
    Answered,
    Added,
}

impl VerifiedIpSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Answered => "answered",
            Self::Added => "added",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedIpRecord {
    pub address: String,
    pub source: VerifiedIpSource,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalIdentityRecord {
    pub id: Id,
    pub principal_id: Id,
    pub provider_id: String,
    pub issuer: String,
    pub subject: String,
    pub label: Option<String>,
    pub created_at: String,
    pub last_used_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalIdentityFilter {
    All,
    Principal(Id),
    Provider(String),
}

fn line_bounded(value: &str, min: usize, max: usize, what: &str) -> Result<String> {
    let chars = value.chars().count();
    if chars < min || chars > max {
        return Err(fail_validation(format!("{what} is invalid")));
    }
    assert_line(value, max, what, false)
}

fn identity_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ExternalIdentityRecord> {
    Ok(ExternalIdentityRecord {
        id: row.get(0)?,
        principal_id: row.get(1)?,
        provider_id: row.get(2)?,
        issuer: row.get(3)?,
        subject: row.get(4)?,
        label: row.get(5)?,
        created_at: row.get(6)?,
        last_used_at: row.get(7)?,
    })
}

pub fn list_security_questions(db: &Db, principal_id: &str) -> Result<Vec<SecurityQuestionRecord>> {
    let pid = assert_id(principal_id, "principalId")?;
    db.with_conn(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT position, question, answer_hash, created_at
                 FROM security_questions WHERE principal_id = ?1 ORDER BY position",
            )
            .map_db()?;
        let rows = stmt
            .query_map(params![pid], |r| {
                Ok(SecurityQuestionRecord {
                    position: r.get(0)?,
                    question: r.get(1)?,
                    answer_hash: r.get(2)?,
                    created_at: r.get(3)?,
                })
            })
            .map_db()?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_db()?);
        }
        Ok(out)
    })
}

pub fn replace_security_questions(
    db: &Db,
    principal_id: &str,
    items: &[SecurityQuestionInput],
    now: Option<&str>,
) -> Result<()> {
    let pid = assert_id(principal_id, "principalId")?;
    if items.len() > MAX_SECURITY_QUESTIONS {
        return Err(fail_validation(format!(
            "at most {MAX_SECURITY_QUESTIONS} security questions are allowed"
        )));
    }
    let at = match now {
        Some(n) => assert_iso_date(n, "now")?,
        None => now_iso(),
    };
    let mut prepared = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let answer_hash = assert_argon2_hash(&item.answer_hash)?;
        let question = line_bounded(&item.question, 8, 200, "security question")?;
        prepared.push((idx as i64 + 1, question, answer_hash));
    }

    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM security_questions WHERE principal_id = ?1",
            params![pid],
        )
        .map_db()?;
        for (pos, question, answer_hash) in prepared {
            tx.execute(
                "INSERT INTO security_questions (principal_id, position, question, answer_hash, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![pid, pos, question, answer_hash, at],
            )
            .map_db()?;
        }
        Ok(())
    })
}

pub fn list_verified_ips(db: &Db, principal_id: &str) -> Result<Vec<VerifiedIpRecord>> {
    let pid = assert_id(principal_id, "principalId")?;
    db.with_conn(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT address, source, created_at
                 FROM security_verified_ips WHERE principal_id = ?1 ORDER BY created_at, address",
            )
            .map_db()?;
        let rows = stmt
            .query_map(params![pid], |r| {
                let src: String = r.get(1)?;
                let source = if src == "answered" {
                    VerifiedIpSource::Answered
                } else {
                    VerifiedIpSource::Added
                };
                Ok(VerifiedIpRecord {
                    address: r.get(0)?,
                    source,
                    created_at: r.get(2)?,
                })
            })
            .map_db()?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_db()?);
        }
        Ok(out)
    })
}

pub fn add_verified_ip(
    db: &Db,
    principal_id: &str,
    address: &str,
    source: VerifiedIpSource,
    now: Option<&str>,
) -> Result<bool> {
    let pid = assert_id(principal_id, "principalId")?;
    if !VERIFIED_IP_RE.is_match(address) {
        return Err(fail_validation("verified address is invalid"));
    }
    let at = match now {
        Some(n) => assert_iso_date(n, "now")?,
        None => now_iso(),
    };
    db.transaction(|tx| {
        let existing: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM security_verified_ips WHERE principal_id = ?1 AND address = ?2",
                params![pid, address],
                |r| r.get(0),
            )
            .optional()
            .map_db()?;
        if existing.is_some() {
            return Ok(false);
        }
        let count: i64 = tx
            .query_row(
                "SELECT count(*) FROM security_verified_ips WHERE principal_id = ?1",
                params![pid],
                |r| r.get(0),
            )
            .map_db()?;
        if count as usize >= MAX_VERIFIED_IPS {
            return Err(fail_limit(format!(
                "at most {MAX_VERIFIED_IPS} verified addresses are kept"
            )));
        }
        tx.execute(
            "INSERT INTO security_verified_ips (principal_id, address, source, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![pid, address, source.as_str(), at],
        )
        .map_db()?;
        Ok(true)
    })
}

pub fn remove_verified_ip(db: &Db, principal_id: &str, address: &str) -> Result<bool> {
    let pid = assert_id(principal_id, "principalId")?;
    db.transaction(|tx| {
        let count = tx
            .execute(
                "DELETE FROM security_verified_ips WHERE principal_id = ?1 AND address = ?2",
                params![pid, address],
            )
            .map_db()?;
        Ok(count > 0)
    })
}

pub fn find_external_identity(
    db: &Db,
    issuer: &str,
    subject: &str,
) -> Result<Option<ExternalIdentityRecord>> {
    db.with_conn(|conn| {
        conn.query_row(
            "SELECT id, principal_id, provider_id, issuer, subject, label, created_at, last_used_at
             FROM external_identities WHERE issuer = ?1 AND subject = ?2",
            params![issuer, subject],
            identity_from_row,
        )
        .optional()
        .map_db()
    })
}

pub fn list_external_identities(
    db: &Db,
    filter: &ExternalIdentityFilter,
) -> Result<Vec<ExternalIdentityRecord>> {
    db.with_conn(|conn| match filter {
        ExternalIdentityFilter::Principal(pid) => {
            let pid = assert_id(pid, "principalId")?;
            let mut stmt = conn
                .prepare(
                    "SELECT id, principal_id, provider_id, issuer, subject, label, created_at, last_used_at
                     FROM external_identities WHERE principal_id = ?1 ORDER BY created_at, id",
                )
                .map_db()?;
            let rows = stmt.query_map(params![pid], identity_from_row).map_db()?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_db()?);
            }
            Ok(out)
        }
        ExternalIdentityFilter::Provider(provider_id) => {
            let mut stmt = conn
                .prepare(
                    "SELECT id, principal_id, provider_id, issuer, subject, label, created_at, last_used_at
                     FROM external_identities WHERE provider_id = ?1 ORDER BY created_at, id",
                )
                .map_db()?;
            let rows = stmt
                .query_map(params![provider_id], identity_from_row)
                .map_db()?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_db()?);
            }
            Ok(out)
        }
        ExternalIdentityFilter::All => {
            let mut stmt = conn
                .prepare(
                    "SELECT id, principal_id, provider_id, issuer, subject, label, created_at, last_used_at
                     FROM external_identities ORDER BY created_at, id LIMIT 5000",
                )
                .map_db()?;
            let rows = stmt.query_map([], identity_from_row).map_db()?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_db()?);
            }
            Ok(out)
        }
    })
}

pub fn link_external_identity(
    db: &Db,
    principal_id: &str,
    provider_id: &str,
    issuer: &str,
    subject: &str,
    label: Option<&str>,
    now: Option<&str>,
) -> Result<ExternalIdentityRecord> {
    let pid = assert_id(principal_id, "principalId")?;
    if !PROVIDER_ID_RE.is_match(provider_id) {
        return Err(fail_validation("provider id is invalid"));
    }
    let clean_issuer = line_bounded(issuer, 9, 256, "issuer")?;
    let clean_subject = line_bounded(subject, 1, 255, "subject")?;
    let clean_label = label
        .map(|l| line_bounded(l, 1, 254, "identity label"))
        .transpose()?;
    let at = match now {
        Some(n) => assert_iso_date(n, "now")?,
        None => now_iso(),
    };

    db.transaction(|tx| {
        let taken: Option<String> = tx
            .query_row(
                "SELECT principal_id FROM external_identities WHERE issuer = ?1 AND subject = ?2",
                params![clean_issuer, clean_subject],
                |r| r.get(0),
            )
            .optional()
            .map_db()?;
        if taken.is_some() {
            return Err(fail_conflict("this external identity is already linked"));
        }
        let count: i64 = tx
            .query_row(
                "SELECT count(*) FROM external_identities WHERE principal_id = ?1",
                params![pid],
                |r| r.get(0),
            )
            .map_db()?;
        if count as usize >= MAX_EXTERNAL_IDENTITIES {
            return Err(fail_limit(format!(
                "at most {MAX_EXTERNAL_IDENTITIES} external identities can be linked"
            )));
        }
        let id = Uuid::new_v4().to_string();
        tx.query_row(
            "INSERT INTO external_identities (id, principal_id, provider_id, issuer, subject, label, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             RETURNING id, principal_id, provider_id, issuer, subject, label, created_at, last_used_at",
            params![
                id,
                pid,
                provider_id,
                clean_issuer,
                clean_subject,
                clean_label,
                at,
            ],
            identity_from_row,
        )
        .map_db()
    })
}

pub fn unlink_external_identity(
    db: &Db,
    id: &str,
    principal_id: Option<&str>,
) -> Result<Option<ExternalIdentityRecord>> {
    let eid = assert_id(id, "id")?;
    let pid = principal_id
        .map(|p| assert_id(p, "principalId"))
        .transpose()?;
    db.transaction(|tx| match pid {
        None => tx
            .query_row(
                "DELETE FROM external_identities WHERE id = ?1
                 RETURNING id, principal_id, provider_id, issuer, subject, label, created_at, last_used_at",
                params![eid],
                identity_from_row,
            )
            .optional()
            .map_db(),
        Some(p) => tx
            .query_row(
                "DELETE FROM external_identities WHERE id = ?1 AND principal_id = ?2
                 RETURNING id, principal_id, provider_id, issuer, subject, label, created_at, last_used_at",
                params![eid, p],
                identity_from_row,
            )
            .optional()
            .map_db(),
    })
}

pub fn revoke_provider_identities(db: &Db, provider_id: &str) -> Result<usize> {
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM external_identities WHERE provider_id = ?1",
            params![provider_id],
        )
        .map_db()
    })
}

pub fn touch_external_identity(db: &Db, id: &str, now: Option<&str>) -> Result<()> {
    let eid = assert_id(id, "id")?;
    let at = match now {
        Some(n) => assert_iso_date(n, "now")?,
        None => now_iso(),
    };
    db.transaction(|tx| {
        tx.execute(
            "UPDATE external_identities SET last_used_at = ?1 WHERE id = ?2",
            params![at, eid],
        )
        .map_db()?;
        Ok(())
    })
}
