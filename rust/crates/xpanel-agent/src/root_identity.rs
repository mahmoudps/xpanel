//! WHM Change Root Password: root's system password is set with the distribution's own hashing
//! (`chpasswd`) and the change is proven by reading root's shadow entry back. The password goes
//! to chpasswd on standard input only, never into an argv, a log or a file.

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};

use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;

pub const CHPASSWD: &str = "/usr/sbin/chpasswd";
pub const SHADOW: &str = "/etc/shadow";

/// The argv and the standard input of the chpasswd call; the secret is only in the input.
pub fn chpasswd_invocation(password: &str) -> (Vec<String>, Vec<u8>) {
    (
        vec![CHPASSWD.to_owned()],
        format!("root:{password}\n").into_bytes(),
    )
}

fn check_password(password: &str) -> Result<()> {
    if password.chars().count() < 8
        || password.len() > 1024
        || password.chars().any(|c| c.is_control())
    {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "the password must be one line of 8 to 1024 bytes",
        ));
    }
    Ok(())
}

/// Root's hash field from the shadow file.
pub fn root_hash(shadow: &str) -> Option<String> {
    shadow
        .lines()
        .find(|l| l.starts_with("root:"))
        .and_then(|l| l.split(':').nth(1))
        .map(str::to_owned)
}

/// `$<scheme>$` of a crypt(3) hash, when it is one.
fn hash_scheme(hash: &str) -> Option<&str> {
    let rest = hash.strip_prefix('$')?;
    let (scheme, _) = rest.split_once('$')?;
    (!scheme.is_empty()
        && scheme
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
    .then_some(scheme)
}

/// Sets the password and reports it applied only when the shadow entry changed to a crypt hash.
pub async fn set_root_password(executor: &LinuxHostExecutor, body: &Value) -> Result<Value> {
    if let Some(extra) = body
        .as_object()
        .and_then(|o| o.keys().find(|k| k.as_str() != "password"))
    {
        return Err(xpanel_err(
            ErrorCode::Validation,
            format!("{extra} is not accepted; only password is"),
        ));
    }
    let password = body.get("password").and_then(Value::as_str).unwrap_or("");
    check_password(password)?;
    let before = executor
        .read_file(SHADOW)
        .await
        .ok()
        .flatten()
        .and_then(|s| root_hash(&s))
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                "the root shadow entry could not be read",
            )
        })?;
    let (argv, input) = chpasswd_invocation(password);
    let result = executor.run_command_input(&argv, None, Some(&input)).await;
    let after = executor
        .read_file(SHADOW)
        .await
        .ok()
        .flatten()
        .and_then(|s| root_hash(&s));
    let scheme = after
        .as_deref()
        .filter(|a| *a != before)
        .and_then(hash_scheme)
        .map(str::to_owned);
    match (result, scheme) {
        (Ok(r), Some(scheme)) if r.ok => Ok(json!({ "outcome": "applied", "scheme": scheme })),
        (r, _) => {
            let mut err = xpanel_err(
                ErrorCode::ServiceUnavailable,
                "the root password change could not be verified",
            );
            err.detail.insert(
                "stateChanged".to_owned(),
                json!(after.as_deref() != Some(before.as_str())),
            );
            err.detail
                .insert("verificationRequired".to_owned(), json!(true));
            if let Ok(r) = r {
                err.detail.insert("exitCode".to_owned(), json!(r.code));
            }
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_password_reaches_chpasswd_on_stdin_only() {
        let secret = "Correct-Horse-9!";
        let (argv, input) = chpasswd_invocation(secret);
        assert_eq!(argv, vec!["/usr/sbin/chpasswd".to_owned()]);
        assert!(argv.iter().all(|a| !a.contains(secret)));
        assert_eq!(input, format!("root:{secret}\n").into_bytes());
    }

    #[test]
    fn passwords_and_shadow_entries_are_checked() {
        assert!(check_password("short").is_err());
        assert!(check_password("line\nbreak-password").is_err());
        assert!(check_password("a-good-password").is_ok());
        let shadow = "daemon:*:19000:0:99999:7:::\nroot:$y$j9T$abc$def:19000:0:99999:7:::\n";
        let hash = root_hash(shadow).unwrap();
        assert_eq!(hash_scheme(&hash), Some("y"));
        assert_eq!(hash_scheme("!"), None);
        assert_eq!(hash_scheme("*"), None);
    }
}
