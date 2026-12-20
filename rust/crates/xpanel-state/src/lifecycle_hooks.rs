//! Lifecycle hooks: reviewed programs of the server owner that run when an account or a service
//! changes. The registry (`server/hooks.json`) keeps them in the order they run; each names one
//! file of the reviewed folder by its SHA-256.

use std::path::Path;

use serde::{Deserialize, Serialize};
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::atomic::read_json_if_exists;

/// The registry file among the server settings.
pub const HOOKS_FILE: &str = "hooks.json";
pub const HOOKS_DIRECTORY: &str = "/usr/local/libexec/xpanel/hooks";
pub const HOOKS_MAX: usize = 64;
pub const HOOK_ARGS_MAX: usize = 16;
pub const HOOK_ARG_BYTES: usize = 256;
pub const HOOK_TIMEOUT_MAX_SECONDS: u32 = 60;
pub const HOOK_DESCRIPTION_MAX: usize = 120;

/// Every event with the stages a hook may take: `pre` runs before the change and may stop it,
/// `post` runs once the host has applied it.
pub const HOOK_POINTS: [(&str, &[&str]); 9] = [
    ("account.create", &["post"]),
    ("account.suspend", &["pre", "post"]),
    ("account.unsuspend", &["pre", "post"]),
    ("account.trash", &["pre", "post"]),
    ("account.restore", &["pre", "post"]),
    ("account.terminate", &["pre", "post"]),
    ("service.restart", &["pre", "post"]),
    ("service.failure", &["post"]),
    ("service.recovery", &["post"]),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HookEntry {
    pub id: String,
    pub point: String,
    pub stage: String,
    pub executable: String,
    pub sha256: String,
    pub args: Vec<String>,
    pub timeout_seconds: u32,
    pub enabled: bool,
    pub blocking: bool,
    pub description: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HookRegistry {
    pub hooks: Vec<HookEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

fn invalid(message: &str) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

pub fn is_hook_point(point: &str, stage: &str) -> bool {
    HOOK_POINTS
        .iter()
        .any(|(name, stages)| *name == point && stages.contains(&stage))
}

/// The file name of a program in the reviewed folder, or `None` for any other path.
pub fn hook_file_name(executable: &str) -> Option<&str> {
    executable
        .strip_prefix(HOOKS_DIRECTORY)?
        .strip_prefix('/')
        .filter(|name| {
            name.len() <= 64
                && name.starts_with(|c: char| c.is_ascii_alphanumeric())
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

fn is_plain(text: &str) -> bool {
    !text
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

impl HookEntry {
    pub fn check(&self) -> Result<()> {
        if uuid::Uuid::parse_str(&self.id).is_err() {
            return Err(invalid("the hook id is invalid"));
        }
        if !is_hook_point(&self.point, &self.stage) {
            return Err(invalid("a supported hook event and stage are required"));
        }
        if hook_file_name(&self.executable).is_none() {
            return Err(invalid(
                "the program must be a file name inside the reviewed hooks folder",
            ));
        }
        if self.sha256.len() != 64 || !self.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid("the hook program has no reviewed digest"));
        }
        if self.args.len() > HOOK_ARGS_MAX
            || self
                .args
                .iter()
                .any(|arg| arg.len() > HOOK_ARG_BYTES || !is_plain(arg))
        {
            return Err(invalid(
                "a hook takes at most 16 plain arguments of up to 256 bytes each",
            ));
        }
        if !(1..=HOOK_TIMEOUT_MAX_SECONDS).contains(&self.timeout_seconds) {
            return Err(invalid("the hook time limit is from 1 to 60 seconds"));
        }
        if self.blocking && self.stage != "pre" {
            return Err(invalid("only a hook that runs before can stop the change"));
        }
        if self.description.chars().count() > HOOK_DESCRIPTION_MAX || !is_plain(&self.description) {
            return Err(invalid(
                "the hook description is plain text of up to 120 characters",
            ));
        }
        Ok(())
    }
}

/// The saved registry. One that does not hold is refused, never read as empty: it could hide a
/// hook that must stop a change.
pub fn read_hook_registry(state_root: &Path) -> Result<HookRegistry> {
    let path = state_root.join(crate::paths::server_file(HOOKS_FILE));
    let refused = || {
        XpanelError::with_detail(
            ErrorCode::PreconditionFailed,
            "the saved lifecycle hooks cannot be read",
            std::collections::BTreeMap::from([
                (
                    "reason".to_owned(),
                    serde_json::json!("hook_registry_invalid"),
                ),
                ("stateChanged".to_owned(), serde_json::json!(false)),
            ]),
        )
    };
    let registry: HookRegistry = read_json_if_exists(&path)
        .map_err(|_| refused())?
        .unwrap_or_default();
    if registry.hooks.len() > HOOKS_MAX || registry.hooks.iter().any(|h| h.check().is_err()) {
        return Err(refused());
    }
    Ok(registry)
}

impl HookRegistry {
    /// The enabled hooks of one event and stage, in the order they run.
    pub fn due<'a>(
        &'a self,
        point: &'a str,
        stage: &'a str,
    ) -> impl Iterator<Item = &'a HookEntry> {
        self.hooks
            .iter()
            .filter(move |h| h.enabled && h.point == point && h.stage == stage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> HookEntry {
        HookEntry {
            id: "11111111-1111-4111-8111-111111111111".into(),
            point: "account.suspend".into(),
            stage: "pre".into(),
            executable: format!("{HOOKS_DIRECTORY}/billing.sh"),
            sha256: "a".repeat(64),
            args: vec!["--mode".into()],
            timeout_seconds: 10,
            enabled: true,
            blocking: true,
            description: "Billing".into(),
        }
    }

    #[test]
    fn a_hook_names_one_reviewed_program_and_a_supported_stage() {
        assert!(entry().check().is_ok());
        for executable in ["/bin/sh", "/usr/local/libexec/xpanel/hooks/../x", ""] {
            let hook = HookEntry {
                executable: executable.into(),
                ..entry()
            };
            assert!(hook.check().is_err(), "{executable}");
        }
        let early = HookEntry {
            point: "account.create".into(),
            ..entry()
        };
        assert!(early.check().is_err());
        let late = HookEntry {
            stage: "post".into(),
            ..entry()
        };
        assert!(late.check().is_err(), "a post hook cannot stop the change");
        let line = HookEntry {
            args: vec!["a\nb".into()],
            ..entry()
        };
        assert!(line.check().is_err());
    }
}
