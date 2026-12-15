//! Canonical error taxonomy and exit codes for `xpanel-lifecycle` and `xpanel-ctl`.

use std::fmt;

use serde::{Deserialize, Serialize};

pub type Result<T> = std::result::Result<T, LifecycleError>;

pub const EXIT_OK: i32 = 0;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_PREREQUISITE: i32 = 3;
pub const EXIT_LOCK_BUSY: i32 = 4;
pub const EXIT_PREVIOUS_FAILURE: i32 = 5;
pub const EXIT_ATTENTION: i32 = 6;
pub const EXIT_BOOTSTRAP_PENDING: i32 = 7;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StructuredErrorReport {
    pub status: String,
    pub outcome: String,
    pub code: String,
    pub message: String,
    pub exit_code: i32,
}

#[derive(Debug, thiserror::Error)]
pub enum LifecycleError {
    /// Benign early completion (e.g. help/version/no-op plan) mapping to exit code 0.
    #[error("{message}")]
    Completed { code: String, message: String },

    /// Invalid CLI arguments or request schema (exit code 2).
    #[error("{code}: {message}")]
    Usage { code: String, message: String },

    /// Lifecycle prerequisites not satisfied / blocked (exit code 3).
    #[error("{code}: {message}")]
    Prerequisite { code: String, message: String },

    /// Another lifecycle operation holds the exclusive lock (exit code 4).
    #[error("{code}: {message}")]
    LockBusy { code: String, message: String },

    /// Previous operation has a verified failure (exit code 5).
    #[error("{code}: {message}")]
    PreviousFailure { code: String, message: String },

    /// Lifecycle state requires attention before another operation (exit code 6).
    #[error("{code}: {message}")]
    Attention { code: String, message: String },

    /// Source preparation completed; application bootstrap remains pending (exit code 7).
    #[error("{code}: {message}")]
    BootstrapPending { code: String, message: String },

    /// Filesystem or OS I/O error (exit code 3).
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },

    /// JSON serialization/deserialization error (exit code 3).
    #[error("{context}: {source}")]
    Json {
        context: String,
        #[source]
        source: serde_json::Error,
    },

    /// Domain/core contract error (exit code 3).
    #[error(transparent)]
    Core(#[from] xpanel_core::XpanelError),
}

impl LifecycleError {
    pub fn completed(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Completed {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn usage(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Usage {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn prerequisite(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Prerequisite {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn lock_busy(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::LockBusy {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn previous_failure(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::PreviousFailure {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn attention(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Attention {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn bootstrap_pending(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::BootstrapPending {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }

    pub fn io_with(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> Self {
        let context = context.into();
        move |source| Self::Io { context, source }
    }

    pub fn json(context: impl Into<String>, source: serde_json::Error) -> Self {
        Self::Json {
            context: context.into(),
            source,
        }
    }

    pub fn json_with(context: impl Into<String>) -> impl FnOnce(serde_json::Error) -> Self {
        let context = context.into();
        move |source| Self::Json { context, source }
    }

    pub const fn exit_code(&self) -> i32 {
        match self {
            Self::Completed { .. } => EXIT_OK,
            Self::Usage { .. } => EXIT_USAGE,
            Self::Prerequisite { .. } | Self::Io { .. } | Self::Json { .. } | Self::Core(_) => {
                EXIT_PREREQUISITE
            }
            Self::LockBusy { .. } => EXIT_LOCK_BUSY,
            Self::PreviousFailure { .. } => EXIT_PREVIOUS_FAILURE,
            Self::Attention { .. } => EXIT_ATTENTION,
            Self::BootstrapPending { .. } => EXIT_BOOTSTRAP_PENDING,
        }
    }

    pub const fn disposition(&self) -> ExitDisposition {
        match self.exit_code() {
            EXIT_OK => ExitDisposition::Ok,
            EXIT_USAGE => ExitDisposition::Usage,
            EXIT_LOCK_BUSY => ExitDisposition::LockBusy,
            EXIT_PREVIOUS_FAILURE => ExitDisposition::PreviousFailure,
            EXIT_ATTENTION => ExitDisposition::Attention,
            EXIT_BOOTSTRAP_PENDING => ExitDisposition::BootstrapPending,
            _ => ExitDisposition::Prerequisite,
        }
    }

    pub fn code(&self) -> &str {
        match self {
            Self::Completed { code, .. }
            | Self::Usage { code, .. }
            | Self::Prerequisite { code, .. }
            | Self::LockBusy { code, .. }
            | Self::PreviousFailure { code, .. }
            | Self::Attention { code, .. }
            | Self::BootstrapPending { code, .. } => code,
            Self::Io { .. } => "LIFECYCLE_IO_ERROR",
            Self::Json { .. } => "LIFECYCLE_JSON_ERROR",
            Self::Core(err) => err.code.as_str(),
        }
    }

    pub const fn outcome(&self) -> &'static str {
        match self.exit_code() {
            EXIT_OK => "read",
            EXIT_ATTENTION => "attention",
            EXIT_BOOTSTRAP_PENDING => "bootstrap-pending",
            _ => "blocked",
        }
    }

    pub const fn is_completed(&self) -> bool {
        matches!(self, Self::Completed { .. })
    }

    pub const fn is_attention(&self) -> bool {
        matches!(self, Self::Attention { .. })
    }

    pub const fn is_lock_busy(&self) -> bool {
        matches!(self, Self::LockBusy { .. })
    }

    pub fn to_report(&self) -> StructuredErrorReport {
        let exit_code = self.exit_code();
        let outcome = self.outcome().to_string();
        let status = if exit_code == EXIT_OK {
            "ok".to_string()
        } else {
            outcome.clone()
        };
        StructuredErrorReport {
            status,
            outcome,
            code: sanitize_machine_code(self.code(), "LIFECYCLE_ERROR"),
            message: self.to_string(),
            exit_code,
        }
    }

    pub fn to_json_value(&self) -> serde_json::Value {
        serde_json::to_value(self.to_report()).unwrap_or_else(|_| {
            serde_json::json!({
                "status": "blocked",
                "outcome": "blocked",
                "code": "LIFECYCLE_ERROR",
                "message": self.to_string(),
                "exitCode": self.exit_code(),
            })
        })
    }

    pub fn to_json_line(&self) -> String {
        let mut line = self.to_json_value().to_string();
        line.push('\n');
        line
    }
}

impl From<std::io::Error> for LifecycleError {
    fn from(source: std::io::Error) -> Self {
        Self::Io {
            context: "lifecycle I/O error".to_string(),
            source,
        }
    }
}

impl From<serde_json::Error> for LifecycleError {
    fn from(source: serde_json::Error) -> Self {
        Self::Json {
            context: "lifecycle JSON error".to_string(),
            source,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitDisposition {
    Ok,
    Usage,
    Prerequisite,
    LockBusy,
    PreviousFailure,
    Attention,
    BootstrapPending,
}

impl ExitDisposition {
    pub const fn code(self) -> i32 {
        match self {
            Self::Ok => EXIT_OK,
            Self::Usage => EXIT_USAGE,
            Self::Prerequisite => EXIT_PREREQUISITE,
            Self::LockBusy => EXIT_LOCK_BUSY,
            Self::PreviousFailure => EXIT_PREVIOUS_FAILURE,
            Self::Attention => EXIT_ATTENTION,
            Self::BootstrapPending => EXIT_BOOTSTRAP_PENDING,
        }
    }

    pub const fn from_exit_code(code: i32) -> Option<Self> {
        match code {
            EXIT_OK => Some(Self::Ok),
            EXIT_USAGE => Some(Self::Usage),
            EXIT_PREREQUISITE => Some(Self::Prerequisite),
            EXIT_LOCK_BUSY => Some(Self::LockBusy),
            EXIT_PREVIOUS_FAILURE => Some(Self::PreviousFailure),
            EXIT_ATTENTION => Some(Self::Attention),
            EXIT_BOOTSTRAP_PENDING => Some(Self::BootstrapPending),
            _ => None,
        }
    }

    pub const fn outcome(self) -> &'static str {
        match self {
            Self::Ok => "read",
            Self::Attention => "attention",
            Self::BootstrapPending => "bootstrap-pending",
            _ => "blocked",
        }
    }
}

impl fmt::Display for ExitDisposition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.code())
    }
}

/// Validates canonical uppercase machine error codes (`^[A-Z][A-Z0-9_]{0,95}$`).
pub fn is_machine_code(code: &str) -> bool {
    let bytes = code.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 96
        && bytes[0].is_ascii_uppercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
}

/// Returns `code` when it is a valid machine code, otherwise `fallback`.
pub fn sanitize_machine_code(code: &str, fallback: &str) -> String {
    if is_machine_code(code) {
        code.to_string()
    } else if is_machine_code(fallback) {
        fallback.to_string()
    } else {
        "LIFECYCLE_ERROR".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_and_outcomes_match_contract() {
        assert_eq!(LifecycleError::completed("DONE", "ok").exit_code(), 0);
        assert_eq!(LifecycleError::usage("BAD_ARG", "bad").exit_code(), 2);
        assert_eq!(LifecycleError::prerequisite("MISSING", "no").exit_code(), 3);
        assert_eq!(LifecycleError::lock_busy("LOCKED", "busy").exit_code(), 4);
        assert_eq!(
            LifecycleError::previous_failure("PREV_FAIL", "failed").exit_code(),
            5
        );
        assert_eq!(LifecycleError::attention("ATTN", "inspect").exit_code(), 6);
        assert_eq!(
            LifecycleError::bootstrap_pending("PENDING", "boot").exit_code(),
            7
        );

        assert_eq!(LifecycleError::completed("DONE", "ok").outcome(), "read");
        assert_eq!(
            LifecycleError::attention("ATTN", "inspect").outcome(),
            "attention"
        );
        assert_eq!(
            LifecycleError::bootstrap_pending("PENDING", "boot").outcome(),
            "bootstrap-pending"
        );
        assert_eq!(
            LifecycleError::prerequisite("MISSING", "no").outcome(),
            "blocked"
        );
    }

    #[test]
    fn machine_code_validation_and_report_serialization() {
        assert!(is_machine_code("TRUSTED_FILE_HASH_DRIFT"));
        assert!(!is_machine_code(""));
        assert!(!is_machine_code("lower_case"));
        assert!(!is_machine_code("1_STARTS_WITH_DIGIT"));
        assert_eq!(
            sanitize_machine_code("bad-code", "FALLBACK_CODE"),
            "FALLBACK_CODE"
        );

        let err = LifecycleError::attention("COORDINATOR_ATTENTION", "requires inspection");
        let report = err.to_report();
        assert_eq!(report.status, "attention");
        assert_eq!(report.outcome, "attention");
        assert_eq!(report.code, "COORDINATOR_ATTENTION");
        assert_eq!(report.exit_code, 6);
        assert_eq!(err.disposition(), ExitDisposition::Attention);
    }
}
