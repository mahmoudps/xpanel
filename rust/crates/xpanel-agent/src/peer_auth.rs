//! Kernel peer identity verification via `xpanel-peer-identity`,
//! root-owned credential loading, and caller authorization (`x-xpanel-agent-token` + `x-xpanel-principal-id`).

use crate::crypto_util::{constant_time_eq, is_hex_64};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::ports::{
    AccountRecord, AgentDbPort, PrincipalRecord, is_active_account_status, is_valid_uuid,
};
use crate::state_store::FileDesiredStateStore;
use axum::http::HeaderMap;
use std::collections::BTreeSet;
use std::ffi::CString;
use std::fs::{self, File};
use std::io::Read;
use std::os::fd::RawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::Path;
use xpanel_core::authz::account_login_resells;
use xpanel_core::{AuditOutcome, EntryPoint, ErrorCode, Id, Result};
use xpanel_db::NewAuditEntry;
use xpanel_peer_identity::{
    KernelPeerCredentials, LinuxPeerIdentityVerifier, PeerIdentityVerifier, UnixSocketPeerRelation,
    assert_valid_kernel_peer_credentials,
    resolve_provisioned_peer_uids as peer_resolve_provisioned_uids,
};

#[derive(Debug, Default, Clone, Copy)]
pub struct LinuxPeerVerifier;

impl LinuxPeerVerifier {
    pub fn get_socket_peer_cred(&self, fd: RawFd) -> Result<KernelPeerCredentials> {
        let cred = LinuxPeerIdentityVerifier.get_socket_peer_cred(fd)?;
        assert_valid_kernel_peer_credentials(cred)
    }

    pub fn get_unix_socket_peer(&self, fd: RawFd) -> Result<UnixSocketPeerRelation> {
        LinuxPeerIdentityVerifier.get_unix_socket_peer(fd)
    }
}

#[derive(Debug, Clone)]
pub struct VerifiedRequestPeer {
    pub peer: KernelPeerCredentials,
    pub allowed_uids: BTreeSet<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallerRole {
    Root,
    Reseller,
    User,
}

impl CallerRole {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Reseller => "reseller",
            Self::User => "user",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AgentCallerIdentity {
    pub principal_id: Id,
    pub actor: String,
    pub role: CallerRole,
    pub account_id: Option<Id>,
    pub reseller_id: Option<Id>,
}

pub fn assert_root_owned_agent_path(path: &Path) -> Result<()> {
    if !path.is_absolute() {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "protected agent paths require an absolute Linux path",
        ));
    }
    let mut current = path.to_path_buf();
    loop {
        let meta = fs::symlink_metadata(&current).map_err(|_| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("protected path does not exist: {}", current.display()),
            )
        })?;
        if !meta.is_dir()
            || meta.file_type().is_symlink()
            || meta.uid() != 0
            || (meta.mode() & 0o022) != 0
        {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "agent paths must traverse root-owned directories without group or other write access",
            ));
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent.to_path_buf(),
            _ => return Ok(()),
        }
    }
}

/// A regular file of root that no one else can change, in folders no one else can change.
pub fn assert_root_owned_agent_file(path: &Path) -> Result<()> {
    let refused = || {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!(
                "{} must be a regular file of root that no one else can change",
                path.display()
            ),
        )
    };
    assert_root_owned_agent_path(path.parent().ok_or_else(refused)?)?;
    let meta = fs::symlink_metadata(path).map_err(|_| refused())?;
    if !meta.is_file() || meta.uid() != 0 || (meta.mode() & 0o022) != 0 {
        return Err(refused());
    }
    Ok(())
}

pub fn open_nofollow_readonly(path: &Path) -> Result<File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true).custom_flags(libc::O_NOFOLLOW);
    opts.open(path).map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("unable to open {} safely: {e}", path.display()),
        )
    })
}

pub fn assert_agent_credential(token: &str) -> Result<String> {
    if !is_hex_64(token) {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "agent requires a provisioned 32-byte hexadecimal service credential",
        ));
    }
    Ok(token.to_string())
}

pub fn load_agent_credential_file(path: &Path) -> Result<String> {
    if !path.is_absolute() {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "protected agent credential files require an absolute Linux path",
        ));
    }
    let parent = path.parent().ok_or_else(|| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "credential path lacks parent",
        )
    })?;
    assert_root_owned_agent_path(parent)?;
    let mut file = open_nofollow_readonly(path)?;
    let meta = file.metadata().map_err(|_| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "unable to stat agent credential file",
        )
    })?;
    let perm = meta.mode() & 0o7777;
    if !meta.is_file() || meta.uid() != 0 || (perm != 0o600 && perm != 0o640) || meta.len() > 65 {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "agent credential must be a root-owned regular file with mode 0600 or 0640",
        ));
    }
    let mut buf = String::new();
    file.read_to_string(&mut buf).map_err(|_| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "agent credential file is not valid UTF-8",
        )
    })?;
    assert_agent_credential(buf.trim())
}

pub fn resolve_provisioned_peer_uids(
    socket_gid: u32,
    explicit_uids: &[u32],
    allow_root_peer: bool,
) -> Result<BTreeSet<u32>> {
    let explicit = if explicit_uids.is_empty() {
        None
    } else {
        Some(explicit_uids)
    };
    peer_resolve_provisioned_uids(socket_gid, explicit, Some(allow_root_peer), None, None)
}

pub fn resolve_group_gid_by_name(name: &str) -> Option<u32> {
    let text = fs::read_to_string("/etc/group").ok()?;
    for line in text.lines() {
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() >= 3
            && parts[0] == name
            && let Ok(gid) = parts[2].parse::<u32>()
        {
            return Some(gid);
        }
    }
    None
}

pub fn strip_forged_peer_headers(headers: &mut HeaderMap) {
    let keys: Vec<_> = headers
        .keys()
        .filter(|k| {
            let lower = k.as_str().to_ascii_lowercase();
            lower.starts_with("x-xpanel-peer")
                || lower == "x-peer-uid"
                || lower == "x-peer-pid"
                || lower == "x-peer-gid"
        })
        .cloned()
        .collect();
    for k in keys {
        headers.remove(k);
    }
}

pub async fn assert_socket_peer_authorized(
    verified: Option<&VerifiedRequestPeer>,
    configured_allowed: Option<&BTreeSet<u32>>,
    db: &dyn AgentDbPort,
    pathname: &str,
) -> Result<Option<KernelPeerCredentials>> {
    let Some(ctx) = verified else {
        if configured_allowed.is_some() {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "kernel socket peer identity verification is required",
            ));
        }
        return Ok(None);
    };
    let peer = assert_valid_kernel_peer_credentials(ctx.peer)?;
    let effective: BTreeSet<u32> = match configured_allowed {
        Some(cfg) => cfg.intersection(&ctx.allowed_uids).copied().collect(),
        None => ctx.allowed_uids.clone(),
    };
    if effective.is_empty() {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "no authorized socket peer UIDs are configured",
        ));
    }
    if !effective.contains(&peer.uid) {
        let mut detail = std::collections::BTreeMap::new();
        detail.insert("peerUid".into(), serde_json::json!(peer.uid));
        detail.insert("peerGid".into(), serde_json::json!(peer.gid));
        detail.insert("peerPid".into(), serde_json::json!(peer.pid));
        detail.insert(
            "expectedUids".into(),
            serde_json::json!(effective.iter().copied().collect::<Vec<_>>()),
        );
        detail.insert("peerSource".into(), serde_json::json!("SO_PEERCRED"));
        let _ = db
            .append_audit(NewAuditEntry {
                actor: format!("uid:{}", peer.uid),
                action: "agent.peer_denied".to_string(),
                target: pathname.to_string(),
                detail,
                outcome: AuditOutcome::Denied,
                principal_id: None,
                ip: None,
            })
            .await;
        return Err(xpanel_err_detail(
            ErrorCode::Forbidden,
            "unauthorized socket peer identity",
            &[
                ("peerUid", serde_json::json!(peer.uid)),
                ("peerGid", serde_json::json!(peer.gid)),
                ("peerPid", serde_json::json!(peer.pid)),
                ("peerSource", serde_json::json!("SO_PEERCRED")),
                ("credentialSource", serde_json::json!("SO_PEERCRED")),
            ],
        ));
    }
    Ok(Some(peer))
}

pub fn authenticate_service_token(headers: &HeaderMap, expected_token: &str) -> Result<()> {
    let provided = headers
        .get("x-xpanel-agent-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if provided.is_empty() || !constant_time_eq(provided.as_bytes(), expected_token.as_bytes()) {
        return Err(xpanel_err(
            ErrorCode::Unauthenticated,
            "invalid or missing agent service authentication",
        ));
    }
    Ok(())
}

pub async fn authenticate_caller(
    headers: &HeaderMap,
    db: &dyn AgentDbPort,
    store: &FileDesiredStateStore,
) -> Result<AgentCallerIdentity> {
    let principal_id = headers
        .get("x-xpanel-principal-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim();
    if !is_valid_uuid(principal_id) {
        return Err(xpanel_err(
            ErrorCode::Unauthenticated,
            "an enabled authenticated principal is required",
        ));
    }
    let principal: PrincipalRecord = db
        .get_principal(principal_id)
        .await?
        .filter(|p| !p.disabled)
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Unauthenticated,
                "an enabled authenticated principal is required",
            )
        })?;
    let on_xwhm = headers
        .get("x-xpanel-entry-point")
        .is_some_and(|v| v.as_bytes() == EntryPoint::Xwhm.as_str().as_bytes());
    let role = match principal.kind.as_str() {
        "root" => CallerRole::Root,
        "reseller" => {
            if store.get_reseller(&principal.id)?.is_none() {
                return Err(xpanel_err(
                    ErrorCode::Unauthenticated,
                    "reseller identity is not available",
                ));
            }
            CallerRole::Reseller
        }
        "user" => {
            let acc = match principal.account_id.as_deref() {
                Some(aid) => store.get_account(aid)?,
                None => None,
            };
            let Some(acc) = acc else {
                return Err(xpanel_err(ErrorCode::Forbidden, "account is not active"));
            };
            if !is_active_account_status(acc.account.status) {
                return Err(xpanel_err(ErrorCode::Forbidden, "account is not active"));
            }
            // On xWHM an account's own login is the reseller root made of the account, or nobody.
            if on_xwhm {
                if !store.get_reseller(&principal.id)?.is_some_and(|r| {
                    account_login_resells(
                        &principal.id,
                        r.suspended,
                        acc.account.status,
                        acc.account.owner_id.as_deref(),
                    )
                }) {
                    return Err(xpanel_err(
                        ErrorCode::Unauthenticated,
                        "reseller identity is not available",
                    ));
                }
                CallerRole::Reseller
            } else {
                CallerRole::User
            }
        }
        _ => {
            return Err(xpanel_err(
                ErrorCode::Unauthenticated,
                "unsupported principal role",
            ));
        }
    };
    Ok(AgentCallerIdentity {
        principal_id: principal.id.clone(),
        actor: principal.username.clone(),
        reseller_id: if role == CallerRole::Reseller {
            Some(principal.id)
        } else {
            None
        },
        account_id: principal.account_id.filter(|_| role == CallerRole::User),
        role,
    })
}

pub async fn assert_root_caller(
    caller: &AgentCallerIdentity,
    db: &dyn AgentDbPort,
    target: &str,
) -> Result<()> {
    if caller.role != CallerRole::Root {
        let mut detail = std::collections::BTreeMap::new();
        detail.insert("requiredRole".into(), serde_json::json!("root"));
        detail.insert("actualRole".into(), serde_json::json!(caller.role.as_str()));
        let _ = db
            .append_audit(NewAuditEntry {
                actor: caller.actor.clone(),
                action: "agent.access_denied".to_string(),
                target: target.to_string(),
                detail,
                outcome: AuditOutcome::Denied,
                principal_id: Some(caller.principal_id.clone()),
                ip: None,
            })
            .await;
        return Err(xpanel_err(
            ErrorCode::Forbidden,
            "root role is required for this agent operation",
        ));
    }
    Ok(())
}

pub async fn assert_account_caller(
    caller: &AgentCallerIdentity,
    account: &AccountRecord,
    db: &dyn AgentDbPort,
    op_name: &str,
) -> Result<()> {
    if caller.role == CallerRole::Root {
        return Ok(());
    }
    if !is_active_account_status(account.account.status) {
        return Err(xpanel_err(ErrorCode::Forbidden, "account is not active"));
    }
    if caller.role == CallerRole::Reseller
        && caller.reseller_id.as_deref() == account.account.owner_id.as_deref()
        && caller.reseller_id.is_some()
    {
        return Ok(());
    }
    if caller.role == CallerRole::User
        && caller.account_id.as_deref() == Some(account.account.id.as_str())
    {
        return Ok(());
    }
    let mut detail = std::collections::BTreeMap::new();
    detail.insert("op".into(), serde_json::json!(op_name));
    detail.insert("callerRole".into(), serde_json::json!(caller.role.as_str()));
    detail.insert(
        "callerAccountId".into(),
        serde_json::json!(caller.account_id),
    );
    detail.insert(
        "callerResellerId".into(),
        serde_json::json!(caller.reseller_id),
    );
    detail.insert(
        "targetAccountId".into(),
        serde_json::json!(account.account.id),
    );
    let _ = db
        .append_audit(NewAuditEntry {
            actor: caller.actor.clone(),
            action: "agent.access_denied".to_string(),
            target: format!("account:{}", account.account.username),
            detail,
            outcome: AuditOutcome::Denied,
            principal_id: Some(caller.principal_id.clone()),
            ip: None,
        })
        .await;
    Err(xpanel_err(
        ErrorCode::Forbidden,
        format!(
            "caller \"{}\" is not authorized to access account \"{}\"",
            caller.actor, account.account.username
        ),
    ))
}

pub fn chown_root_group(path: &Path, gid: u32) -> Result<()> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| xpanel_err(ErrorCode::Validation, "invalid path for chown"))?;
    let rc = unsafe { libc::chown(c_path.as_ptr(), 0, gid) };
    if rc != 0 {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("chown failed on {}", path.display()),
        ));
    }
    Ok(())
}

pub fn chmod_path(path: &Path, mode: u32) -> Result<()> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| xpanel_err(ErrorCode::Validation, "invalid path for chmod"))?;
    let rc = unsafe { libc::chmod(c_path.as_ptr(), mode as libc::mode_t) };
    if rc != 0 {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("chmod failed on {}", path.display()),
        ));
    }
    Ok(())
}

pub fn verify_socket_metadata(path: &Path, expected_gid: u32, expected_mode: u32) -> Result<()> {
    let meta = fs::symlink_metadata(path).map_err(|_| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "agent socket metadata unreadable",
        )
    })?;
    if !meta.file_type().is_socket()
        || meta.uid() != 0
        || meta.gid() != expected_gid
        || (meta.mode() & 0o7777) != expected_mode
    {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "agent socket permissions were not applied",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_file_is_a_regular_file_only_root_changes() {
        assert!(assert_root_owned_agent_file(Path::new("/etc/passwd")).is_ok());
        assert!(assert_root_owned_agent_file(Path::new("/etc")).is_err());
        assert!(assert_root_owned_agent_file(Path::new("/etc/xpanel-missing.pub")).is_err());
        let own = tempfile_in_tmp();
        assert!(assert_root_owned_agent_file(&own).is_err());
        let _ = fs::remove_file(own);
    }

    fn tempfile_in_tmp() -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("xpanel-key-{}", uuid::Uuid::new_v4()));
        fs::write(&path, "key").unwrap();
        path
    }
}
