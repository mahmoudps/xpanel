//! Root database administration on the host: what the Database Map Tool may adopt, the MariaDB
//! root password with `/root/.my.cnf`, the PostgreSQL superuser password with `/root/.pgpass`,
//! and MariaDB/PostgreSQL service control. Passwords travel to the server on stdin only, and a
//! failed statement is reported without its text, which would hold the password.

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::db::{assert_database_name, assert_db_user, quote_string};

use crate::error::{xpanel_err, xpanel_err_detail};
use crate::mariadb_grants::database_grants_of;
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;

const MAX_NAMES: usize = 100;
const ROOT_CLIENT_FILE: &str = "/root/.my.cnf";
const ROOT_CLIENT_MARKER: &str = "# managed by xPanel: MariaDB root client password";
const PG_PASS_FILE: &str = "/root/.pgpass";
const PG_PASS_MARKER: &str = "# managed by xPanel: PostgreSQL superuser password";
const SERVICE_ACTIONS: [&str; 6] = ["start", "stop", "restart", "reload", "enable", "disable"];

fn unconfirmed(message: &str) -> XpanelError {
    xpanel_err_detail(
        ErrorCode::ServiceUnavailable,
        message,
        &[
            ("stateChanged", json!(true)),
            ("unknownOutcome", json!(true)),
            ("verificationRequired", json!(true)),
        ],
    )
}

fn exact_keys(body: &Value, keys: &[&str]) -> bool {
    body.as_object()
        .is_some_and(|o| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)))
}

fn names(body: &Value, key: &str, check: fn(&str) -> Result<String>) -> Result<Vec<String>> {
    let list = body[key]
        .as_array()
        .filter(|l| l.len() <= MAX_NAMES)
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, format!("{key} must be a list")))?;
    list.iter()
        .map(|v| {
            v.as_str()
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, format!("{key} must hold names")))
                .and_then(check)
        })
        .collect()
}

async fn mariadb(state: &AgentAppState, sql: &str) -> Result<String> {
    state.executor.run_mariadb(sql).await.map_err(|_| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "MariaDB administration is not connected on this server; nothing was changed",
        )
    })
}

/// What the server holds for a Database Map Tool request: which of the databases exist, and
/// each user's plugin, stored hash and database grants at `localhost`.
pub async fn inspect_for_map(state: &AgentAppState, body: &Value) -> Result<Value> {
    if !exact_keys(body, &["username", "databases", "users"]) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "exactly username, databases and users are required",
        ));
    }
    let (databases, users) = (
        names(body, "databases", assert_database_name)?,
        names(body, "users", assert_db_user)?,
    );
    let mut observed = Vec::new();
    if !databases.is_empty() {
        let list: Vec<String> = databases
            .iter()
            .map(|d| quote_string(d))
            .collect::<Result<_>>()?;
        let out = mariadb(
            state,
            &format!(
                "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME IN ({});",
                list.join(", ")
            ),
        )
        .await?;
        observed.extend(out.lines().map(str::to_owned));
    }
    let mut adopted = Vec::new();
    for name in &users {
        let quoted = quote_string(name)?;
        let out = mariadb(
            state,
            &format!(
                "SELECT plugin, authentication_string FROM mysql.user WHERE User = {quoted} AND Host = 'localhost';"
            ),
        )
        .await?;
        let rows: Vec<&str> = out.lines().collect();
        let Some((plugin, hash)) = rows
            .first()
            .filter(|_| rows.len() == 1)
            .and_then(|r| r.split_once('\t'))
        else {
            return Err(xpanel_err_detail(
                ErrorCode::NotFound,
                "this database user is not on the server",
                &[
                    ("reason", json!("database_user_not_observed")),
                    ("name", json!(name)),
                ],
            ));
        };
        if !matches!(plugin, "mysql_native_password" | "ed25519") || hash.is_empty() {
            return Err(xpanel_err_detail(
                ErrorCode::PreconditionFailed,
                "this database user signs in with a method the panel does not manage",
                &[
                    ("reason", json!("database_user_plugin_unsupported")),
                    ("name", json!(name)),
                ],
            ));
        }
        let grants = mariadb(state, &format!("SHOW GRANTS FOR {quoted}@'localhost';"))
            .await
            .ok()
            .and_then(|out| database_grants_of(&out))
            .ok_or_else(|| {
                xpanel_err_detail(
                    ErrorCode::PreconditionFailed,
                    "this database user holds server-wide rights the panel does not manage",
                    &[
                        ("reason", json!("database_user_grants_unsupported")),
                        ("name", json!(name)),
                    ],
                )
            })?;
        adopted.push(json!({
            "name": name,
            "authPlugin": plugin,
            "authString": hash,
            "grants": grants,
        }));
    }
    Ok(json!({ "databases": observed, "users": adopted }))
}

fn printable_password<'a>(body: &'a Value, keys: &[&str], max: usize) -> Result<&'a str> {
    if !exact_keys(body, keys) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            format!("exactly {} are required", keys.join(" and ")),
        ));
    }
    body["password"]
        .as_str()
        .filter(|p| (8..=max).contains(&p.len()) && p.bytes().all(|b| (0x21..=0x7e).contains(&b)))
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                format!(
                    "the password must be 8 to {max} printable ASCII characters without spaces"
                ),
            )
        })
}

/// A hex literal keeps the password out of SQL quoting rules.
fn hex_literal(password: &str) -> String {
    let hex: String = password.bytes().map(|b| format!("{b:02x}")).collect();
    format!("X'{hex}'")
}

/// unix_socket stays first, so the agent keeps signing in as the system root.
pub fn root_password_sql(password: &str) -> String {
    format!(
        "ALTER USER 'root'@'localhost' IDENTIFIED VIA unix_socket OR mysql_native_password USING PASSWORD({});",
        hex_literal(password)
    )
}

pub fn root_password_matches_sql(password: &str) -> String {
    format!(
        "SELECT COUNT(*) FROM mysql.global_priv WHERE User = 'root' AND Host = 'localhost' AND INSTR(Priv, PASSWORD({})) > 0;",
        hex_literal(password)
    )
}

pub fn render_root_client_file(password: &str) -> String {
    let value = password.replace('\\', "\\\\").replace('"', "\\\"");
    format!("{ROOT_CLIENT_MARKER}\n[client]\nuser=root\npassword=\"{value}\"\n")
}

/// libpq's password file escapes `\` and `:` in a field.
pub fn render_pgpass(password: &str) -> String {
    let value = password.replace('\\', "\\\\").replace(':', "\\:");
    format!("{PG_PASS_MARKER}\n*:*:*:postgres:{value}\n")
}

/// The client file may be replaced only when it is absent or was written by xPanel.
async fn managed_file(state: &AgentAppState, path: &str, marker: &str) -> Result<()> {
    let content = state.executor.read_file(path).await.map_err(|_| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "the client password file could not be read; nothing was changed",
        )
    })?;
    match content {
        Some(text) if !text.starts_with(&format!("{marker}\n")) => Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "the client password file was not written by xPanel; nothing was changed",
            &[
                ("reason", json!("client_file_unmanaged")),
                ("path", json!(path)),
            ],
        )),
        _ => Ok(()),
    }
}

async fn client_file_state(state: &AgentAppState, path: &str, marker: &str) -> &'static str {
    match state.executor.read_file(path).await {
        Ok(None) => "absent",
        Ok(Some(text)) if text.starts_with(&format!("{marker}\n")) => "managed",
        Ok(Some(_)) => "unmanaged",
        Err(_) => "unreadable",
    }
}

pub async fn root_password(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    if method == "GET" {
        let connected = state.executor.run_mariadb("SELECT 1;").await.is_ok();
        return Ok(json!({
            "clientFile": {
                "path": ROOT_CLIENT_FILE,
                "state": client_file_state(state, ROOT_CLIENT_FILE, ROOT_CLIENT_MARKER).await,
            },
            "mariadb": if connected { "connected" } else { "unavailable" },
        }));
    }
    let password = printable_password(body, &["password"], 128)?;
    mariadb(state, "SELECT 1;").await?;
    managed_file(state, ROOT_CLIENT_FILE, ROOT_CLIENT_MARKER).await?;
    if state
        .executor
        .run_mariadb(&root_password_sql(password))
        .await
        .is_err()
    {
        return Err(unconfirmed("the root password change was not confirmed"));
    }
    let matches = state
        .executor
        .run_mariadb(&root_password_matches_sql(password))
        .await
        .is_ok_and(|o| o.trim() == "1");
    if !matches {
        return Err(unconfirmed(
            "the new root password could not be verified on the server",
        ));
    }
    let written = state
        .executor
        .write_file(
            ROOT_CLIENT_FILE,
            &render_root_client_file(password),
            0o600,
            "root",
            "root",
        )
        .await
        .is_ok();
    let socket = state
        .executor
        .run_mariadb("SELECT 1;")
        .await
        .is_ok_and(|o| o.trim() == "1");
    Ok(json!({
        "observedAt": now_iso_millis_utc(),
        "serverPassword": "verified",
        "clientFile": { "path": ROOT_CLIENT_FILE, "state": if written { "written" } else { "failed" } },
        "socketAccess": if socket { "verified" } else { "unverified" },
        "verificationRequired": !written || !socket,
    }))
}

/// The API sends the password with its SCRAM verifier; the server stores only the verifier.
pub async fn postgresql_superuser_password(state: &AgentAppState, body: &Value) -> Result<Value> {
    let verifier = body["verifier"]
        .as_str()
        .filter(|v| v.starts_with("SCRAM-SHA-256$"))
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "a SCRAM verifier is required"))?;
    let password = printable_password(body, &["password", "verifier"], 256)?;
    managed_file(state, PG_PASS_FILE, PG_PASS_MARKER).await?;
    let lit = crate::postgres::lit(verifier);
    if crate::postgres::psql(
        &state.executor,
        &format!("ALTER ROLE \"postgres\" WITH PASSWORD {lit};"),
    )
    .await
    .is_err()
    {
        return Err(unconfirmed(
            "the superuser password change was not confirmed",
        ));
    }
    // ON_ERROR_STOP turns a mismatch into a failure: the division fails on zero matching rows.
    let verified = crate::postgres::psql(
        &state.executor,
        &format!(
            "SELECT 1 / COUNT(*)::int FROM pg_catalog.pg_authid WHERE rolname = 'postgres' AND rolpassword = {lit};"
        ),
    )
    .await
    .is_ok();
    if !verified {
        return Err(unconfirmed(
            "the new superuser password could not be verified on the server",
        ));
    }
    let written = state
        .executor
        .write_file(
            PG_PASS_FILE,
            &render_pgpass(password),
            0o600,
            "root",
            "root",
        )
        .await
        .is_ok();
    Ok(json!({
        "observedAt": now_iso_millis_utc(),
        "serverPassword": "verified",
        "clientFile": { "path": PG_PASS_FILE, "state": if written { "written" } else { "failed" } },
        "verificationRequired": !written,
    }))
}

/// Starts, stops, restarts, reloads, enables or disables the MariaDB or PostgreSQL unit, then
/// reads the unit back; a unit that did not reach the requested state is an error.
pub async fn control_service(state: &AgentAppState, units: &[&str], body: &Value) -> Result<Value> {
    let action = body["action"]
        .as_str()
        .filter(|a| exact_keys(body, &["action"]) && SERVICE_ACTIONS.contains(a))
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "unsupported service action"))?;
    let (unit, _, _) = crate::host_databases::systemd_unit_state(state, units)
        .await
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                "this database service is not installed on this server",
            )
        })?;
    let ran = state
        .executor
        .run_command(&[
            "/usr/bin/systemctl".to_owned(),
            action.to_owned(),
            "--".to_owned(),
            unit.clone(),
        ])
        .await;
    // systemd names the reason (e.g. a unit without reload), and its text carries no secret.
    let refusal = match &ran {
        Ok(r) if r.ok => None,
        Ok(r) => Some(r.stderr.lines().next().unwrap_or("").trim().to_owned()),
        Err(_) => Some(String::new()),
    };
    let unverified = |message: &str| {
        xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            message,
            &[
                ("stateChanged", json!(true)),
                ("verificationRequired", json!(true)),
            ],
        )
    };
    if let Some(reason) = refusal {
        return Err(if reason.is_empty() {
            unverified("the service manager refused this action")
        } else {
            unverified(&format!(
                "the service manager refused this action: {reason}"
            ))
        });
    }
    let (_, active, enabled) = crate::host_databases::systemd_unit_state(state, &[unit.as_str()])
        .await
        .unwrap_or_default();
    let reached = match action {
        "stop" => active != "active",
        "enable" => enabled == "enabled",
        "disable" => enabled == "disabled",
        _ => active == "active",
    };
    if !reached {
        return Err(unverified("the service did not reach the requested state"));
    }
    Ok(json!({ "action": action, "unit": unit, "active": active, "enabled": enabled }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_password_sql_keeps_the_password_out_of_quoting() {
        let sql = root_password_sql("pa'ss\\word");
        assert!(sql.contains("USING PASSWORD(X'70612773735c776f7264')"));
        assert!(!sql.contains("pa'ss"));
        assert!(root_password_matches_sql("abc").contains("PASSWORD(X'616263')"));
    }

    #[test]
    fn client_files_escape_their_own_syntax() {
        assert_eq!(
            render_root_client_file("a\"b\\c"),
            format!("{ROOT_CLIENT_MARKER}\n[client]\nuser=root\npassword=\"a\\\"b\\\\c\"\n")
        );
        assert_eq!(
            render_pgpass("a:b\\c"),
            format!("{PG_PASS_MARKER}\n*:*:*:postgres:a\\:b\\\\c\n")
        );
    }

    #[test]
    fn passwords_are_bounded_printable_ascii() {
        assert!(printable_password(&json!({ "password": "pencil12" }), &["password"], 128).is_ok());
        for bad in [
            json!({ "password": "short" }),
            json!({ "password": "has space1" }),
            json!({ "password": "pencil12", "x": 1 }),
            json!({ "password": "a".repeat(129) }),
        ] {
            assert!(
                printable_password(&bad, &["password"], 128).is_err(),
                "{bad}"
            );
        }
    }
}
