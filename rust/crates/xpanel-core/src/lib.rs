//! Core domain types, error taxonomy, validation contracts, authorization,
//! catalog manifest, bilingual i18n, display formatting, and helper wire protocols
//! shared across all xPanel Rust crates and native helpers.

pub mod audit;
pub mod authz;
pub mod catalog;
pub mod completion;
pub mod counted;
pub mod cron;
pub mod display;
pub mod domain_names;
pub mod exact_integer;
pub mod file_kinds;
pub mod file_names;
pub mod i18n;
pub mod progress;
pub mod telemetry;
#[doc(hidden)]
pub mod testing;
pub mod validation;

pub use authz::{Reseller, ResellerAcl, ResellerAclList};
pub use catalog::Catalog;
pub use i18n::{Locale, StoredMessage, Translator, msgid, translator};
pub use validation::DefaultNameValidator;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
use std::fmt;

pub type Id = String;
pub type Result<T> = std::result::Result<T, XpanelError>;

/// Canonical error codes matching `packages/core/src/errors.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    Validation,
    NotFound,
    Forbidden,
    Unauthenticated,
    Conflict,
    LimitExceeded,
    OversellBlocked,
    SelfLockout,
    NoAuthMethod,
    EngineUnavailable,
    ServiceUnavailable,
    ServiceDisabled,
    UnsupportedOs,
    ConfigTestFailed,
    PreconditionFailed,
}

impl ErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Validation => "VALIDATION",
            Self::NotFound => "NOT_FOUND",
            Self::Forbidden => "FORBIDDEN",
            Self::Unauthenticated => "UNAUTHENTICATED",
            Self::Conflict => "CONFLICT",
            Self::LimitExceeded => "LIMIT_EXCEEDED",
            Self::OversellBlocked => "OVERSELL_BLOCKED",
            Self::SelfLockout => "SELF_LOCKOUT",
            Self::NoAuthMethod => "NO_AUTH_METHOD",
            Self::EngineUnavailable => "ENGINE_UNAVAILABLE",
            Self::ServiceUnavailable => "SERVICE_UNAVAILABLE",
            Self::ServiceDisabled => "SERVICE_DISABLED",
            Self::UnsupportedOs => "UNSUPPORTED_OS",
            Self::ConfigTestFailed => "CONFIG_TEST_FAILED",
            Self::PreconditionFailed => "PRECONDITION_FAILED",
        }
    }

    pub const fn http_status(self) -> u16 {
        match self {
            Self::Validation => 400,
            Self::NotFound => 404,
            Self::Forbidden => 403,
            Self::Unauthenticated => 401,
            Self::Conflict => 409,
            Self::LimitExceeded
            | Self::OversellBlocked
            | Self::SelfLockout
            | Self::NoAuthMethod => 422,
            Self::EngineUnavailable | Self::ServiceDisabled | Self::UnsupportedOs => 409,
            Self::ServiceUnavailable => 503,
            Self::ConfigTestFailed => 500,
            Self::PreconditionFailed => 412,
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{code}: {message}")]
pub struct XpanelError {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub detail: BTreeMap<String, serde_json::Value>,
}

impl XpanelError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            detail: BTreeMap::new(),
        }
    }

    pub fn with_detail(
        code: ErrorCode,
        message: impl Into<String>,
        detail: BTreeMap<String, serde_json::Value>,
    ) -> Self {
        Self {
            code,
            message: message.into(),
            detail,
        }
    }

    /// Names the input the refusal is about, so a form shows the message on that field.
    pub fn on_field(mut self, name: &str) -> Self {
        self.detail
            .insert("field".to_owned(), serde_json::json!(name));
        self
    }

    pub const fn status(&self) -> u16 {
        self.code.http_status()
    }
}

/// The refusal of a write that had no room, in words the reader can act on: a full disk, or an
/// account at its disk limit. `None` for any other error.
pub fn no_room(error: &std::io::Error) -> Option<XpanelError> {
    let message = match error.kind() {
        std::io::ErrorKind::StorageFull => msgid(
            "The server's disk is full, so this was not saved. The administrator frees space on the Logs page or by deleting old backups.",
        ),
        std::io::ErrorKind::QuotaExceeded => msgid(
            "The account has used all of its disk space, so this was not saved. Delete files it no longer needs, or raise its disk limit.",
        ),
        _ => return None,
    };
    Some(XpanelError::new(ErrorCode::LimitExceeded, message))
}

/// A capped quantity (`u64` or `"unlimited"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    Bounded(u64),
    Unlimited,
}

impl Limit {
    pub const fn is_unlimited(self) -> bool {
        matches!(self, Self::Unlimited)
    }

    pub const fn fits(self, used: u64, adding: u64) -> bool {
        match self {
            Self::Unlimited => true,
            Self::Bounded(cap) => match used.checked_add(adding) {
                Some(total) => total <= cap,
                None => false,
            },
        }
    }
}

impl Serialize for Limit {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match *self {
            Self::Unlimited => serializer.serialize_str("unlimited"),
            Self::Bounded(n) => serializer.serialize_u64(n),
        }
    }
}

impl<'de> Deserialize<'de> for Limit {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct LimitVisitor;
        impl<'de> Visitor<'de> for LimitVisitor {
            type Value = Limit;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a non-negative integer or \"unlimited\"")
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Self::Value, E> {
                Ok(Limit::Bounded(v))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<Self::Value, E> {
                u64::try_from(v)
                    .map(Limit::Bounded)
                    .map_err(|_| de::Error::custom("limit must be non-negative"))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                if v == "unlimited" {
                    Ok(Limit::Unlimited)
                } else {
                    Err(de::Error::custom("limit string must be \"unlimited\""))
                }
            }
        }
        deserializer.deserialize_any(LimitVisitor)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryPoint {
    Xpanel,
    Xwhm,
    Xmail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Apache,
    Openlitespeed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PhpHandler {
    /// A record can still name `cgi` or `suphp`, two choices of earlier releases that never ran a
    /// page: such a site runs through PHP-FPM.
    #[serde(alias = "cgi", alias = "suphp")]
    Fpm,
    Lsphp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FpmMode {
    Ondemand,
    Dynamic,
    Static,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SiteType {
    Php,
    Static,
    Proxy,
    Node,
    Python,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DomainKind {
    Primary,
    Addon,
    Alias,
    Subdomain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccountStatus {
    Active,
    Suspended,
    Terminating,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShellAccess {
    None,
    Jailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApacheMpm {
    Itk,
    Prefork,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OsFamily {
    Debian,
    Rhel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TeamRole {
    Administrator,
    Database,
    Email,
    Web,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Principal {
    Root {
        id: Id,
        username: String,
    },
    Reseller {
        id: Id,
        username: String,
        /// The hosting account whose own login this is, when root gave that account reseller
        /// access; absent for a reseller with a separate login.
        #[serde(rename = "accountId", default, skip_serializing_if = "Option::is_none")]
        account_id: Option<Id>,
    },
    User {
        id: Id,
        username: String,
        #[serde(rename = "accountId")]
        account_id: Id,
    },
}

impl Principal {
    /// A hosting account's own login, acting as the reseller root made of that account.
    pub const fn is_account_reseller(&self) -> bool {
        matches!(
            self,
            Self::Reseller {
                account_id: Some(_),
                ..
            }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamPrincipal {
    pub kind: String,
    pub id: Id,
    pub username: String,
    pub login: String,
    pub account_id: Id,
    pub roles: Vec<TeamRole>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceLimits {
    pub disk_mb: Limit,
    pub bandwidth_mb_month: Limit,
    pub io_read_bps: Limit,
    pub io_write_bps: Limit,
    pub io_read_iops: Limit,
    pub io_write_iops: Limit,
    pub memory_mb: Limit,
    pub max_processes: Limit,
    pub cpu_percent: Limit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanCaps {
    pub addon_domains: Limit,
    pub alias_domains: Limit,
    pub subdomains: Limit,
    pub mailboxes: Limit,
    pub forwarders: Limit,
    pub mailing_lists: Limit,
    pub ftp_accounts: Limit,
    pub databases: Limit,
    pub php_workers: Limit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub id: Id,
    pub name: String,
    pub owner_id: Option<Id>,
    pub feature_list_id: Id,
    pub resources: ResourceLimits,
    pub caps: PlanCaps,
    pub dedicated_ip: bool,
    pub shell: ShellAccess,
    pub default_mailbox_quota_mb: Limit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enforce_bandwidth: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeatureList {
    pub id: Id,
    pub name: String,
    pub owner_id: Option<Id>,
    pub disabled: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub id: Id,
    pub username: String,
    pub uid: u32,
    pub gid: u32,
    pub home: String,
    pub primary_domain: String,
    pub plan_id: Id,
    pub owner_id: Option<Id>,
    pub status: AccountStatus,
    pub suspend_reason: Option<String>,
    pub contact_email: String,
    pub ipv4: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv6: Option<String>,
    pub shell: ShellAccess,
    pub created_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuditOutcome {
    Ok,
    Denied,
    Failed,
}

pub const GENESIS_AUDIT_HASH: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

/// Naming & validation constants (`packages/core/src/rules/naming.ts`).
pub mod rules {
    use crate::{ErrorCode, Result, XpanelError};

    pub const USERNAME_MAX: usize = 16;
    pub const DOMAIN_MAX: usize = 253;
    pub const DOMAIN_LABEL_MAX: usize = 63;
    pub const DB_NAME_MAX: usize = 64;
    pub const DB_USER_MAX: usize = 32;
    pub const EMAIL_LOCAL_MAX: usize = 64;
    pub const EMAIL_MAX: usize = 254;

    /// Pure domain-name / identifier validator contract implemented in Wave 2.
    pub trait NameValidator {
        fn validate_username(&self, name: &str) -> Result<String>;
        fn validate_domain_name(&self, input: &str) -> Result<String>;
        fn validate_wildcard_name(&self, input: &str) -> Result<String>;
        fn validate_email_local_part(&self, input: &str) -> Result<String>;
        fn service_login(&self, local: &str, domain: &str) -> Result<String>;
        fn db_name(&self, username: &str, suffix: &str) -> Result<String>;
        fn db_user_name(&self, username: &str, suffix: &str) -> Result<String>;
    }

    pub fn invalid(message: impl Into<String>) -> XpanelError {
        XpanelError::new(ErrorCode::Validation, message)
    }

    pub use crate::validation::DefaultNameValidator;
}

/// Wire protocols shared between `xpanel-agent`, `xpanel-account-files`, and `xpanel-terminal-pty`.
pub mod protocol {
    use serde::{Deserialize, Serialize};

    /// How long the agent answers a request that applies a configuration: the ten minutes an
    /// activation may take and a wait for the change before it. Every caller on the way to the
    /// browser or the command line waits a little longer than the one it asks, so the answer comes
    /// from the one that knows it.
    pub const APPLY_WAIT_SECS: u64 = 720;
    pub const API_APPLY_WAIT_SECS: u64 = APPLY_WAIT_SECS + 10;
    pub const CLI_APPLY_WAIT_SECS: u64 = APPLY_WAIT_SECS + 20;
    pub const PROXY_APPLY_WAIT_SECS: u64 = APPLY_WAIT_SECS + 30;

    /// The answer to every request while an update, a rollback or a recovery holds the panel, also
    /// one that was cut.
    pub const PANEL_CLOSED: &str = "The panel is closed while the server is updated or recovered. If it stays closed, run this command on the server as root: xpanel-ctl status";

    /// Sets root's own password for the panel; the password stands on no command line.
    pub const ROOT_PASSWORD_COMMAND: &str = r#"read -rs -p "New root password: " p; printf %s "$p" | xwhmapi root set-password password=@-; unset p"#;

    pub const ACCOUNT_FILE_HELPER_PROTOCOL_VERSION: u32 = 2;
    pub const MAX_HELPER_STDIN_BYTES: usize = 4 * 1024 * 1024;
    pub const MAX_HELPER_STDOUT_BYTES: usize = 4 * 1024 * 1024;
    pub const MAX_HELPER_STDERR_BYTES: usize = 64 * 1024;
    pub const MAX_EDIT_BYTES_CEILING: usize = 1024 * 1024;
    pub const MAX_BINARY_BYTES: usize = 2 * 1024 * 1024;
    pub const MAX_FILE_MODE: u32 = 0o640;
    pub const MAX_DIR_MODE: u32 = 0o750;
    pub const MAX_LIST_ENTRIES_CEILING: usize = 10_000;
    pub const MAX_COPY_BYTES: u64 = 128 * 1024 * 1024;
    /// The applications of the list bring up to 80,000 files, or 760 MiB.
    pub const MAX_ARCHIVE_ENTRIES: usize = 120_000;
    pub const MAX_ARCHIVE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
    /// The memory one run of the file worker gets, which the worker checks before it starts. The
    /// directory of a large zip is held whole.
    pub fn file_worker_memory(archive: bool) -> u64 {
        if archive { 192 << 20 } else { 64 << 20 }
    }
    pub const MIN_CONFINED_ACCOUNT_ID: u32 = 1000;
    pub const MAX_CONFINED_ACCOUNT_ID: u32 = 65_533;

    pub const PTY_MAX_PAYLOAD: usize = 4096;
    pub const PTY_MAX_PENDING: usize = 64 * 1024;
    pub const PTY_HANGUP_GRACE_MS: u64 = 2000;
    pub const PTY_MIN_DIMENSION: u16 = 1;
    pub const PTY_MAX_DIMENSION: u16 = 1000;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[repr(u8)]
    pub enum PtyFrameType {
        Input = 0,
        Resize = 1,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct HelperWorkerTelemetry {
        pub pid: u32,
        pub uid: u32,
        pub gid: u32,
        pub cgroup: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct HelperErrorPayload {
        pub code: String,
        pub errno: i32,
        pub errno_name: String,
        pub message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reason: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct HelperResponseEnvelope {
        pub protocol_version: u32,
        pub ok: bool,
        pub op: String,
        pub worker: HelperWorkerTelemetry,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub result: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error: Option<HelperErrorPayload>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct AccountFileContextPayload {
        pub username: String,
        pub uid: u32,
        pub gid: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub home: Option<String>,
        pub home_root: String,
        #[serde(default)]
        pub disk_quota_mb: u64,
        #[serde(default)]
        pub max_edit_bytes: Option<usize>,
        #[serde(default)]
        pub max_file_mode: Option<u32>,
        #[serde(default)]
        pub max_dir_mode: Option<u32>,
        #[serde(default)]
        pub max_list_entries: Option<usize>,
        #[serde(default)]
        pub cgroup_path: Option<String>,
        pub require_cgroup: bool,
        pub worker_unit: String,
        #[serde(default)]
        pub hold_open_ms: Option<u64>,
    }

    /// `source` without `cuts`, which are in order and do not overlap.
    pub fn without(source: &[u8], cuts: &[(usize, usize)]) -> Vec<u8> {
        let mut kept = Vec::with_capacity(source.len());
        let mut at = 0;
        for (start, end) in cuts {
            kept.extend_from_slice(&source[at..*start]);
            at = *end;
        }
        kept.extend_from_slice(&source[at..]);
        kept
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "op", rename_all = "kebab-case")]
    pub enum AccountFileRequest {
        List {
            path: String,
            #[serde(rename = "showHidden")]
            show_hidden: bool,
        },
        /// A folder as a page shows it: all its entries, or one page of a folder too large for one
        /// answer. `List` answers a program and fails rather than leave an entry out.
        Browse {
            path: String,
            #[serde(rename = "showHidden")]
            show_hidden: bool,
            search: String,
            page: u64,
            #[serde(rename = "pageSize")]
            page_size: u64,
        },
        Read {
            path: String,
        },
        Write {
            path: String,
            content: String,
            overwrite: bool,
            mode: u32,
        },
        WriteChecked {
            path: String,
            content: String,
            remove: bool,
            #[serde(rename = "expectedExists")]
            expected_exists: bool,
            #[serde(rename = "expectedContent")]
            expected_content: String,
            #[serde(rename = "expectedMtime")]
            expected_mtime: String,
            mode: u32,
        },
        PutBytes {
            path: String,
            #[serde(rename = "contentBase64")]
            content_base64: String,
            overwrite: bool,
            mode: u32,
        },
        GetBytes {
            path: String,
        },
        Mkdir {
            path: String,
            mode: u32,
        },
        Chmod {
            path: String,
            mode: u32,
        },
        Move {
            path: String,
            destination: String,
        },
        Copy {
            path: String,
            destination: String,
        },
        /// The SHA-256 of one regular file.
        Digest {
            path: String,
        },
        /// One slice of a search for what an intruder left; `after` is the `next` of the slice
        /// before. Only files that changed at or after `since` (seconds) are read, and those in
        /// `also`, which an earlier search found.
        ScanTree {
            path: String,
            after: String,
            since: i64,
            also: Vec<String>,
        },
        /// The same search in named files of the folder `path`; `read` tells how many of them, from
        /// the first on, this call came to.
        ScanFiles {
            path: String,
            files: Vec<String>,
        },
        /// One slice of a comparison with the MD5 sums of the files' publisher; `folders` hold
        /// nothing but those files.
        CheckOriginals {
            path: String,
            after: String,
            since: i64,
            also: Vec<String>,
            sums: std::collections::BTreeMap<String, Vec<String>>,
            folders: Vec<String>,
        },
        Compress {
            paths: Vec<String>,
            destination: String,
        },
        Extract {
            path: String,
            destination: String,
        },
        Trash {
            path: String,
        },
        ListTrash,
        Restore {
            #[serde(rename = "trashId")]
            trash_id: String,
            overwrite: bool,
        },
        EmptyTrash {
            #[serde(
                rename = "olderThanDays",
                default,
                skip_serializing_if = "Option::is_none"
            )]
            older_than_days: Option<u64>,
        },
        PurgeTrash {
            #[serde(rename = "trashId")]
            trash_id: String,
            #[serde(rename = "originalPath")]
            original_path: String,
            #[serde(rename = "deletedAt")]
            deleted_at: String,
        },
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct HelperStdinPayload {
        pub protocol_version: u32,
        pub context: AccountFileContextPayload,
        pub request: AccountFileRequest,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "lowercase")]
    pub enum FileEntryKind {
        File,
        Directory,
        Symlink,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct FileEntry {
        pub name: String,
        pub path: String,
        pub kind: FileEntryKind,
        pub size_bytes: u64,
        pub mode: u32,
        pub mtime: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct FolderView {
        pub entries: Vec<FileEntry>,
        /// The entries that match the search, on every page.
        pub total: u64,
        /// The folder was searched or too large for one answer: `entries` is the page asked for.
        pub paged: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct FileText {
        pub path: String,
        pub content: String,
        pub size_bytes: u64,
        pub mtime: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct FileBytes {
        pub path: String,
        pub content_base64: String,
        pub size_bytes: u64,
        pub mtime: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct TrashItem {
        pub id: String,
        pub original_path: String,
        pub name: String,
        pub size_bytes: u64,
        pub deleted_at: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct ArchiveExtraction {
        pub destination: String,
        pub entries: u64,
        pub bytes: u64,
    }

    /// One line the file helper writes on stderr while it compresses or extracts: the archive
    /// entries done (of the total when known), the bytes done (of the total when known) and the
    /// entry worked on. The first line means the helper's checks passed and the work began.
    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct HelperProgress {
        pub entries: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub entries_total: Option<u64>,
        pub bytes: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub bytes_total: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub item: Option<String>,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error, Write};

    #[test]
    fn a_write_without_room_says_so_in_both_languages() {
        let mut full = std::fs::File::options()
            .write(true)
            .open("/dev/full")
            .expect("the full device");
        let disk = no_room(&full.write_all(b"x").unwrap_err()).expect("a full disk");
        let quota = no_room(&Error::from_raw_os_error(122)).expect("a full account");
        assert_ne!(disk.message, quota.message);
        for refusal in [disk, quota] {
            // Not a 503: the outcome is known.
            assert_eq!(refusal.status(), 422);
            assert!(
                translator(Locale::Ar)
                    .translation(&refusal.message)
                    .is_some()
            );
        }
        assert!(no_room(&Error::from_raw_os_error(13)).is_none());
    }
}
