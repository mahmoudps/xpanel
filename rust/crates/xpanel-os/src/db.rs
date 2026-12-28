//! Database SQL & policy renderers: MariaDB/MySQL privilege & trash lifecycle,
//! PostgreSQL provisioning SQL & pg_hba.conf entries, remote MySQL grants,
//! and MongoDB provisioning documents.

use serde::{Deserialize, Serialize};
use xpanel_core::Result;
pub use xpanel_core::validation::MARIADB_PRIVILEGES;
use xpanel_core::validation::assert_db_privileges;

use crate::crypto::{hex_upper, sha1};
use crate::validate::{
    assert_mariadb_user_name, assert_no_control, assert_str_max, canonical_ipv4, canonical_ipv6,
    db_grant_pattern, invalid, validation_err,
};

/// Tweak Settings: SQL keys in `server/tweak-settings.json`, with the value used when unset.
pub const TWEAK_AUTOTUNE_LIMITS: (&str, bool) = ("sql.autotuneLimits", true);
pub const TWEAK_INNODB_BY_RAM: (&str, bool) = ("sql.innodbBufferPoolByRam", false);
/// The collation, and with it the character set, and the SQL mode of every connection that names
/// none. An empty text keeps MariaDB's own; mode `0` is no mode at all.
pub const TWEAK_DEFAULT_COLLATION: &str = "sql.defaultCollation";
pub const TWEAK_DEFAULT_MODE: &str = "sql.defaultMode";

/// The options of the MariaDB server that hold the default `value` of the Tweak Setting `key`.
pub fn default_options<'a>(key: &str, value: &'a str) -> Vec<(&'static str, &'a str)> {
    match key {
        _ if value.is_empty() => Vec::new(),
        // A collation's name begins with its character set.
        TWEAK_DEFAULT_COLLATION => vec![
            (
                "character_set_server",
                value.split('_').next().unwrap_or(value),
            ),
            ("collation_server", value),
        ],
        TWEAK_DEFAULT_MODE => vec![("sql_mode", value)],
        _ => Vec::new(),
    }
}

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

/// xPanel's administrator sign-in to its database server, as its installer reads it.
pub const DATABASE_ADMIN: &str = "/etc/xpanel/mariadb-admin.cnf";
/// The root sign-in to the database server a panel built itself, written while an in-place
/// conversion works on that server and removed after it.
pub const PANEL_SIGN_IN: &str = "/var/lib/xpanel-inplace/database.cnf";

/// The client's option that signs root in to the database server during the in-place conversion of
/// such a server, by xPanel's own sign-in once there is one: the server that answers changes with
/// it. None on every other server. The client takes it as its first option only.
pub fn panel_sign_in(root: &std::path::Path) -> Option<String> {
    let there = |file: &str| root.join(file.trim_start_matches('/')).exists();
    let file = [DATABASE_ADMIN, PANEL_SIGN_IN]
        .into_iter()
        .find(|f| there(f))?;
    there(PANEL_SIGN_IN).then(|| format!("--defaults-file={file}"))
}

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
    db_grant_pattern(name)?;
    Ok(name.to_owned())
}

pub fn assert_db_user(user: &str) -> Result<String> {
    assert_mariadb_user_name(user)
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

/// The privileges a `GRANT` names for a saved list: each one spelled out, or the default set without a list.
pub fn normalize_privileges(privs: Option<&[String]>) -> Result<Vec<&'static str>> {
    let Some(list) = privs else {
        return Ok(DEFAULT_DB_PRIVILEGES.to_vec());
    };
    let saved = assert_db_privileges(list)?;
    Ok(MARIADB_PRIVILEGES
        .iter()
        .copied()
        .filter(|p| saved[0] == "ALL PRIVILEGES" || saved.iter().any(|s| s == p))
        .collect())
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

/// What every MariaDB or MySQL dump this product runs is made with, on this server and on a source:
/// one consistent read without locks, the routines, triggers and events beside the rows, binary
/// values as text, and a character set that holds every character.
pub const DUMP_OPTIONS: [&str; 7] = [
    "--single-transaction",
    "--quick",
    "--routines",
    "--triggers",
    "--events",
    "--hex-blob",
    "--default-character-set=utf8mb4",
];

/// The MariaDB user that the views, routines, triggers and events of a loaded dump run as. It
/// reaches this one database and cannot sign in. No account's own user has a name that ends so
/// (`assert_mariadb_user_name`).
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MongoProvisionInput {
    pub db: String,
    pub user: String,
    #[serde(default)]
    pub read_only: bool,
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_DB_PRIVILEGES, MARIADB_PRIVILEGES, ed25519_user, normalize_privileges};

    #[test]
    fn a_grant_spells_out_the_saved_privileges() {
        let named = |list: &[&str]| {
            normalize_privileges(Some(
                &list.iter().map(|p| (*p).to_string()).collect::<Vec<_>>(),
            ))
        };
        assert_eq!(named(&["ALL PRIVILEGES"]).unwrap(), MARIADB_PRIVILEGES);
        assert_eq!(named(&["all"]).unwrap(), MARIADB_PRIVILEGES);
        assert_eq!(named(&["update", "SELECT"]).unwrap(), ["SELECT", "UPDATE"]);
        assert_eq!(normalize_privileges(None).unwrap(), DEFAULT_DB_PRIVILEGES);
        assert!(named(&[]).is_err());
        assert!(named(&["SUPER"]).is_err());
    }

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
