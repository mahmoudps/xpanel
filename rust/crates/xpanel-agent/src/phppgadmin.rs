//! phpPgAdmin single sign-on, the same way as phpMyAdmin: a short-lived scoped database login,
//! a single-use ticket in a root-owned directory, and a reviewed PHP bridge that exchanges it
//! once. phpPgAdmin documents no sign-on method, so the bridge fills the session fields of its
//! own "shared credentials" login (libraries/lib.inc.php, classes/Misc.php).
//!
//! The session role only ever acts as the owner of the database it connects to: it joins the
//! owner roles and each connection starts with `SET ROLE`, so whatever it creates belongs to the
//! owner and survives the role. PostgreSQL enforces the expiry itself through `VALID UNTIL`.
//! Other databases refuse it, since xPanel revokes CONNECT from PUBLIC, and phpPgAdmin's
//! `owned_only` lists a database only when the login holds its owner role.
//!
//! The operator installs the bridge and writes the configuration below; the agent trusts it only
//! after proving the bridge byte for byte, the client scoping and the ticket directory.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{ErrorCode, OsFamily, Result};

use crate::crypto_util::{base64url_encode, hex_encode, sha256_hex};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::phpmyadmin::{
    LiveHost, SESSION_SECONDS, SignonHost, TICKET_SECONDS, group_gid, php_string, random_bytes,
    reap_tickets, safe_https_url, safe_php_path,
};
use crate::postgres::{ident, lit};
use crate::server_health::iso_millis;

pub const CONFIG_PATH: &str = "/etc/xpanel/database-web-client-phppgadmin.json";
const MAX_SSO_ROLES: usize = 1000;
const MAX_DATABASES: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PgSignonConfig {
    pub signon_url: String,
    pub ticket_directory: String,
    pub ticket_group: String,
    pub bridge_path: String,
    pub client_config_path: String,
}

pub fn installed(family: OsFamily) -> bool {
    let root = if family == OsFamily::Rhel {
        "/usr/share/phpPgAdmin"
    } else {
        "/usr/share/phppgadmin"
    };
    Path::new(&format!("{root}/index.php")).is_file()
}

/// `/var/lib/xpanel/<name>`, `/run/xpanel/<name>` or the phpMyAdmin ticket directory.
fn ticket_directory_ok(dir: &str) -> bool {
    let name = ["/var/lib/xpanel/", "/run/xpanel/"]
        .iter()
        .find_map(|root| dir.strip_prefix(root));
    dir == crate::phpmyadmin::TICKET_DIR
        || name.is_some_and(|n| {
            (1..=64).contains(&n.len())
                && n.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// Root configuration; anything unexpected keeps sign-on unavailable.
pub fn parse_config(text: &str) -> Option<PgSignonConfig> {
    let c: PgSignonConfig = serde_json::from_str(text).ok()?;
    let group_ok = c.ticket_group != "root"
        && (1..=32).contains(&c.ticket_group.len())
        && c.ticket_group
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && c.ticket_group
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'));
    (ticket_directory_ok(&c.ticket_directory)
        && group_ok
        && safe_https_url(&c.signon_url, false)
        && safe_php_path(&c.bridge_path)
        && safe_php_path(&c.client_config_path))
    .then_some(c)
}

/// The reviewed bridge. rename(2) claims a ticket atomically, so only one request can ever use it.
pub fn render_bridge(config: &PgSignonConfig) -> String {
    let head = r#"<?php
// xPanel phpPgAdmin single sign-on bridge. Installed verbatim; the xPanel agent verifies its SHA-256.
declare(strict_types=1);
header('Cache-Control: no-store');
header('Referrer-Policy: no-referrer');
header('X-Content-Type-Options: nosniff');
$deny = static function (): void { http_response_code(403); header('Content-Type: text/plain; charset=utf-8'); echo "This sign-on link is invalid, expired or already used.\n"; exit; };
if (($_SERVER['REQUEST_METHOD'] ?? '') !== 'POST') { $deny(); }
$ticket = $_POST['ticket'] ?? '';
if (!is_string($ticket) || preg_match('/\A[A-Za-z0-9_-]{43}\z/', $ticket) !== 1) { $deny(); }
"#;
    let tail = r#"$claimed = $path . '.claimed.' . bin2hex(random_bytes(8));
if (!@rename($path, $claimed)) { $deny(); }
$raw = @file_get_contents($claimed, false, null, 0, 4096);
@unlink($claimed);
$data = is_string($raw) ? json_decode($raw, true, 4) : null;
if (!is_array($data) || !is_string($data['user'] ?? null) || !is_string($data['password'] ?? null) || !is_int($data['expiresAt'] ?? null)
  || preg_match('/\Axpsso-[0-9]{10}-[0-9a-f]{12}\z/', $data['user']) !== 1 || preg_match('/\A[A-Za-z0-9_-]{32}\z/', $data['password']) !== 1 || $data['expiresAt'] < time()) { $deny(); }
session_set_cookie_params(['lifetime' => 0, 'path' => '/', 'secure' => true, 'httponly' => true, 'samesite' => 'Lax']);
session_name('PPA_ID');
session_start();
session_regenerate_id(true);
$_SESSION = ['sharedUsername' => $data['user'], 'sharedPassword' => $data['password']];
session_write_close();
header('Location: ./index.php', true, 303);
"#;
    format!(
        "{head}$path = {} . '/' . hash('sha256', $ticket);\n{tail}",
        php_string(&config.ticket_directory)
    )
}

/// The package's configuration differs between releases, so only the setting that scopes the
/// database list is required; the last assignment wins.
pub fn client_config_scoped(text: &str) -> bool {
    text.lines()
        .filter_map(|line| {
            let rest = line
                .trim_start_matches([' ', '\t'])
                .strip_prefix("$conf['owned_only']")?;
            let value = rest.trim_start_matches([' ', '\t']).strip_prefix('=')?;
            let value = value.trim_matches([' ', '\t']).strip_suffix(';')?;
            match value.trim_end_matches([' ', '\t']) {
                "true" => Some(true),
                "false" => Some(false),
                _ => None,
            }
        })
        .next_back()
        == Some(true)
}

/// `ready`, or why sign-on is off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Ready {
        config: PgSignonConfig,
        gid: u32,
    },
    Off {
        state: &'static str,
        reason: &'static str,
    },
}

impl Status {
    pub fn public(&self) -> Value {
        match self {
            Status::Ready { .. } => json!({ "state": "ready", "reason": Value::Null }),
            Status::Off { state, reason } => json!({ "state": state, "reason": reason }),
        }
    }
}

pub async fn status(host: &impl SignonHost, installed: bool, family: OsFamily) -> Status {
    let off = |state, reason| Status::Off { state, reason };
    if !installed {
        // Measured 2026-11-07: AppStream, CRB, EPEL and Remi for EL 9 and 10 have no
        // phpPgAdmin; Ubuntu universe has it on 22.04 and 24.04.
        return if family == OsFamily::Rhel {
            off("no-package", "no-distribution-package")
        } else {
            off("not-installed", "package-missing")
        };
    }
    let Some(text) = host.read(CONFIG_PATH) else {
        return off("not-configured", "config-missing");
    };
    let Some(config) = parse_config(&text) else {
        return off("not-configured", "config-invalid");
    };
    match host.read(&config.bridge_path) {
        None => return off("not-configured", "bridge-missing"),
        Some(t) if sha256_hex(t.as_bytes()) != sha256_hex(render_bridge(&config).as_bytes()) => {
            return off("not-configured", "bridge-modified");
        }
        Some(_) => {}
    }
    match host.read(&config.client_config_path) {
        None => return off("not-configured", "client-config-missing"),
        Some(t) if !client_config_scoped(&t) => {
            return off("not-configured", "client-config-unscoped");
        }
        Some(_) => {}
    }
    let gid = host
        .read("/etc/group")
        .and_then(|g| group_gid(&g, &config.ticket_group))
        .filter(|g| *g != 0);
    // 0730 as for phpMyAdmin: the web group creates, renames and removes entries but cannot
    // list tickets.
    let Some(gid) =
        gid.filter(|g| host.dir(&config.ticket_directory) == Some((0, *g, 0o730, true)))
    else {
        return off("not-configured", "ticket-directory-unsafe");
    };
    if !host.sql("SELECT 1;").await.is_ok_and(|o| o.trim() == "1") {
        return off("unavailable", "postgresql-unavailable");
    }
    Status::Ready { config, gid }
}

fn sso_role(name: &str) -> Option<i64> {
    let rest = name.strip_prefix("xpsso-")?;
    let (expiry, suffix) = rest.split_once('-')?;
    let ok = expiry.len() == 10
        && expiry.bytes().all(|b| b.is_ascii_digit())
        && suffix.len() == 12
        && suffix
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    ok.then(|| expiry.parse().ok()).flatten()
}

fn drop_sql(role: &str) -> String {
    format!(
        "SELECT pg_catalog.pg_terminate_backend(pid) FROM pg_catalog.pg_stat_activity WHERE usename = {};\nDROP ROLE IF EXISTS {};",
        lit(role),
        ident(role)
    )
}

/// Drops expired session roles (their expiry is in the name) and stale tickets. VALID UNTIL has
/// already closed them; a role whose drop fails stays closed and is retried next time.
pub async fn reap(host: &impl SignonHost, dir: &str, now: i64) -> Result<(usize, usize)> {
    let out = host
        .sql(&format!(
            "SELECT rolname FROM pg_catalog.pg_roles WHERE rolname LIKE 'xpsso-%' ORDER BY 1 LIMIT {};",
            MAX_SSO_ROLES + 1
        ))
        .await?;
    let roles: Vec<&str> = out.lines().map(str::trim).collect();
    if roles.len() > MAX_SSO_ROLES {
        return Err(xpanel_err(
            ErrorCode::LimitExceeded,
            "too many phpPgAdmin session roles are pending removal",
        ));
    }
    let mut dropped = 0;
    for role in roles {
        if sso_role(role).is_some_and(|e| e <= now) && host.sql(&drop_sql(role)).await.is_ok() {
            dropped += 1;
        }
    }
    Ok((dropped, reap_tickets(host, dir, now)))
}

/// One database of the account with its owner role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedDatabase {
    pub name: String,
    pub owner: String,
}

/// Single-line statements for psql: `ALTER ROLE ... SET role` runs at each connection start,
/// per database first.
pub fn signon_sql(
    role: &str,
    verifier: &str,
    valid_until: &str,
    databases: &[OwnedDatabase],
) -> String {
    let name = ident(role);
    let owners: BTreeSet<&str> = databases.iter().map(|d| d.owner.as_str()).collect();
    let mut sql = vec![format!(
        "CREATE ROLE {name} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS INHERIT CONNECTION LIMIT 10 VALID UNTIL {} PASSWORD {};",
        lit(valid_until),
        lit(verifier)
    )];
    sql.extend(
        owners
            .iter()
            .map(|o| format!("GRANT {} TO {name};", ident(o))),
    );
    if let Some(first) = owners.first() {
        sql.push(format!("ALTER ROLE {name} SET role = {};", lit(first)));
    }
    sql.extend(databases.iter().map(|d| {
        format!(
            "ALTER ROLE {name} IN DATABASE {} SET role = {};",
            ident(&d.name),
            lit(&d.owner)
        )
    }));
    sql.join("\n")
}

fn proof_sql(role: &str) -> String {
    format!(
        "SELECT r.rolsuper, r.rolcreatedb, r.rolcreaterole, r.rolreplication, r.rolbypassrls, r.rolconnlimit, pg_catalog.array_to_string(ARRAY(SELECT m.rolname FROM pg_catalog.pg_auth_members a JOIN pg_catalog.pg_roles m ON m.oid = a.roleid WHERE a.member = r.oid), ' ') FROM pg_catalog.pg_roles r WHERE r.rolname = {};",
        lit(role)
    )
}

/// psql `-A -t` output of the proof: no privilege flag, connection limit 10, exactly these owners.
pub fn proven(stdout: &str, databases: &[OwnedDatabase]) -> bool {
    let fields: Vec<&str> = stdout.trim_end_matches('\n').split('\t').collect();
    let owners: BTreeSet<&str> = databases.iter().map(|d| d.owner.as_str()).collect();
    fields.len() == 7
        && fields[..5].iter().all(|f| *f == "f")
        && fields[5] == "10"
        && fields[6]
            .split(' ')
            .filter(|s| !s.is_empty())
            .collect::<BTreeSet<_>>()
            == owners
}

/// Creates the session role, proves it by re-reading it, then writes the single-use ticket.
/// `random` holds 6 bytes of role suffix, 24 of password and 32 of ticket.
pub async fn issue(
    host: &impl SignonHost,
    databases: &[OwnedDatabase],
    config: &PgSignonConfig,
    gid: u32,
    now: i64,
    random: &[u8; 62],
) -> Result<Value> {
    let session_expires = now + SESSION_SECONDS;
    let ticket_expires = now + TICKET_SECONDS;
    let role = format!("xpsso-{session_expires:010}-{}", hex_encode(&random[..6]));
    let password = base64url_encode(&random[6..30]);
    let ticket = base64url_encode(&random[30..]);
    let at = |s: i64| {
        OffsetDateTime::from_unix_timestamp(s)
            .map(iso_millis)
            .unwrap_or_default()
    };
    let verifier = xpanel_os::pg_scram::scram_verifier(&password);
    let unavailable = || {
        xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            "the phpPgAdmin session could not be prepared",
            &[("stateChanged", json!(false))],
        )
    };
    let created = host
        .sql(&signon_sql(
            &role,
            &verifier,
            &at(session_expires),
            databases,
        ))
        .await
        .is_ok();
    let ok = created
        && host
            .sql(&proof_sql(&role))
            .await
            .is_ok_and(|out| proven(&out, databases))
        && host
            .write_ticket(
                &config.ticket_directory,
                &sha256_hex(ticket.as_bytes()),
                &json!({ "user": role, "password": password, "expiresAt": ticket_expires })
                    .to_string(),
                gid,
            )
            .is_ok();
    if !ok {
        // A session role without a ticket has a password nobody holds; the reaper drops it too.
        let _ = host.sql(&drop_sql(&role)).await;
        return Err(unavailable());
    }
    Ok(json!({
        "client": "phppgadmin",
        "action": config.signon_url,
        "ticket": ticket,
        "expiresAt": at(ticket_expires),
        "sessionExpiresAt": at(session_expires),
    }))
}

/// The account's PostgreSQL databases that accept connections, owned by the account's roles.
/// An owner role outside the account would widen the session past its databases.
pub async fn account_databases(
    host: &impl SignonHost,
    username: &str,
) -> Result<Vec<OwnedDatabase>> {
    let out = host
        .sql(&format!(
            "SELECT d.datname, pg_catalog.pg_get_userbyid(d.datdba) FROM pg_catalog.pg_database d WHERE NOT d.datistemplate AND d.datallowconn AND d.datname LIKE {} ORDER BY 1 LIMIT {};",
            lit(&format!("{username}\\_%")),
            MAX_DATABASES
        ))
        .await?;
    let prefix = format!("{username}_");
    Ok(out
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter(|(name, owner)| {
            name.starts_with(&prefix) && (*owner == username || owner.starts_with(&prefix))
        })
        .map(|(name, owner)| OwnedDatabase {
            name: name.to_owned(),
            owner: owner.to_owned(),
        })
        .collect())
}

/// Reads PostgreSQL as its superuser; the sign-on files go through the phpMyAdmin host.
pub struct PgLiveHost<'a>(pub &'a LinuxHostExecutor);

impl SignonHost for PgLiveHost<'_> {
    async fn sql(&self, sql: &str) -> Result<String> {
        crate::postgres::psql(self.0, sql).await
    }
    fn read(&self, path: &str) -> Option<String> {
        LiveHost(self.0).read(path)
    }
    fn dir(&self, path: &str) -> Option<(u32, u32, u32, bool)> {
        LiveHost(self.0).dir(path)
    }
    fn write_ticket(&self, dir: &str, name: &str, content: &str, gid: u32) -> Result<()> {
        LiveHost(self.0).write_ticket(dir, name, content, gid)
    }
    fn tickets(&self, dir: &str) -> Vec<(String, i64)> {
        LiveHost(self.0).tickets(dir)
    }
    fn remove_ticket(&self, dir: &str, name: &str) {
        LiveHost(self.0).remove_ticket(dir, name)
    }
}

/// `GET /accounts/{username}/database-engines/phppgadmin`.
pub async fn account_view(
    host: &impl SignonHost,
    family: OsFamily,
    installed: bool,
    acc: &crate::ports::AccountRecord,
) -> Value {
    let status = status(host, installed, family).await;
    let databases = account_databases(host, &acc.account.username).await.ok();
    json!({
        "context": { "accountId": acc.account.id, "username": acc.account.username },
        "client": "phppgadmin",
        "installed": installed,
        "postgresql": databases.is_some(),
        "signon": status.public(),
        "databases": databases.map(|d| d.len()),
        "ticketSeconds": TICKET_SECONDS,
        "sessionSeconds": SESSION_SECONDS,
    })
}

/// `POST /accounts/{username}/database-engines/phppgadmin/sign-on`: a session that acts only as
/// the owners of the account's own databases.
pub async fn account_sign_on(
    host: &impl SignonHost,
    family: OsFamily,
    installed: bool,
    acc: &crate::ports::AccountRecord,
    body: &Value,
) -> Result<Value> {
    crate::phpmyadmin::empty_body(body)?;
    let (config, gid) = match status(host, installed, family).await {
        Status::Ready { config, gid } => (config, gid),
        Status::Off { reason, .. } => {
            return Err(xpanel_err_detail(
                ErrorCode::PreconditionFailed,
                "phpPgAdmin sign-on is not available on this server; nothing was created",
                &[("stateChanged", json!(false)), ("reason", json!(reason))],
            ));
        }
    };
    let databases = account_databases(host, &acc.account.username).await?;
    if databases.is_empty() {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "create a PostgreSQL database first; nothing was created",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("no-databases")),
            ],
        ));
    }
    let now = OffsetDateTime::now_utc().unix_timestamp();
    // Expired roles are retried on the next sign-on.
    let _ = reap(host, &config.ticket_directory, now).await;
    issue(host, &databases, &config, gid, now, &random_bytes()?).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Fake {
        files: Mutex<BTreeMap<String, String>>,
        sql: Mutex<Vec<String>>,
        proof: String,
        databases: String,
        roles: String,
        dir: Option<(u32, u32, u32, bool)>,
        tickets: Mutex<Vec<(String, i64)>>,
    }

    impl SignonHost for Fake {
        async fn sql(&self, sql: &str) -> Result<String> {
            self.sql.lock().unwrap().push(sql.to_owned());
            Ok(if sql.starts_with("SELECT r.rolsuper") {
                self.proof.clone()
            } else if sql.starts_with("SELECT d.datname") {
                self.databases.clone()
            } else if sql.starts_with("SELECT rolname") {
                self.roles.clone()
            } else if sql == "SELECT 1;" {
                "1\n".to_owned()
            } else {
                String::new()
            })
        }
        fn read(&self, path: &str) -> Option<String> {
            self.files.lock().unwrap().get(path).cloned()
        }
        fn dir(&self, _: &str) -> Option<(u32, u32, u32, bool)> {
            self.dir
        }
        fn write_ticket(&self, dir: &str, name: &str, content: &str, gid: u32) -> Result<()> {
            assert_eq!(gid, 33);
            self.files
                .lock()
                .unwrap()
                .insert(format!("{dir}/{name}"), content.to_owned());
            Ok(())
        }
        fn tickets(&self, _: &str) -> Vec<(String, i64)> {
            self.tickets.lock().unwrap().clone()
        }
        fn remove_ticket(&self, dir: &str, name: &str) {
            self.files.lock().unwrap().remove(&format!("{dir}/{name}"));
            self.tickets.lock().unwrap().retain(|t| t.0 != name);
        }
    }

    fn config() -> PgSignonConfig {
        PgSignonConfig {
            signon_url: "https://host.example:8443/phppgadmin/xpanel-signon.php".into(),
            ticket_directory: "/var/lib/xpanel/phppgadmin".into(),
            ticket_group: "www-data".into(),
            bridge_path: "/usr/share/phppgadmin/xpanel-signon.php".into(),
            client_config_path: "/etc/phppgadmin/config.inc.php".into(),
        }
    }

    fn ready_fake() -> Fake {
        let c = config();
        let fake = Fake {
            dir: Some((0, 33, 0o730, true)),
            ..Fake::default()
        };
        let mut files = fake.files.lock().unwrap();
        files.insert(CONFIG_PATH.into(), serde_json::to_string(&c).unwrap());
        files.insert(c.bridge_path.clone(), render_bridge(&c));
        files.insert(
            c.client_config_path.clone(),
            "<?php\n$conf['owned_only'] = false;\n\t$conf['owned_only'] = true;\n".into(),
        );
        files.insert("/etc/group".into(), "root:x:0:\nwww-data:x:33:\n".into());
        drop(files);
        fake
    }

    fn databases() -> Vec<OwnedDatabase> {
        vec![
            OwnedDatabase {
                name: "alice_shop".into(),
                owner: "alice_app".into(),
            },
            OwnedDatabase {
                name: "alice_blog".into(),
                owner: "alice".into(),
            },
        ]
    }

    #[tokio::test]
    async fn status_reports_each_missing_piece_and_ready_last() {
        let fake = ready_fake();
        assert_eq!(
            status(&fake, false, OsFamily::Rhel).await.public(),
            json!({ "state": "no-package", "reason": "no-distribution-package" })
        );
        assert!(matches!(
            status(&fake, true, OsFamily::Debian).await,
            Status::Ready { gid: 33, .. }
        ));
        let c = config();
        fake.files.lock().unwrap().insert(
            c.client_config_path.clone(),
            "$conf['owned_only'] = true;\n$conf['owned_only'] = false;\n".into(),
        );
        assert_eq!(
            status(&fake, true, OsFamily::Debian).await.public()["reason"],
            json!("client-config-unscoped")
        );
        let modified = ready_fake();
        modified
            .files
            .lock()
            .unwrap()
            .insert(c.bridge_path.clone(), "<?php echo 1;".into());
        assert_eq!(
            status(&modified, true, OsFamily::Debian).await.public()["reason"],
            json!("bridge-modified")
        );
        let unsafe_dir = Fake {
            dir: Some((0, 33, 0o777, true)),
            ..ready_fake()
        };
        assert_eq!(
            status(&unsafe_dir, true, OsFamily::Debian).await.public()["reason"],
            json!("ticket-directory-unsafe")
        );
    }

    #[test]
    fn configuration_paths_and_directories_are_reviewed() {
        let mut c = config();
        assert!(parse_config(&serde_json::to_string(&c).unwrap()).is_some());
        c.ticket_directory = "/tmp/tickets".into();
        assert!(parse_config(&serde_json::to_string(&c).unwrap()).is_none());
        let mut c = config();
        c.ticket_group = "root".into();
        assert!(parse_config(&serde_json::to_string(&c).unwrap()).is_none());
        let mut c = config();
        c.bridge_path = "/usr/share/phppgadmin/../x.php".into();
        assert!(parse_config(&serde_json::to_string(&c).unwrap()).is_none());
        assert!(parse_config(r#"{"signonUrl":"https://h/x.php"}"#).is_none());
    }

    #[tokio::test]
    async fn sign_on_role_acts_only_as_the_account_owners_and_writes_one_ticket() {
        let fake = Fake {
            proof: "f\tf\tf\tf\tf\t10\talice_app alice\n".into(),
            ..ready_fake()
        };
        let mut random = [10u8; 62];
        random[30..].fill(20);
        let issued = issue(&fake, &databases(), &config(), 33, 0, &random)
            .await
            .unwrap();
        let ticket = issued["ticket"].as_str().unwrap();
        assert_eq!(ticket.len(), 43);
        assert_eq!(issued["client"], "phppgadmin");
        assert_eq!(issued["expiresAt"], "1970-01-01T00:01:00.000Z");
        let sql = fake.sql.lock().unwrap().clone();
        let role = "\"xpsso-0000001800-0a0a0a0a0a0a\"";
        assert!(sql[0].starts_with(&format!(
            "CREATE ROLE {role} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS INHERIT CONNECTION LIMIT 10 VALID UNTIL '1970-01-01T00:30:00.000Z' PASSWORD 'SCRAM-SHA-256$4096:"
        )));
        assert!(sql[0].contains(&format!(
            "\nGRANT \"alice\" TO {role};\nGRANT \"alice_app\" TO {role};\n"
        )));
        assert!(sql[0].contains(&format!("ALTER ROLE {role} SET role = 'alice';")));
        assert!(sql[0].contains(&format!(
            "ALTER ROLE {role} IN DATABASE \"alice_shop\" SET role = 'alice_app';"
        )));
        // Only the SCRAM verifier reaches SQL, never the password.
        let password = base64url_encode(&random[6..30]);
        assert!(sql.iter().all(|s| !s.contains(&password)));
        let path = format!(
            "/var/lib/xpanel/phppgadmin/{}",
            sha256_hex(ticket.as_bytes())
        );
        let saved: Value = serde_json::from_str(&fake.read(&path).unwrap()).unwrap();
        assert_eq!(saved["user"], "xpsso-0000001800-0a0a0a0a0a0a");
        assert_eq!(saved["password"], password);
        assert!(!issued.to_string().contains(&password));
    }

    #[tokio::test]
    async fn an_unproven_role_is_dropped_and_no_ticket_is_written() {
        // A superuser flag, or an owner outside the account, fails the proof.
        for proof in [
            "t\tf\tf\tf\tf\t10\talice alice_app\n",
            "f\tf\tf\tf\tf\t10\talice alice_app bob\n",
        ] {
            let fake = Fake {
                proof: proof.into(),
                ..ready_fake()
            };
            let err = issue(&fake, &databases(), &config(), 33, 0, &[10; 62])
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::ServiceUnavailable);
            assert!(
                fake.sql
                    .lock()
                    .unwrap()
                    .last()
                    .unwrap()
                    .ends_with("DROP ROLE IF EXISTS \"xpsso-0000001800-0a0a0a0a0a0a\";")
            );
            assert!(
                !fake
                    .files
                    .lock()
                    .unwrap()
                    .keys()
                    .any(|k| k.starts_with("/var/lib/xpanel/phppgadmin/"))
            );
        }
    }

    #[tokio::test]
    async fn account_databases_keep_only_account_owned_ones() {
        let fake = Fake {
            databases: "alice_shop\talice_app\nalice_x\tbob\nalice_y\talice\n".into(),
            ..Fake::default()
        };
        let found = account_databases(&fake, "alice").await.unwrap();
        assert_eq!(
            found.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(),
            ["alice_shop", "alice_y"]
        );
        assert!(
            fake.sql.lock().unwrap()[0].contains("d.datname LIKE 'alice\\_%'"),
            "the account prefix is a literal LIKE pattern"
        );
    }

    #[tokio::test]
    async fn reaper_drops_expired_roles_only() {
        let fake = Fake {
            roles: "xpsso-0000000100-0a0a0a0a0a0a\nxpsso-0000009999-0b0b0b0b0b0b\nxpsso-bad\n"
                .into(),
            ..ready_fake()
        };
        assert_eq!(
            reap(&fake, "/var/lib/xpanel/phppgadmin", 200)
                .await
                .unwrap(),
            (1, 0)
        );
        let sql = fake.sql.lock().unwrap().clone();
        assert!(sql[1].ends_with("DROP ROLE IF EXISTS \"xpsso-0000000100-0a0a0a0a0a0a\";"));
        assert_eq!(sql.len(), 2);
    }

    #[test]
    fn bridge_fills_the_shared_login_and_claims_by_rename() {
        let bridge = render_bridge(&config());
        assert!(
            bridge
                .contains("$path = '/var/lib/xpanel/phppgadmin' . '/' . hash('sha256', $ticket);")
        );
        assert!(bridge.contains("if (!@rename($path, $claimed)) { $deny(); }"));
        assert!(bridge.contains(
            "$_SESSION = ['sharedUsername' => $data['user'], 'sharedPassword' => $data['password']];"
        ));
    }
}
