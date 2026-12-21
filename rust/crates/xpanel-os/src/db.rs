//! Database SQL & policy renderers: MariaDB/MySQL privilege & trash lifecycle,
//! PostgreSQL provisioning SQL & pg_hba.conf entries, remote MySQL grants,
//! and MongoDB provisioning documents.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use xpanel_core::rules::DB_USER_MAX;
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::crypto::{hex_upper, sha1};
use crate::types::{HostAction, SqlEngine};
use crate::validate::{
    assert_no_control, assert_str_max, canonical_ipv4, canonical_ipv6, db_grant_pattern, invalid,
    parse_cidr_strict, validate_username, validation_err,
};

pub const MARIADB_PRIVILEGES: &[&str] = &[
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "CREATE",
    "DROP",
    "INDEX",
    "ALTER",
    "CREATE TEMPORARY TABLES",
    "LOCK TABLES",
    "EXECUTE",
    "CREATE VIEW",
    "SHOW VIEW",
    "CREATE ROUTINE",
    "ALTER ROUTINE",
    "EVENT",
    "TRIGGER",
    "REFERENCES",
];

/// Tweak Settings: SQL keys in `server/tweak-settings.json`, with the value used when unset.
pub const TWEAK_AUTOTUNE_LIMITS: (&str, bool) = ("sql.autotuneLimits", true);
pub const TWEAK_INNODB_BY_RAM: (&str, bool) = ("sql.innodbBufferPoolByRam", false);

pub const DEFAULT_DB_PRIVILEGES: &[&str] = &[
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "CREATE",
    "DROP",
    "INDEX",
    "ALTER",
    "CREATE TEMPORARY TABLES",
    "LOCK TABLES",
    "EXECUTE",
    "CREATE VIEW",
    "SHOW VIEW",
    "CREATE ROUTINE",
    "ALTER ROUTINE",
    "EVENT",
    "TRIGGER",
];

pub fn quote_ident(name: &str) -> Result<String> {
    assert_no_control("SQL identifier", name, 128)?;
    if name.is_empty() {
        return Err(validation_err("SQL identifier cannot be empty"));
    }
    Ok(format!("`{}`", name.replace('`', "``")))
}

pub fn quote_string(val: &str) -> Result<String> {
    if val.contains('\0') {
        return Err(validation_err("SQL string cannot contain NUL byte"));
    }
    let escaped = val
        .replace('\\', "\\\\")
        .replace('\'', "''")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    Ok(format!("'{escaped}'"))
}

pub fn assert_database_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    let _ = db_grant_pattern(trimmed)?;
    Ok(trimmed.to_string())
}

pub fn assert_db_user(user: &str) -> Result<String> {
    let trimmed = user.trim();
    if trimmed.is_empty() || trimmed.len() > DB_USER_MAX {
        return Err(invalid(
            "database user",
            user,
            &format!("must be 1..={DB_USER_MAX} characters"),
        ));
    }
    let _ = db_grant_pattern(trimmed)?;
    Ok(trimmed.to_string())
}

/// A MariaDB account host the panel manages: localhost, an exact IP address, or an IPv4
/// `address/netmask` network. Any-host (`%`) patterns and DNS names are refused.
pub fn assert_db_host(host: &str) -> Result<String> {
    let h = host.trim();
    if matches!(h, "localhost" | "127.0.0.1" | "::1") {
        return Ok(h.to_string());
    }
    if let Some((ip, mask)) = h.split_once('/') {
        let ip = canonical_ipv4(ip, "database host network")?;
        let mask = canonical_ipv4(mask, "database host netmask")?;
        let bits: u32 = mask
            .parse::<std::net::Ipv4Addr>()
            .map(u32::from)
            .unwrap_or(0);
        if bits == 0 || bits.leading_ones() + bits.trailing_zeros() != 32 {
            return Err(invalid(
                "database host",
                host,
                "netmask must be contiguous and not empty",
            ));
        }
        return Ok(format!("{ip}/{mask}"));
    }
    if let Ok(v4) = canonical_ipv4(h, "database host IPv4") {
        return Ok(v4);
    }
    canonical_ipv6(h, "database host IPv6").map_err(|_| {
        invalid(
            "database host",
            host,
            "use localhost, an exact IP address or an IPv4 address/netmask",
        )
    })
}

pub fn normalize_privileges(privs: Option<&[String]>) -> Result<Vec<&'static str>> {
    let Some(list) = privs else {
        return Ok(DEFAULT_DB_PRIVILEGES.to_vec());
    };
    if list.is_empty() {
        return Err(validation_err("privileges list cannot be empty"));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in list {
        let upper = raw.trim().to_ascii_uppercase();
        if upper == "ALL" || upper == "ALL PRIVILEGES" {
            return Ok(MARIADB_PRIVILEGES.to_vec());
        }
        let matched = MARIADB_PRIVILEGES
            .iter()
            .copied()
            .find(|&p| p == upper)
            .ok_or_else(|| invalid("MariaDB privilege", raw, "disallowed or unknown privilege"))?;
        if seen.insert(matched) {
            out.push(matched);
        }
    }
    Ok(out)
}

pub fn mysql_native_password_hash(password: &str) -> Result<String> {
    assert_str_max("database password", password, 256)?;
    if password.is_empty() {
        return Err(validation_err("database password cannot be empty"));
    }
    let stage1 = sha1(password.as_bytes());
    let stage2 = sha1(&stage1);
    Ok(format!("*{}", hex_upper(&stage2)))
}

pub fn create_database(
    name: &str,
    charset: Option<&str>,
    collation: Option<&str>,
) -> Result<Vec<String>> {
    let db = assert_database_name(name)?;
    let cs = charset.unwrap_or("utf8mb4");
    let col = collation.unwrap_or("utf8mb4_unicode_ci");
    if !cs.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(invalid("charset", cs, "invalid charset name"));
    }
    if !col.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(invalid("collation", col, "invalid collation name"));
    }
    Ok(vec![format!(
        "CREATE DATABASE IF NOT EXISTS {} CHARACTER SET {} COLLATE {};",
        quote_ident(&db)?,
        cs,
        col
    )])
}

pub fn create_user(
    user: &str,
    host: &str,
    password_or_hash: &str,
    is_native_hash: bool,
) -> Result<Vec<String>> {
    let u = assert_db_user(user)?;
    let h = assert_db_host(host)?;
    let hash = if is_native_hash {
        if !password_or_hash.starts_with('*')
            || password_or_hash.len() != 41
            || !password_or_hash[1..].bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(invalid(
                "mysql_native_password hash",
                "[redacted]",
                "expected *<40 hex chars>",
            ));
        }
        password_or_hash.to_ascii_uppercase()
    } else {
        mysql_native_password_hash(password_or_hash)?
    };
    Ok(vec![format!(
        "CREATE USER IF NOT EXISTS {}@{} IDENTIFIED VIA mysql_native_password USING {};",
        quote_string(&u)?,
        quote_string(&h)?,
        quote_string(&hash)?
    )])
}

pub fn set_user_password(
    user: &str,
    host: &str,
    password_or_hash: &str,
    is_native_hash: bool,
) -> Result<Vec<String>> {
    let u = assert_db_user(user)?;
    let h = assert_db_host(host)?;
    let hash = if is_native_hash {
        if !password_or_hash.starts_with('*')
            || password_or_hash.len() != 41
            || !password_or_hash[1..].bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(invalid(
                "mysql_native_password hash",
                "[redacted]",
                "expected *<40 hex chars>",
            ));
        }
        password_or_hash.to_ascii_uppercase()
    } else {
        mysql_native_password_hash(password_or_hash)?
    };
    Ok(vec![format!(
        "SET PASSWORD FOR {}@{} = {};",
        quote_string(&u)?,
        quote_string(&h)?,
        quote_string(&hash)?
    )])
}

/// An `ed25519` user from its stored hash (43 base64 characters, as `mysql.user` keeps it):
/// created when missing, then altered so an existing user converges to the same hash.
pub fn ed25519_user(user: &str, host: &str, hash: &str) -> Result<Vec<String>> {
    let u = assert_db_user(user)?;
    let h = assert_db_host(host)?;
    if hash.len() != 43
        || !hash
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
    {
        return Err(invalid(
            "ed25519 hash",
            "[redacted]",
            "expected 43 base64 characters",
        ));
    }
    let target = format!("{}@{}", quote_string(&u)?, quote_string(&h)?);
    let using = quote_string(hash)?;
    Ok(vec![
        format!("CREATE USER IF NOT EXISTS {target} IDENTIFIED VIA ed25519 USING {using};"),
        format!("ALTER USER {target} IDENTIFIED VIA ed25519 USING {using};"),
    ])
}

pub fn drop_user(user: &str, host: &str) -> Result<Vec<String>> {
    let u = assert_db_user(user)?;
    let h = assert_db_host(host)?;
    Ok(vec![format!(
        "DROP USER IF EXISTS {}@{};",
        quote_string(&u)?,
        quote_string(&h)?
    )])
}

pub fn grant_privileges(
    db: &str,
    user: &str,
    host: &str,
    privileges: Option<&[String]>,
) -> Result<Vec<String>> {
    let d = assert_database_name(db)?;
    let u = assert_db_user(user)?;
    let h = assert_db_host(host)?;
    let privs = normalize_privileges(privileges)?;
    let pat = db_grant_pattern(&d)?;
    Ok(vec![format!(
        "GRANT {} ON {}.* TO {}@{};",
        privs.join(", "),
        quote_ident(&pat)?,
        quote_string(&u)?,
        quote_string(&h)?
    )])
}

pub fn revoke_privileges(
    db: &str,
    user: &str,
    host: &str,
    privileges: Option<&[String]>,
) -> Result<Vec<String>> {
    let d = assert_database_name(db)?;
    let u = assert_db_user(user)?;
    let h = assert_db_host(host)?;
    let privs = normalize_privileges(privileges)?;
    let pat = db_grant_pattern(&d)?;
    Ok(vec![format!(
        "REVOKE {} ON {}.* FROM {}@{};",
        privs.join(", "),
        quote_ident(&pat)?,
        quote_string(&u)?,
        quote_string(&h)?
    )])
}

pub fn account_database_pattern(username: &str) -> Result<String> {
    let u = validate_username(username)?;
    Ok(format!("{u}\\_%"))
}

pub fn account_wildcard_grant(username: &str, host: Option<&str>) -> Result<Vec<String>> {
    let u = validate_username(username)?;
    let h = assert_db_host(host.unwrap_or("localhost"))?;
    let pat = account_database_pattern(&u)?;
    Ok(vec![format!(
        "GRANT {} ON {}.* TO {}@{};",
        DEFAULT_DB_PRIVILEGES.join(", "),
        quote_ident(&pat)?,
        quote_string(&u)?,
        quote_string(&h)?
    )])
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbGrantSpec {
    pub db: String,
    pub user: String,
    #[serde(default = "default_localhost")]
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privileges: Option<Vec<String>>,
}

fn default_localhost() -> String {
    "localhost".to_string()
}

pub fn account_user_grants(username: &str, grants: &[DbGrantSpec]) -> Result<Vec<String>> {
    let u = validate_username(username)?;
    let prefix = format!("{u}_");
    let mut stmts = Vec::new();
    for g in grants {
        if !g.db.starts_with(&prefix) {
            return Err(invalid(
                "database",
                &g.db,
                &format!("must belong to account \"{u}\""),
            ));
        }
        if !g.user.starts_with(&prefix) && g.user != u {
            return Err(invalid(
                "db user",
                &g.user,
                &format!("must belong to account \"{u}\""),
            ));
        }
        stmts.extend(grant_privileges(
            &g.db,
            &g.user,
            &g.host,
            g.privileges.as_deref(),
        )?);
    }
    Ok(stmts)
}

/// The MariaDB user that the views, routines, triggers and events of a loaded dump run as. It
/// reaches this one database and cannot sign in. No account's own user has a dot in its name.
pub fn definer_user(db: &str) -> String {
    format!("{db}.definer")
}

pub fn drop_database(name: &str) -> Result<Vec<String>> {
    let db = assert_database_name(name)?;
    Ok(vec![
        format!("DROP DATABASE IF EXISTS {};", quote_ident(&db)?),
        format!(
            "DROP USER IF EXISTS {}@'localhost';",
            quote_string(&definer_user(&db))?
        ),
    ])
}

/// Comment that marks a database as trashed (`Some(iso)`) or clears the mark (`None`).
pub fn database_trash_comment(name: &str, trashed_at: Option<&str>) -> Result<Vec<String>> {
    let d = assert_database_name(name)?;
    let comment = trashed_at.map_or(String::new(), |at| format!("xpanel-trash:{at}"));
    Ok(vec![format!(
        "ALTER DATABASE {} COMMENT = {};",
        quote_ident(&d)?,
        quote_string(&comment)?
    )])
}

pub fn sql_action(engine: SqlEngine, statements: Vec<String>) -> Result<HostAction> {
    if statements.is_empty() {
        return Err(validation_err("SQL action requires at least one statement"));
    }
    Ok(HostAction::Sql { engine, statements })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteMysqlGrantInput {
    pub db: String,
    pub user: String,
    pub allowed_hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privileges: Option<Vec<String>>,
}

pub fn render_remote_mysql_grants_sql(input: &RemoteMysqlGrantInput) -> Result<Vec<String>> {
    let mut stmts = Vec::new();
    for raw_host in &input.allowed_hosts {
        let host = assert_db_host(raw_host)?;
        if let Some(hash) = &input.password_hash {
            stmts.extend(create_user(&input.user, &host, hash, true)?);
        }
        stmts.extend(grant_privileges(
            &input.db,
            &input.user,
            &host,
            input.privileges.as_deref(),
        )?);
    }
    Ok(stmts)
}

// =================================================================================================
// PostgreSQL & MongoDB (packages/render/src/extended/index.ts)
// =================================================================================================

fn quote_pg_ident(name: &str) -> Result<String> {
    assert_no_control("PostgreSQL identifier", name, 63)?;
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(invalid(
            "PostgreSQL identifier",
            name,
            "must contain only [a-z0-9_]",
        ));
    }
    Ok(format!("\"{name}\""))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostgresProvisionInput {
    pub db: String,
    pub role: String,
    #[serde(default = "default_pg_encoding")]
    pub encoding: String,
}

fn default_pg_encoding() -> String {
    "UTF8".to_string()
}

pub fn render_postgres_provision_sql(input: &PostgresProvisionInput) -> Result<Vec<String>> {
    let db = assert_database_name(&input.db)?;
    let role = assert_db_user(&input.role)?;
    let q_role = quote_pg_ident(&role)?;
    let q_db = quote_pg_ident(&db)?;
    if !matches!(input.encoding.as_str(), "UTF8" | "SQL_ASCII" | "LATIN1") {
        return Err(invalid(
            "encoding",
            &input.encoding,
            "unsupported PostgreSQL encoding",
        ));
    }
    Ok(vec![
        format!(
            "DO $$ BEGIN IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = {}) THEN CREATE ROLE {q_role} LOGIN; END IF; END $$;",
            quote_string(&role)?
        ),
        format!(
            "CREATE DATABASE {q_db} OWNER {q_role} ENCODING {};",
            quote_string(&input.encoding)?
        ),
        format!("REVOKE ALL ON DATABASE {q_db} FROM PUBLIC;"),
        format!("GRANT ALL PRIVILEGES ON DATABASE {q_db} TO {q_role};"),
    ])
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostgresHbaEntry {
    pub database: String,
    pub user: String,
    pub address: String,
    #[serde(default = "default_pg_auth")]
    pub method: String,
}

fn default_pg_auth() -> String {
    "scram-sha-256".to_string()
}

pub fn render_postgres_hba_entries(entries: &[PostgresHbaEntry]) -> Result<String> {
    let mut lines = vec![
        "# Managed by xPanel — pg_hba.conf host rules".to_string(),
        "local   all             postgres                                peer".to_string(),
    ];
    for e in entries {
        let db = if e.database == "sameuser" || e.database == "all" {
            e.database.clone()
        } else {
            assert_database_name(&e.database)?
        };
        let user = if e.user == "all" {
            "all".to_string()
        } else {
            assert_db_user(&e.user)?
        };
        let cidr = parse_cidr_strict(&e.address, "pg_hba address")?;
        if !matches!(e.method.as_str(), "scram-sha-256" | "md5" | "reject") {
            return Err(invalid(
                "pg_hba auth method",
                &e.method,
                "unsupported method",
            ));
        }
        lines.push(format!(
            "host    {db:<16}{user:<16}{:<24}{}",
            crate::validate::format_cidr(cidr),
            e.method
        ));
    }
    Ok(format!("{}\n", lines.join("\n")))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MongoProvisionInput {
    pub db: String,
    pub user: String,
    #[serde(default)]
    pub read_only: bool,
}

pub fn render_mongo_provision_json(input: &MongoProvisionInput) -> Result<String> {
    let db = assert_database_name(&input.db)?;
    let user = assert_db_user(&input.user)?;
    let role = if input.read_only { "read" } else { "readWrite" };
    let doc = serde_json::json!({
        "createUser": user,
        "pwd": "__XPANEL_SEALED_SECRET__",
        "roles": [
            { "role": role, "db": db }
        ],
        "mechanisms": ["SCRAM-SHA-256"],
    });
    serde_json::to_string_pretty(&doc).map_err(|e| {
        XpanelError::new(
            ErrorCode::ServiceUnavailable,
            format!("serialize mongo provision document: {e}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::ed25519_user;

    #[test]
    fn ed25519_users_take_a_quoted_43_character_hash_only() {
        let hash = "ZIgUREUg5PVgQ6LskhXmO+eZLS0nC8be6HPjYWR4YJY";
        let sql = ed25519_user("al_u", "localhost", hash).unwrap();
        assert_eq!(
            sql[0],
            format!(
                "CREATE USER IF NOT EXISTS 'al_u'@'localhost' IDENTIFIED VIA ed25519 USING '{hash}';"
            )
        );
        assert!(sql[1].starts_with("ALTER USER 'al_u'@'localhost' IDENTIFIED VIA ed25519"));
        for bad in [
            "short",
            "*0123456789ABCDEF0123456789ABCDEF01234567",
            "ZIgUREUg5PVgQ6LskhXmO+eZLS0nC8be6HPjYWR4YJ'",
        ] {
            assert!(ed25519_user("al_u", "localhost", bad).is_err(), "{bad}");
        }
    }
}
