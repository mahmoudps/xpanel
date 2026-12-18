//! WHM Manage MySQL Profiles. The metadata lives in one root-only index and every credential in
//! its own root-only option file, so a password is read only by the MariaDB client through
//! `--defaults-extra-file`. It never reaches argv, a view, a log or an audit row.
//!
//! Activating a profile copies its option file over the admin client file the agent uses for
//! every MariaDB change, after a validation proves the server; a live probe through the new file
//! then confirms it, or the previous file is put back.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::ports::{is_valid_domain_name, now_iso_millis_utc};
use crate::state_store::{atomic_write_root_only, read_json_if_exists};

pub const LOCAL_PROFILE: &str = "localhost";
const MARKER: &str = "# Managed by xPanel: database server profile";
const MAX_PROFILES: usize = 16;
const MAX_CA_CHARS: usize = 8192;
const CONNECT_TIMEOUT_SECONDS: u32 = 8;
const VALIDATE_SQL: &str =
    "SELECT VERSION();\nSELECT USER();\nSHOW STATUS LIKE 'Ssl_cipher';\nSHOW GRANTS;\n";

/// One writer at a time: a second change waits for the first, including its rollback.
static WRITER: Mutex<()> = Mutex::const_new(());

/// The root-only files of the profiles; tests point them at a temporary directory.
pub struct ProfilePaths {
    pub dir: PathBuf,
    /// The admin client file every MariaDB change reads.
    pub admin_file: PathBuf,
}

impl ProfilePaths {
    pub fn host() -> Self {
        Self {
            dir: "/etc/xpanel".into(),
            admin_file: "/etc/xpanel/mariadb-admin.cnf".into(),
        }
    }
    fn index(&self) -> PathBuf {
        self.dir.join("db-profiles.json")
    }
    pub fn option_file(&self, name: &str) -> PathBuf {
        self.dir.join(format!("db-profile-{name}.cnf"))
    }
    fn ca_file(&self, name: &str) -> PathBuf {
        self.dir.join(format!("db-profile-{name}.pem"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Validation {
    pub state: String,
    pub reason: Option<String>,
    pub version: Option<String>,
    pub client_host: Option<String>,
    pub at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Profile {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub description: String,
    pub validation: Option<Validation>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Index {
    version: u8,
    active: String,
    profiles: Vec<Profile>,
}

/// A save request. The password and CA are `None` to keep the saved ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileInput {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: Option<String>,
    pub description: String,
    pub ca: Option<String>,
}

fn invalid(message: &str) -> XpanelError {
    xpanel_err(ErrorCode::Validation, message)
}

fn in_use(message: &str) -> XpanelError {
    xpanel_err_detail(ErrorCode::Conflict, message, &[("reason", json!("IN_USE"))])
}

pub fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=32).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'-')
}

fn profile_host(raw: &str) -> Result<String> {
    if raw == LOCAL_PROFILE {
        return Err(invalid(
            "the host must be an IP address or a host name of the remote server",
        ));
    }
    if let Ok(ip) = raw.parse::<std::net::IpAddr>() {
        return Ok(ip.to_string());
    }
    is_valid_domain_name(raw)
        .map_err(|_| invalid("the host must be an IP address or a host name of the remote server"))
}

/// Refuses anything that could break out of one option line. The CA is checked as one PEM
/// certificate by openssl.
pub fn parse_input(body: &Value) -> Result<ProfileInput> {
    let obj = body
        .as_object()
        .filter(|o| {
            let mut keys: Vec<&str> = o.keys().map(String::as_str).collect();
            keys.sort_unstable();
            keys == [
                "ca",
                "description",
                "host",
                "name",
                "password",
                "port",
                "user",
            ]
        })
        .ok_or_else(|| {
            invalid("name, host, port, user, password, description and ca are required")
        })?;
    let name = obj["name"]
        .as_str()
        .filter(|n| valid_name(n) && *n != LOCAL_PROFILE)
        .ok_or_else(|| {
            invalid(
                "the profile name must be 1 to 32 lowercase letters, digits, dashes or underscores",
            )
        })?;
    let port = obj["port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p > 0)
        .ok_or_else(|| invalid("the port must be 1 to 65535"))?;
    let user = obj["user"]
        .as_str()
        .filter(|u| {
            (1..=80).contains(&u.len())
                && u.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_.@-".contains(&c))
        })
        .ok_or_else(|| invalid("the user may hold letters, digits and . _ @ -"))?;
    let password = match &obj["password"] {
        Value::Null => None,
        Value::String(p)
            if (1..=128).contains(&p.len()) && p.bytes().all(|c| (0x21..=0x7e).contains(&c)) =>
        {
            Some(p.clone())
        }
        _ => {
            return Err(invalid(
                "the password must be 1 to 128 printable ASCII characters without spaces",
            ));
        }
    };
    let description = obj["description"]
        .as_str()
        .filter(|d| {
            d.chars().count() <= 200
                && !d.chars().any(|c| {
                    c.is_control()
                        || ('\u{202a}'..='\u{202e}').contains(&c)
                        || ('\u{2066}'..='\u{2069}').contains(&c)
                })
        })
        .ok_or_else(|| invalid("the description must be plain text of at most 200 characters"))?;
    let ca = match &obj["ca"] {
        Value::Null => None,
        Value::String(text) => Some(parse_ca(text)?),
        _ => return Err(invalid("the CA certificate must be one PEM certificate")),
    };
    Ok(ProfileInput {
        name: name.to_string(),
        host: profile_host(obj["host"].as_str().unwrap_or_default())?,
        port,
        user: user.to_string(),
        password,
        description: description.to_string(),
        ca,
    })
}

fn parse_ca(raw: &str) -> Result<String> {
    let refused = || invalid("the CA certificate must be one PEM certificate");
    let text = raw.trim().replace('\r', "");
    let body = text
        .strip_prefix("-----BEGIN CERTIFICATE-----\n")
        .and_then(|t| t.strip_suffix("-----END CERTIFICATE-----"))
        .ok_or_else(refused)?;
    if raw.len() > MAX_CA_CHARS
        || body.is_empty()
        || !body
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"+/=\n".contains(&c))
    {
        return Err(refused());
    }
    crate::ssl_store::parse_certificate(&text).map_err(|_| refused())?;
    Ok(format!("{text}\n"))
}

/// The same quoting as the root client file: backslash and double quote are the only escapes an
/// option value needs.
pub fn password_line(password: &str) -> String {
    format!(
        "password=\"{}\"",
        password.replace('\\', "\\\\").replace('"', "\\\"")
    )
}

/// The client proves the server against its CA and host name during the TLS handshake, before
/// any credential is sent.
pub fn render_options(paths: &ProfilePaths, input: &ProfileInput, password_line: &str) -> String {
    format!(
        "{MARKER}\n[client]\nhost={}\nport={}\nuser={}\n{password_line}\nssl\nssl-ca={}\nssl-verify-server-cert\n",
        input.host,
        input.port,
        input.user,
        paths.ca_file(&input.name).display()
    )
}

fn read_text(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("unable to read {}: {e}", path.display()),
        )),
    }
}

fn remove_file(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("unable to remove {}: {e}", path.display()),
        )),
    }
}

fn load(paths: &ProfilePaths) -> Result<Index> {
    let bad = || {
        xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "the saved database profiles are invalid",
            &[("reason", json!("profiles_invalid"))],
        )
    };
    let Some(index) = read_json_if_exists::<Index>(&paths.index()).map_err(|_| bad())? else {
        return Ok(Index {
            version: 1,
            active: LOCAL_PROFILE.into(),
            profiles: Vec::new(),
        });
    };
    let known =
        index.active == LOCAL_PROFILE || index.profiles.iter().any(|p| p.name == index.active);
    if index.version != 1
        || index.profiles.len() > MAX_PROFILES
        || !known
        || index.profiles.iter().any(|p| !valid_name(&p.name))
    {
        return Err(bad());
    }
    Ok(index)
}

fn store(paths: &ProfilePaths, index: &Index) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(index)
        .map_err(|e| xpanel_err(ErrorCode::Validation, format!("JSON serialize error: {e}")))?;
    bytes.push(b'\n');
    atomic_write_root_only(&paths.index(), &bytes)
}

/// The view the browser stores: no password, no CA, no option file content.
fn view(index: &Index) -> Value {
    json!({
        "active": index.active,
        "localProfile": LOCAL_PROFILE,
        "profiles": index.profiles,
    })
}

fn profile_of<'a>(index: &'a Index, name: &str) -> Result<&'a Profile> {
    index
        .profiles
        .iter()
        .find(|p| p.name == name)
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "the profile is not saved"))
}

pub fn read(paths: &ProfilePaths) -> Result<Value> {
    Ok(view(&load(paths)?))
}

pub async fn save(paths: &ProfilePaths, input: ProfileInput) -> Result<Value> {
    let _guard = WRITER.lock().await;
    let index = load(paths)?;
    let held = index.profiles.iter().find(|p| p.name == input.name);
    if held.is_none() && index.profiles.len() >= MAX_PROFILES {
        return Err(invalid("at most 16 profiles can be saved"));
    }
    if index.active == input.name {
        return Err(in_use(
            "the active profile cannot change; activate another first",
        ));
    }
    let option_path = paths.option_file(&input.name);
    let line = match &input.password {
        Some(password) => password_line(password),
        None => read_text(&option_path)?
            .and_then(|c| {
                c.lines()
                    .find(|l| l.starts_with("password="))
                    .map(str::to_string)
            })
            .ok_or_else(|| invalid("a new profile needs a password"))?,
    };
    match &input.ca {
        Some(ca) => atomic_write_root_only(&paths.ca_file(&input.name), ca.as_bytes())?,
        None if read_text(&paths.ca_file(&input.name))?.is_none() => {
            return Err(invalid(
                "a new profile needs the CA certificate of the server",
            ));
        }
        None => {}
    }
    atomic_write_root_only(
        &option_path,
        render_options(paths, &input, &line).as_bytes(),
    )?;
    let at = now_iso_millis_utc();
    let created_at = held.map_or_else(|| at.clone(), |p| p.created_at.clone());
    let mut next = index.clone();
    next.profiles.retain(|p| p.name != input.name);
    next.profiles.push(Profile {
        name: input.name,
        host: input.host,
        port: input.port,
        user: input.user,
        description: input.description,
        validation: None,
        created_at,
        updated_at: at,
    });
    next.profiles.sort_by(|a, b| a.name.cmp(&b.name));
    store(paths, &next)?;
    Ok(view(&next))
}

pub async fn remove(paths: &ProfilePaths, name: &str) -> Result<Value> {
    let _guard = WRITER.lock().await;
    let index = load(paths)?;
    if name == LOCAL_PROFILE {
        return Err(in_use("the local profile cannot be deleted"));
    }
    profile_of(&index, name)?;
    if index.active == name {
        return Err(in_use("the active profile cannot be deleted"));
    }
    remove_file(&paths.option_file(name))?;
    remove_file(&paths.ca_file(name))?;
    let mut next = index;
    next.profiles.retain(|p| p.name != name);
    store(paths, &next)?;
    Ok(view(&next))
}

/// The server's own answers decide. Stdout, which may hold a password hash in `SHOW GRANTS`, is
/// read here and dropped.
pub fn classify(ok: bool, stdout: &str, stderr: &str, at: String) -> Validation {
    let failed = |reason: &str, version: Option<String>| Validation {
        state: "failed".into(),
        reason: Some(reason.into()),
        version,
        client_host: None,
        at: at.clone(),
    };
    if !ok {
        let lower = stderr.to_ascii_lowercase();
        let reason = if lower.contains("access denied") {
            "access_denied"
        } else if stderr.contains("SSL") || stderr.contains("TLS") {
            "tls_failed"
        } else if [
            "unknown mysql server host",
            "unknown mariadb server host",
            "can't connect",
            "connection refused",
            "timed out",
            "lost connection",
            "server has gone away",
        ]
        .iter()
        .any(|m| lower.contains(m))
        {
            "unreachable"
        } else {
            "failed"
        };
        return failed(reason, None);
    }
    let mut lines = stdout.split('\n');
    let version = lines.next().unwrap_or_default();
    let user = lines.next().unwrap_or_default();
    let cipher = lines.next().unwrap_or_default();
    if !version.to_ascii_lowercase().contains("mariadb") {
        return failed("not_mariadb", None);
    }
    let shown: String = version.chars().take(64).collect();
    let negotiated = cipher
        .strip_prefix("Ssl_cipher\t")
        .is_some_and(|c| !c.trim().is_empty());
    if !negotiated {
        return failed("tls_not_negotiated", Some(shown));
    }
    if !lines.any(|l| {
        l.starts_with("GRANT ALL PRIVILEGES ON *.* TO ") && l.contains("WITH GRANT OPTION")
    }) {
        return failed("insufficient_privileges", Some(shown));
    }
    let client_host = user.rsplit_once('@').map(|(_, h)| h).filter(|h| {
        (1..=255).contains(&h.len())
            && h.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".:_-".contains(&c))
    });
    match client_host {
        Some(host) => Validation {
            state: "passed".into(),
            reason: None,
            version: Some(shown),
            client_host: Some(host.to_string()),
            at,
        },
        None => failed("failed", Some(shown)),
    }
}

/// The argv of one connection through the profile's option file; the password stays in the file.
pub fn validate_argv(paths: &ProfilePaths, name: &str) -> Option<Vec<String>> {
    let bin = ["/usr/bin/mariadb", "/usr/bin/mysql"]
        .into_iter()
        .find(|p| Path::new(p).exists())?;
    Some(vec![
        bin.to_string(),
        format!(
            "--defaults-extra-file={}",
            paths.option_file(name).display()
        ),
        "--protocol=TCP".into(),
        format!("--connect-timeout={CONNECT_TIMEOUT_SECONDS}"),
        "--batch".into(),
        "--skip-column-names".into(),
    ])
}

async fn run_validation(
    executor: &LinuxHostExecutor,
    paths: &ProfilePaths,
    index: &Index,
    name: &str,
) -> Result<(Index, Validation)> {
    profile_of(index, name)?;
    let at = now_iso_millis_utc();
    let validation = match validate_argv(paths, name) {
        None => {
            return Err(crate::error::host_gated(
                "the MariaDB client is not installed, so a profile cannot be validated",
            ));
        }
        Some(argv) => match executor
            .run_command_input(&argv, None, Some(VALIDATE_SQL.as_bytes()))
            .await
        {
            Ok(res) => classify(res.ok, &res.stdout, &res.stderr, at),
            Err(_) => classify(false, "", "timed out", at),
        },
    };
    let mut next = index.clone();
    for p in &mut next.profiles {
        if p.name == name {
            p.validation = Some(validation.clone());
        }
    }
    store(paths, &next)?;
    Ok((next, validation))
}

pub async fn validate(
    executor: &LinuxHostExecutor,
    paths: &ProfilePaths,
    name: &str,
) -> Result<Value> {
    let _guard = WRITER.lock().await;
    let index = load(paths)?;
    let (next, _) = run_validation(executor, paths, &index, name).await?;
    Ok(view(&next))
}

/// Switches the admin client file to `name`. `saved_databases` counts the MariaDB databases
/// saved on the active server: switching never migrates them, so it is refused while any exist.
/// `probe` reads the live server through the new admin file.
pub async fn activate<P>(
    executor: &LinuxHostExecutor,
    paths: &ProfilePaths,
    name: &str,
    saved_databases: usize,
    probe: P,
) -> Result<Value>
where
    P: AsyncFnOnce() -> Result<()>,
{
    let _guard = WRITER.lock().await;
    let mut index = load(paths)?;
    if name == index.active {
        return Ok(view(&index));
    }
    if name != LOCAL_PROFILE {
        profile_of(&index, name)?;
    }
    if saved_databases > 0 {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "databases are saved on the active server; switching never migrates them, so it is refused while they exist",
            &[
                ("reason", json!("PROFILE_HAS_DATABASES")),
                ("saved", json!(saved_databases)),
            ],
        ));
    }
    if name != LOCAL_PROFILE {
        let (next, validation) = run_validation(executor, paths, &index, name).await?;
        if validation.state != "passed" {
            return Err(xpanel_err_detail(
                ErrorCode::PreconditionFailed,
                "the profile did not pass validation; the previous profile stays active",
                &[
                    ("reason", json!("PROFILE_INVALID")),
                    ("failure", json!(validation.reason)),
                ],
            ));
        }
        index = next;
    }
    switch_admin_file(paths, index, name, probe).await
}

async fn switch_admin_file<P>(
    paths: &ProfilePaths,
    index: Index,
    name: &str,
    probe: P,
) -> Result<Value>
where
    P: AsyncFnOnce() -> Result<()>,
{
    let previous = read_text(&paths.admin_file)?;
    if index.active == LOCAL_PROFILE
        && let Some(local) = &previous
    {
        atomic_write_root_only(&paths.option_file(LOCAL_PROFILE), local.as_bytes())?;
    }
    let content = read_text(&paths.option_file(name))?.ok_or_else(|| {
        xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "the credentials of that profile are missing",
            &[
                ("reason", json!("PROFILE_INVALID")),
                ("failure", json!("failed")),
            ],
        )
    })?;
    let switched = match atomic_write_root_only(&paths.admin_file, content.as_bytes()) {
        Ok(()) => probe().await,
        Err(e) => Err(e),
    };
    if switched.is_ok() {
        let mut next = index;
        next.active = name.to_string();
        store(paths, &next)?;
        return Ok(view(&next));
    }
    let restored = match &previous {
        Some(text) => atomic_write_root_only(&paths.admin_file, text.as_bytes()).is_ok(),
        None => remove_file(&paths.admin_file).is_ok(),
    };
    Err(xpanel_err_detail(
        ErrorCode::ServiceUnavailable,
        if restored {
            "the new server could not be confirmed and the previous profile was restored"
        } else {
            "the active database server is unknown and requires review"
        },
        &[
            ("stateChanged", json!(!restored)),
            ("rolledBack", json!(restored)),
            ("verificationRequired", json!(!restored)),
        ],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn paths() -> (Dir, ProfilePaths) {
        let dir = std::env::temp_dir().join(format!("xpanel-dbp-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = ProfilePaths {
            dir: dir.clone(),
            admin_file: dir.join("mariadb-admin.cnf"),
        };
        (Dir(dir), paths)
    }

    fn input(password: Option<&str>) -> ProfileInput {
        ProfileInput {
            name: "remote1".into(),
            host: "10.0.0.5".into(),
            port: 3306,
            user: "xpanel".into(),
            password: password.map(str::to_string),
            description: "Remote".into(),
            ca: Some("-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n".into()),
        }
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[tokio::test]
    async fn save_keeps_the_password_in_a_root_only_option_file_and_never_in_the_view() {
        let (_dir, paths) = paths();
        let out = save(&paths, input(Some("s3cr\"et\\x"))).await.unwrap();
        assert_eq!(out["active"], "localhost");
        assert_eq!(out["localProfile"], "localhost");
        assert_eq!(out["profiles"][0]["name"], "remote1");
        assert_eq!(out["profiles"][0]["port"], 3306);
        assert!(out["profiles"][0]["validation"].is_null());
        assert!(!out.to_string().contains("s3cr"));
        let index = std::fs::read_to_string(paths.index()).unwrap();
        assert!(!index.contains("s3cr") && !index.contains("password"));
        let option = std::fs::read_to_string(paths.option_file("remote1")).unwrap();
        assert!(option.contains("password=\"s3cr\\\"et\\\\x\"\n"));
        assert!(option.contains("ssl-verify-server-cert\n"));
        for p in [
            paths.index(),
            paths.option_file("remote1"),
            paths.ca_file("remote1"),
        ] {
            assert_eq!(mode(&p), 0o600, "{}", p.display());
        }
        // A null password keeps the saved one.
        let mut again = input(None);
        again.ca = None;
        again.port = 3307;
        save(&paths, again).await.unwrap();
        let option = std::fs::read_to_string(paths.option_file("remote1")).unwrap();
        assert!(option.contains("port=3307\n") && option.contains("password=\"s3cr"));
        assert_eq!(
            read(&paths).unwrap()["profiles"].as_array().unwrap().len(),
            1
        );
    }

    #[tokio::test]
    async fn a_new_profile_needs_a_password_and_removal_deletes_its_secrets() {
        let (_dir, paths) = paths();
        assert!(save(&paths, input(None)).await.is_err());
        save(&paths, input(Some("pw"))).await.unwrap();
        let out = remove(&paths, "remote1").await.unwrap();
        assert_eq!(out["profiles"], json!([]));
        assert!(!paths.option_file("remote1").exists() && !paths.ca_file("remote1").exists());
        assert_eq!(
            remove(&paths, "localhost").await.unwrap_err().code,
            ErrorCode::Conflict
        );
    }

    #[tokio::test]
    async fn activation_switches_the_admin_file_after_the_probe_or_restores_it() {
        let (_dir, paths) = paths();
        std::fs::write(&paths.admin_file, "[client]\nuser=root\n").unwrap();
        save(&paths, input(Some("pw"))).await.unwrap();
        let index = load(&paths).unwrap();
        let err = switch_admin_file(&paths, index.clone(), "remote1", async || {
            Err(xpanel_err(ErrorCode::ServiceUnavailable, "down"))
        })
        .await
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::ServiceUnavailable);
        assert_eq!(
            std::fs::read_to_string(&paths.admin_file).unwrap(),
            "[client]\nuser=root\n"
        );
        assert_eq!(load(&paths).unwrap().active, "localhost");

        let out = switch_admin_file(&paths, index, "remote1", async || Ok(()))
            .await
            .unwrap();
        assert_eq!(out["active"], "remote1");
        assert!(
            std::fs::read_to_string(&paths.admin_file)
                .unwrap()
                .contains("host=10.0.0.5")
        );
        assert_eq!(mode(&paths.admin_file), 0o600);
        // The local admin file was kept so the local profile can come back.
        assert_eq!(
            std::fs::read_to_string(paths.option_file(LOCAL_PROFILE)).unwrap(),
            "[client]\nuser=root\n"
        );
        assert_eq!(
            save(&paths, input(None)).await.unwrap_err().code,
            ErrorCode::Conflict
        );
    }

    #[test]
    fn input_is_strict() {
        let ok = json!({"name":"r1","host":"db.example.com","port":3306,"user":"u","password":null,"description":"d","ca":null});
        assert_eq!(parse_input(&ok).unwrap().host, "db.example.com");
        for (key, bad) in [
            ("name", json!("localhost")),
            ("name", json!("Bad")),
            ("host", json!("localhost")),
            ("port", json!(0)),
            ("user", json!("a b")),
            ("password", json!("has space")),
            ("description", json!("x\ny")),
            ("ca", json!("not pem")),
        ] {
            let mut body = ok.clone();
            body[key] = bad;
            assert!(parse_input(&body).is_err(), "{key}");
        }
        let mut extra = ok.clone();
        extra["extra"] = json!(1);
        assert!(parse_input(&extra).is_err());
    }

    #[test]
    fn validation_reads_the_server_answers() {
        let at = || "2026-12-16T00:00:00.000Z".to_string();
        let good = "10.11.6-MariaDB\nxpanel@10.0.0.9\nSsl_cipher\tTLS_AES_256_GCM_SHA384\nGRANT ALL PRIVILEGES ON *.* TO `xpanel`@`%` IDENTIFIED BY PASSWORD '*AB' WITH GRANT OPTION\n";
        let v = classify(true, good, "", at());
        assert_eq!(
            (v.state.as_str(), v.client_host.as_deref()),
            ("passed", Some("10.0.0.9"))
        );
        assert_eq!(
            classify(true, "8.0.36\nx@y\n", "", at()).reason.as_deref(),
            Some("not_mariadb")
        );
        assert_eq!(
            classify(true, "10.11-MariaDB\nx@y\nSsl_cipher\t\n", "", at())
                .reason
                .as_deref(),
            Some("tls_not_negotiated")
        );
        assert_eq!(
            classify(
                true,
                "10.11-MariaDB\nx@y\nSsl_cipher\tA\nGRANT USAGE ON *.* TO x\n",
                "",
                at()
            )
            .reason
            .as_deref(),
            Some("insufficient_privileges")
        );
        assert_eq!(
            classify(false, "", "ERROR 1045 (28000): Access denied", at())
                .reason
                .as_deref(),
            Some("access_denied")
        );
        assert_eq!(
            classify(false, "", "ERROR 2002 Can't connect", at())
                .reason
                .as_deref(),
            Some("unreachable")
        );
    }
}
