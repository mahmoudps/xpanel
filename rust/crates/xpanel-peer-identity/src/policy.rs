//! Peer credential validation and provisioned service UID/GID resolution
//! matching `apps/agent/src/peer-identity.ts`.

use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::Read;
use std::os::fd::FromRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::KernelPeerCredentials;

fn precondition_failed(message: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::PreconditionFailed, message)
}

/// Validates kernel `SO_PEERCRED` metadata (`pid > 0`).
pub fn assert_valid_kernel_peer_credentials(
    cred: KernelPeerCredentials,
) -> Result<KernelPeerCredentials> {
    if cred.pid <= 0 {
        return Err(precondition_failed(
            "kernel socket peer credentials contain invalid uid, gid or pid metadata",
        ));
    }
    Ok(cred)
}

/// Normalizes an explicit non-empty allowed peer UID set, optionally adding UID `0`.
pub fn normalize_allowed_peer_uids(
    expected_peer_uids: &[u32],
    allow_root_peer: bool,
) -> Result<BTreeSet<u32>> {
    if expected_peer_uids.is_empty() {
        return Err(precondition_failed(
            "at least one expected peer UID must be configured",
        ));
    }
    let mut set: BTreeSet<u32> = expected_peer_uids.iter().copied().collect();
    if allow_root_peer {
        set.insert(0);
    }
    Ok(set)
}

fn read_root_protected_system_file(path: &Path) -> Result<String> {
    if !path.is_absolute() {
        return Err(precondition_failed(
            "system identity tables require an absolute Linux path",
        ));
    }
    let cpath = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        precondition_failed("system identity tables require an absolute Linux path")
    })?;
    let raw_fd = unsafe {
        libc::open(
            cpath.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw_fd < 0 {
        return Err(precondition_failed(format!(
            "unable to open protected system identity file: {}",
            path.display()
        )));
    }
    let mut file = unsafe { File::from_raw_fd(raw_fd) };
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(raw_fd, &mut st) } != 0
        || (st.st_mode & libc::S_IFMT) != libc::S_IFREG
        || st.st_uid != 0
        || (st.st_mode & 0o022) != 0
    {
        return Err(precondition_failed(format!(
            "system identity file must be root-owned and non-writable: {}",
            path.display()
        )));
    }

    let mut content = String::new();
    file.read_to_string(&mut content).map_err(|_| {
        precondition_failed(format!(
            "unable to read protected system identity file: {}",
            path.display()
        ))
    })?;
    Ok(content)
}

/// Resolves the API service's unique positive primary GID from `/etc/passwd` (or supplied content).
pub fn resolve_service_primary_gid(uid: u32, etc_passwd_content: Option<&str>) -> Result<u32> {
    if uid == 0 {
        return Err(precondition_failed("a positive service uid is required"));
    }
    let owned_passwd;
    let passwd = match etc_passwd_content {
        Some(text) => text,
        None => {
            owned_passwd = read_root_protected_system_file(Path::new("/etc/passwd"))?;
            &owned_passwd
        }
    };

    let mut gids = Vec::new();
    for raw_line in passwd.lines() {
        let line = raw_line.trim();
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() >= 4
            && parts[2].parse::<u32>().ok() == Some(uid)
            && let Ok(gid) = parts[3].parse::<u32>()
        {
            gids.push(gid);
        }
    }

    if gids.len() != 1 || gids[0] == 0 {
        return Err(precondition_failed(
            "the service uid must have exactly one positive primary group",
        ));
    }
    Ok(gids[0])
}

/// Resolves the authorized peer UID set for a dedicated socket group.
pub fn resolve_provisioned_peer_uids(
    gid: u32,
    expected_peer_uids: Option<&[u32]>,
    allow_root_peer: Option<bool>,
    etc_group_content: Option<&str>,
    etc_passwd_content: Option<&str>,
) -> Result<BTreeSet<u32>> {
    if gid == 0 {
        return Err(precondition_failed(
            "agent socket requires a positive numeric dedicated group ID",
        ));
    }
    if let Some(explicit) = expected_peer_uids {
        return normalize_allowed_peer_uids(explicit, allow_root_peer.unwrap_or(false));
    }

    if let Ok(raw_env_uid) = std::env::var("XPANEL_API_UID") {
        let trimmed = raw_env_uid.trim();
        if !trimmed.is_empty() {
            let parsed: u32 = trimmed
                .parse()
                .ok()
                .filter(|&v| v > 0)
                .ok_or_else(|| precondition_failed("XPANEL_API_UID must be a positive safe integer"))?;
            return normalize_allowed_peer_uids(&[parsed], allow_root_peer.unwrap_or(false));
        }
    }

    let owned_group;
    let group_text = match etc_group_content {
        Some(text) => text,
        None => {
            owned_group = read_root_protected_system_file(Path::new("/etc/group"))?;
            &owned_group
        }
    };

    let owned_passwd;
    let passwd_text = match etc_passwd_content {
        Some(text) => text,
        None => {
            owned_passwd = read_root_protected_system_file(Path::new("/etc/passwd"))?;
            &owned_passwd
        }
    };

    let mut users_by_name: HashMap<&str, (u32, u32)> = HashMap::new();
    let mut primary_group_users: Vec<u32> = Vec::new();

    for raw_line in passwd_text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() < 4 {
            continue;
        }
        let username = parts[0];
        if username.is_empty() {
            continue;
        }
        let Ok(uid) = parts[2].parse::<u32>() else {
            continue;
        };
        let Ok(user_gid) = parts[3].parse::<u32>() else {
            continue;
        };
        users_by_name.insert(username, (uid, user_gid));
        if user_gid == gid && uid != 0 {
            primary_group_users.push(uid);
        }
    }

    let mut matched_group_members: Option<Vec<&str>> = None;
    for raw_line in group_text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() < 4 {
            continue;
        }
        let Ok(parsed_gid) = parts[2].parse::<u32>() else {
            continue;
        };
        if parsed_gid != gid {
            continue;
        }
        let members = parts[3]
            .split(',')
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .collect();
        matched_group_members = Some(members);
        break;
    }

    let Some(members) = matched_group_members else {
        return Err(precondition_failed(format!(
            "dedicated agent socket group GID {gid} was not found in /etc/group"
        )));
    };

    let mut candidate_uids: BTreeSet<u32> = primary_group_users.into_iter().collect();
    for member in members {
        if member == "root" {
            continue;
        }
        let Some(&(uid, _)) = users_by_name.get(member) else {
            return Err(precondition_failed(format!(
                "agent socket group member \"{member}\" does not resolve to an unprivileged UID"
            )));
        };
        if uid == 0 {
            return Err(precondition_failed(format!(
                "agent socket group member \"{member}\" does not resolve to an unprivileged UID"
            )));
        }
        candidate_uids.insert(uid);
    }

    if candidate_uids.is_empty() {
        return Err(precondition_failed(
            "agent socket group does not contain a provisioned unprivileged API service identity",
        ));
    }
    if candidate_uids.len() > 1 {
        return Err(precondition_failed(
            "agent socket group contains multiple non-root identities; explicit expectedPeerUid is required",
        ));
    }

    let resolved: Vec<u32> = candidate_uids.into_iter().collect();
    normalize_allowed_peer_uids(&resolved, allow_root_peer.unwrap_or(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_PASSWD: &str = "\
root:x:0:0:root:/root:/bin/bash
xpanel-api:x:998:997:xPanel API:/nonexistent:/usr/sbin/nologin
";
    const SAMPLE_GROUP: &str = "\
root:x:0:
xpanel-api:x:997:
xpanel-agent-sock:x:996:xpanel-api
";

    #[test]
    fn resolves_primary_gid_and_single_peer_uid() {
        assert_eq!(
            resolve_service_primary_gid(998, Some(SAMPLE_PASSWD)).expect("gid"),
            997
        );
        let allowed = resolve_provisioned_peer_uids(
            996,
            None,
            Some(false),
            Some(SAMPLE_GROUP),
            Some(SAMPLE_PASSWD),
        )
        .expect("allowed");
        assert_eq!(allowed, BTreeSet::from([998]));
    }

    #[test]
    fn rejects_ambiguous_group_members() {
        let passwd = "\
xpanel-api:x:998:997:xPanel API:/nonexistent:/usr/sbin/nologin
other:x:995:994:Other:/nonexistent:/usr/sbin/nologin
";
        let group = "xpanel-agent-sock:x:996:xpanel-api,other\n";
        assert!(resolve_provisioned_peer_uids(
            996,
            None,
            None,
            Some(group),
            Some(passwd),
        )
        .is_err());
    }
}
