use crate::client::Db;
use crate::errors::{SqliteResultExt, fail_conflict, fail_service_unavailable, fail_validation};
use crate::repos::util::must_exist;
use crate::validation::{
    assert_id, assert_ip, assert_iso_date, assert_line, assert_sha256_hex, format_iso_ms, is_uuid,
    normalize_cidr_or_host, now_iso, parse_iso_ms,
};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::LazyLock;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;
use xpanel_core::{Id, Result, TeamRole};

static SCOPE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z*][a-z0-9_.:*-]{0,63}$").unwrap());

/// The identity behind the principal. Neither passwords nor session credentials belong here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum TokenSubject {
    Principal {
        /// Issued on xWHM by an account that has reseller access. The account's one login holds
        /// both roles, so such a token acts only as the reseller and any other only as the account.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        reseller: bool,
    },
    Team {
        member_id: Id,
        account_id: Id,
        roles: Vec<TeamRole>,
        changed_at: String,
        password_set_at: String,
    },
    Mailbox {
        service_user_id: Id,
        account_id: Id,
        revision: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TokenDomain {
    pub id: Id,
    pub account_id: Id,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiTokenRecord {
    pub id: Id,
    pub principal_id: Id,
    pub name: String,
    pub token_hash: String,
    pub scopes: Vec<String>,
    pub allowed_ips: Vec<String>,
    /// Account ids the token is limited to; empty means the issuer's whole reach.
    pub accounts: Vec<Id>,
    pub domains: Vec<TokenDomain>,
    pub subject: TokenSubject,
    pub expires_at: String,
    pub last_used_at: Option<String>,
    pub last_used_ip: Option<String>,
    pub created_at: String,
    pub revoked_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewApiToken {
    pub principal_id: Id,
    pub name: String,
    pub token_hash: String,
    pub scopes: Vec<String>,
    pub allowed_ips: Vec<String>,
    pub accounts: Vec<Id>,
    pub domains: Vec<TokenDomain>,
    pub subject: TokenSubject,
    pub expires_at: String,
}

const TOKEN_COLS: &str = "id, principal_id, name, token_hash, scopes, allowed_ips, expires_at, last_used_at, last_used_ip, created_at, revoked_at, accounts, domains, subject";

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ApiTokenRecord> {
    // An empty account or address list permits every account or address. A malformed
    // restriction must never be treated as an empty list.
    fn restriction<T: serde::de::DeserializeOwned>(
        row: &rusqlite::Row<'_>,
        column: usize,
    ) -> rusqlite::Result<T> {
        let encoded: String = row.get(column)?;
        serde_json::from_str(&encoded).map_err(|_| {
            rusqlite::Error::FromSqlConversionFailure(
                column,
                rusqlite::types::Type::Text,
                "invalid API token restrictions".into(),
            )
        })
    }
    Ok(ApiTokenRecord {
        id: row.get(0)?,
        principal_id: row.get(1)?,
        name: row.get(2)?,
        token_hash: row.get(3)?,
        scopes: restriction(row, 4)?,
        allowed_ips: restriction(row, 5)?,
        expires_at: row.get(6)?,
        last_used_at: row.get(7)?,
        last_used_ip: row.get(8)?,
        created_at: row.get(9)?,
        revoked_at: row.get(10)?,
        accounts: restriction(row, 11)?,
        domains: restriction(row, 12)?,
        subject: restriction(row, 13)?,
    })
}

pub fn create_api_token(db: &Db, input: &NewApiToken) -> Result<ApiTokenRecord> {
    let id = Uuid::new_v4().to_string();
    let principal_id = assert_id(&input.principal_id, "principalId")?;
    let name = assert_line(&input.name, 128, "name", false)?;
    let token_hash = assert_sha256_hex(&input.token_hash, "tokenHash")?;

    let mut scope_set = BTreeSet::new();
    for s in &input.scopes {
        if !SCOPE_RE.is_match(s) {
            return Err(fail_validation(format!("invalid scope: {s}")));
        }
        scope_set.insert(s.clone());
    }
    let scopes: Vec<String> = scope_set.into_iter().collect();

    let mut ip_set = BTreeSet::new();
    for ip in &input.allowed_ips {
        ip_set.insert(normalize_cidr_or_host(ip, "allowedIps")?);
    }
    let allowed_ips: Vec<String> = ip_set.into_iter().collect();
    let mut account_set = BTreeSet::new();
    for account in &input.accounts {
        account_set.insert(assert_id(account, "accounts")?);
    }
    let accounts: Vec<String> = account_set.into_iter().collect();

    let expires_at = assert_iso_date(&input.expires_at, "expiresAt")?;
    let now = now_iso();
    if parse_iso_ms(&expires_at, "expiresAt")? <= parse_iso_ms(&now, "now")? {
        return Err(fail_validation("api token expiresAt must be in the future"));
    }

    let encode = |values: &[String]| {
        serde_json::to_string(values)
            .map_err(|_| fail_service_unavailable("could not encode API token restrictions"))
    };
    let scopes_json = encode(&scopes)?;
    let ips_json = encode(&allowed_ips)?;
    let accounts_json = encode(&accounts)?;
    for domain in &input.domains {
        assert_id(&domain.id, "domainId")?;
        assert_id(&domain.account_id, "accountId")?;
    }
    let encode_error = |_| fail_service_unavailable("could not encode API token restrictions");
    let domains_json = serde_json::to_string(&input.domains).map_err(encode_error)?;
    let subject_json = serde_json::to_string(&input.subject).map_err(encode_error)?;

    db.transaction(|tx| {
        tx.query_row(
            &format!(
                "INSERT INTO api_tokens (
                   id, principal_id, name, token_hash, scopes, allowed_ips, expires_at, created_at,
                   accounts, domains, subject
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 RETURNING {TOKEN_COLS}"
            ),
            params![
                id,
                principal_id,
                name,
                token_hash,
                scopes_json,
                ips_json,
                expires_at,
                now,
                accounts_json,
                domains_json,
                subject_json,
            ],
            from_row,
        )
        .map_db()
    })
}

pub fn rename_api_token(
    db: &Db,
    id: &str,
    principal_id: &str,
    name: &str,
) -> Result<ApiTokenRecord> {
    let tid = assert_id(id, "id")?;
    let pid = assert_id(principal_id, "principalId")?;
    let clean_name = assert_line(name, 128, "name", false)?;
    db.transaction(|tx| {
        let updated = tx
            .query_row(
                &format!(
                    "UPDATE api_tokens SET name = ?3 WHERE id = ?1 AND principal_id = ?2
                     AND NOT EXISTS (
                       SELECT 1 FROM api_tokens AS other
                       WHERE other.principal_id = ?2 AND other.id <> ?1 AND lower(other.name) = lower(?3)
                         AND other.revoked_at IS NULL AND other.expires_at > ?4
                         AND json_extract(other.subject, '$.member_id') IS json_extract(api_tokens.subject, '$.member_id')
                         AND json_extract(other.subject, '$.service_user_id') IS json_extract(api_tokens.subject, '$.service_user_id')
                     )
                     RETURNING {TOKEN_COLS}"
                ),
                params![tid, pid, clean_name, now_iso()],
                from_row,
            )
            .optional()
            .map_db()?;
        if let Some(rec) = updated {
            return Ok(rec);
        }
        let owned: Option<String> = tx
            .query_row(
                "SELECT id FROM api_tokens WHERE id = ?1 AND principal_id = ?2",
                params![tid, pid],
                |r| r.get(0),
            )
            .optional()
            .map_db()?;
        must_exist(owned, "api token", id)?;
        Err(fail_conflict("this token name is already in use"))
    })
}

pub fn find_active_api_token_by_hash(
    db: &Db,
    token_hash: &str,
    now: Option<&str>,
) -> Result<Option<ApiTokenRecord>> {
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
                "SELECT {TOKEN_COLS} FROM api_tokens WHERE token_hash = ?1 AND revoked_at IS NULL AND expires_at > ?2"
            ),
            params![lower, at],
            from_row,
        )
        .optional()
        .map_db()
    })
}

pub fn record_api_token_use(db: &Db, id: &str, ip: Option<&str>) -> Result<()> {
    let tid = assert_id(id, "id")?;
    let clean_ip = ip.map(|s| assert_ip(s, "ip")).transpose()?;
    let now_dt = OffsetDateTime::now_utc();
    let now = format_iso_ms(now_dt);
    let before = format_iso_ms(now_dt - Duration::seconds(60));

    db.transaction(|tx| {
        tx.execute(
            "UPDATE api_tokens SET last_used_at = ?1, last_used_ip = ?2
             WHERE id = ?3 AND revoked_at IS NULL AND expires_at > ?1
             AND EXISTS (SELECT 1 FROM principals WHERE principals.id = api_tokens.principal_id AND disabled = 0)
             AND (last_used_at IS NULL OR last_used_at <= ?4 OR last_used_ip IS NOT ?2)",
            params![now, clean_ip, tid, before],
        )
        .map_db()?;
        Ok(())
    })
}

pub fn revoke_api_token(db: &Db, id: &str, principal_id: Option<&str>) -> Result<()> {
    let tid = assert_id(id, "id")?;
    let pid = principal_id
        .map(|p| assert_id(p, "principalId"))
        .transpose()?;
    let now = now_iso();
    db.transaction(|tx| {
        let updated: Option<String> = match pid {
            Some(p) => tx
                .query_row(
                    "UPDATE api_tokens SET revoked_at = coalesce(revoked_at, ?1) WHERE id = ?2 AND principal_id = ?3 RETURNING id",
                    params![now, tid, p],
                    |r| r.get(0),
                )
                .optional()
                .map_db()?,
            None => tx
                .query_row(
                    "UPDATE api_tokens SET revoked_at = coalesce(revoked_at, ?1) WHERE id = ?2 RETURNING id",
                    params![now, tid],
                    |r| r.get(0),
                )
                .optional()
                .map_db()?,
        };
        must_exist(updated, "api token", id)?;
        Ok(())
    })
}

pub fn revoke_all_api_tokens_for_principal_tx(
    conn: &Connection,
    principal_id: &str,
) -> Result<usize> {
    let pid = assert_id(principal_id, "principalId")?;
    let now = now_iso();
    conn.execute(
        "UPDATE api_tokens SET revoked_at = ?1 WHERE principal_id = ?2 AND revoked_at IS NULL",
        params![now, pid],
    )
    .map_db()
}

pub fn list_api_tokens_for_principal(db: &Db, principal_id: &str) -> Result<Vec<ApiTokenRecord>> {
    if !is_uuid(principal_id) {
        return Ok(Vec::new());
    }
    let pid = principal_id.to_ascii_lowercase();
    db.with_conn(|conn| {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {TOKEN_COLS} FROM api_tokens WHERE principal_id = ?1 ORDER BY created_at DESC"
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrupt_token_restrictions_are_never_unrestricted() {
        let conn = Connection::open_in_memory().unwrap();
        let decode = |values: [&str; 5]| {
            conn.query_row(
                "SELECT 'id', 'owner', 'name', 'hash', ?1, ?2, 'expiry', NULL, NULL, 'created', NULL, ?3, ?4, ?5",
                values,
                from_row,
            )
        };
        let valid = [
            r#"["server:read"]"#,
            "[]",
            "[]",
            "[]",
            r#"{"kind":"principal"}"#,
        ];
        let row = decode(valid).unwrap();
        let mut malformed_subject = valid;
        malformed_subject[4] = r#"{"kind":"principal","member_id":"ignored"}"#;
        assert!(decode(malformed_subject).is_err());
        assert_eq!(row.scopes, ["server:read"]);
        assert!(row.allowed_ips.is_empty() && row.accounts.is_empty());
        for (index, column) in [4, 5, 11, 12, 13].into_iter().enumerate() {
            for invalid in ["", "null", "{}", "[1]", "["] {
                let mut values = valid;
                values[index] = invalid;
                assert!(matches!(
                    decode(values),
                    Err(rusqlite::Error::FromSqlConversionFailure(n, _, _)) if n == column
                ));
            }
        }
    }
}
