//! Anonymous FTP of one account: `anonymous@<domain>` sign-ins into `public_ftp`, read-only or
//! with uploads into `incoming`, within what the server's FTP settings allow. The saved map
//! (`server/panel/ftp-anonymous.json`, account id to `{enabled, uploads}`) is rendered by the agent.

use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::StateStore;
use xpanel_state::validate::panel_config_revision;

pub const STATE: &str = "panel/ftp-anonymous.json";
const WELCOME_MAX: usize = 2048;

fn saved(store: &StateStore) -> Result<Map<String, Value>> {
    Ok(store
        .server_settings()
        .read_or_default(STATE, Value::Null)?
        .as_object()
        .cloned()
        .unwrap_or_default())
}

fn revision(aid: &str, entry: Option<&Value>) -> String {
    panel_config_revision(
        &format!("ftp-anonymous-{aid}"),
        entry.unwrap_or(&Value::Null),
    )
}

fn server(store: &StateStore) -> Result<(bool, bool, bool)> {
    let ftp = store.get_server_settings()?.and_then(|s| s.settings.ftp);
    Ok(ftp.map_or((true, false, false), |f| {
        (f.enabled, f.anonymous, f.anonymous_uploads)
    }))
}

/// `GET /api/account/ftp/anonymous` (`AnonymousFtpView`) without the welcome message, which the
/// agent reads from the account's files.
pub fn view(store: &StateStore, aid: &str) -> Result<Value> {
    let acc = store
        .get_account_by_id(aid)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let map = saved(store)?;
    let entry = map.get(aid);
    let (enabled, anonymous, uploads) = server(store)?;
    let logins: Vec<String> = store
        .list_domains(Some(aid))?
        .into_iter()
        .map(|d| format!("anonymous@{}", d.name.to_ascii_lowercase()))
        .collect();
    let flag = |k: &str| entry.and_then(|e| e.get(k)).and_then(Value::as_bool) == Some(true);
    Ok(json!({
        "revision": revision(aid, entry),
        "server": { "enabled": enabled, "anonymous": anonymous, "anonymousUploads": uploads },
        "enabled": flag("enabled"),
        "uploads": flag("uploads"),
        "welcome": Value::Null,
        "logins": logins,
        "directory": format!("{}/public_ftp", acc.home),
    }))
}

pub struct Request<'a> {
    pub enabled: bool,
    pub uploads: bool,
    pub welcome: &'a str,
    pub expected: &'a str,
}

fn refused(message: &str, reason: &str) -> XpanelError {
    XpanelError::with_detail(
        ErrorCode::PreconditionFailed,
        message,
        [
            ("stateChanged".to_owned(), json!(false)),
            ("reason".to_owned(), json!(reason)),
        ]
        .into(),
    )
}

/// Exactly `enabled`, `uploads`, `welcome` and `expectedRevision`, within the server's settings.
pub fn parse<'a>(store: &StateStore, body: &'a Value) -> Result<Request<'a>> {
    let invalid = |m: &str| XpanelError::new(ErrorCode::Validation, m);
    let obj = body.as_object().filter(|o| o.len() == 4).ok_or_else(|| {
        invalid("exactly enabled, uploads, welcome and expectedRevision are required")
    })?;
    let (Some(enabled), Some(uploads), Some(welcome), Some(expected)) = (
        obj.get("enabled").and_then(Value::as_bool),
        obj.get("uploads").and_then(Value::as_bool),
        obj.get("welcome").and_then(Value::as_str),
        obj.get("expectedRevision").and_then(Value::as_str),
    ) else {
        return Err(invalid(
            "exactly enabled, uploads, welcome and expectedRevision are required",
        ));
    };
    if uploads && !enabled {
        return Err(invalid("uploads need anonymous FTP turned on"));
    }
    if welcome.chars().count() > WELCOME_MAX
        || welcome
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\n'))
    {
        return Err(invalid(
            "the welcome message must be plain text of at most 2048 characters",
        ));
    }
    let (server_on, anonymous, anonymous_uploads) = server(store)?;
    if enabled && !(server_on && anonymous) {
        return Err(refused(
            "the server does not allow anonymous FTP",
            "anonymous_ftp_disabled_by_server",
        ));
    }
    if uploads && !anonymous_uploads {
        return Err(refused(
            "the server does not allow anonymous uploads",
            "anonymous_uploads_disabled_by_server",
        ));
    }
    Ok(Request {
        enabled,
        uploads,
        welcome,
        expected,
    })
}

/// Checks the read revision of this account's entry.
pub fn check_revision(store: &StateStore, aid: &str, expected: &str) -> Result<()> {
    if revision(aid, saved(store)?.get(aid)) != expected {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "anonymous FTP settings changed; read them before saving",
        ));
    }
    Ok(())
}

/// Saves the account's entry; the caller applies the generation.
pub fn change(store: &StateStore, aid: &str, body: &Value) -> Result<Value> {
    let req = parse(store, body)?;
    check_revision(store, aid, req.expected)?;
    let mut map = saved(store)?;
    if req.enabled {
        map.insert(
            aid.to_owned(),
            json!({ "enabled": true, "uploads": req.uploads }),
        );
    } else {
        map.remove(aid);
    }
    store
        .server_settings()
        .write_json(STATE, &Value::Object(map))?;
    view(store, aid)
}
