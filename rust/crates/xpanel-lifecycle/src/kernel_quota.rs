//! Kernel filesystem quota configuration, APT kernel-package closure/hook
//! verification, and bootable kernel module checks.
//!
//! Consolidates `scripts/install-kernel-package.mjs` and `apps/agent/src/quota-setup.ts`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use xpanel_core::OsFamily;
use xpanel_os::os_release::{classify_release, read_os_release};

use crate::error::{LifecycleError, Result};
use crate::trust::{sha256_bytes, verify_trusted_dir, write_atomic_file};

const MAX_KERNEL_PACKAGE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_KERNEL_SET_BYTES: u64 = 768 * 1024 * 1024;
const MAX_KERNEL_PACKAGES: usize = 8;
const MAX_STATUS_BYTES: usize = 64 * 1024 * 1024;
const MAX_SIMULATION_BYTES: usize = 65_536;
const MAX_HOOK_BYTES: usize = 1024 * 1024;
const MAX_QUOTA_PATH_BYTES: usize = 1024;
const QUOTA_FSTAB_PATH: &str = "/etc/fstab";
const KERNEL_SNAPSHOT_PREFIX: &str = "/var/lib/xpanel-kernel-inputs/snapshot.";
const TRUSTED_CMD_PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KernelPlanMode {
    Fresh,
    Resume,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyPackageReport {
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KernelPackageRow {
    pub name: String,
    pub version: String,
    pub arch: String,
    pub sha256: String,
    pub bytes: u64,
    pub file: String,
    pub depends: String,
    pub pre_depends: String,
    pub multi_arch: String,
    pub previous: Option<String>,
    pub previous_multi_arch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookArchive {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KernelPlanReport {
    pub schema_version: u32,
    pub mode: KernelPlanMode,
    pub target: String,
    pub version: String,
    pub image_sha256: String,
    pub status_sha256: String,
    pub other_status_sha256: String,
    pub simulation_sha256: String,
    pub rows: Vec<KernelPackageRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KernelModuleCheck {
    pub release: String,
    pub has_quota_formats: bool,
    pub missing_modules: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KernelQuotaModuleStatus {
    pub os_family: Option<String>,
    pub kernels_observed: bool,
    pub ok: bool,
    pub kernels: Vec<KernelModuleCheck>,
    pub missing_releases: Vec<String>,
    pub recommended_packages: Vec<String>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QuotaEnforcementStatus {
    Enabled,
    Disabled,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserQuotaObservation {
    pub filesystem: String,
    pub source: Option<String>,
    pub filesystem_type: Option<String>,
    pub status: QuotaEnforcementStatus,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FstabQuotaObservation {
    pub mountpoint: String,
    pub user_configured: bool,
    pub group_configured: bool,
    pub options: Vec<String>,
}

#[derive(Debug, Clone)]
struct CommandOutput {
    ok: bool,
    code: i32,
    stdout: String,
    stderr: String,
}

fn kernel_err(field: &str, message: impl Into<String>) -> LifecycleError {
    LifecycleError::prerequisite(format!("KERNEL_PLAN_{field}"), message)
}

fn is_lower_hex_64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_debian_pkg_name(s: &str) -> bool {
    let b = s.as_bytes();
    (2..=127).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b[1..].iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'+' | b'.' | b'-')
        })
}

fn is_debian_pkg_name_min1(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 127
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b[1..].iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'+' | b'.' | b'-')
        })
}

fn is_debian_version(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=128).contains(&b.len())
        && b[0].is_ascii_digit()
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'+' | b':' | b'~' | b'-'))
}

fn parse_target_release(name: &str) -> Option<&str> {
    let rel = name.strip_prefix("linux-modules-extra-")?;
    let b = rel.as_bytes();
    if (1..=96).contains(&b.len())
        && b[0].is_ascii_digit()
        && b[1..].iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'+' | b'-')
        })
    {
        Some(rel)
    } else {
        None
    }
}

fn is_kernel_family_package(name: &str) -> bool {
    [
        "linux-image",
        "linux-modules",
        "linux-headers",
        "linux-generic",
    ]
    .iter()
    .any(|prefix| name == *prefix || name.starts_with(&format!("{prefix}-")))
}

fn is_valid_snapshot_dir(dir: &str) -> bool {
    let Some(suffix) = dir.strip_prefix(KERNEL_SNAPSHOT_PREFIX) else {
        return false;
    };
    suffix.len() == 8 && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn same_stat_identity(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.dev() == b.dev()
        && a.ino() == b.ino()
        && a.mode() == b.mode()
        && a.uid() == b.uid()
        && a.gid() == b.gid()
        && a.nlink() == b.nlink()
        && a.len() == b.len()
        && a.mtime_nsec() == b.mtime_nsec()
        && a.ctime_nsec() == b.ctime_nsec()
}

/// Copy one bounded signed `.deb` from an untrusted download path to `destination` (`0600`),
/// verifying exact byte length, SHA-256 digest, `nlink == 1`, and `lstat` stability.
pub fn copy_verified_kernel_package(
    source: &Path,
    destination: &Path,
    expected_sha256: &str,
    expected_bytes: u64,
) -> Result<CopyPackageReport> {
    if source == destination
        || !is_lower_hex_64(expected_sha256)
        || expected_bytes == 0
        || expected_bytes > MAX_KERNEL_PACKAGE_BYTES
    {
        return Err(LifecycleError::usage(
            "KERNEL_PACKAGE_COPY_INPUT_INVALID",
            "kernel package copy input parameters are invalid",
        ));
    }

    let mut input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(source)
        .map_err(|err| {
            LifecycleError::prerequisite(
                "KERNEL_PACKAGE_DOWNLOAD_OPEN_FAILED",
                format!("failed to open source package {}: {err}", source.display()),
            )
        })?;

    let before = input.metadata()?;
    let source_lstat = fs::symlink_metadata(source)?;
    if !before.is_file() || before.nlink() != 1 || before.len() != expected_bytes {
        return Err(LifecycleError::prerequisite(
            "KERNEL_PACKAGE_DOWNLOAD_SHAPE_INVALID",
            "downloaded kernel package must be a single-link regular file with expected size",
        ));
    }
    if !same_stat_identity(&before, &source_lstat) {
        return Err(LifecycleError::prerequisite(
            "KERNEL_PACKAGE_DOWNLOAD_CHANGED",
            "downloaded kernel package changed before copy",
        ));
    }

    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .mode(0o600)
        .open(destination)
        .map_err(|err| {
            LifecycleError::prerequisite(
                "KERNEL_PACKAGE_DESTINATION_OPEN_FAILED",
                format!(
                    "failed to create sealed kernel package {}: {err}",
                    destination.display()
                ),
            )
        })?;

    let named = output.metadata()?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;

    loop {
        let remaining = (expected_bytes - total).saturating_add(1);
        let to_read = (buf.len() as u64).min(remaining) as usize;
        let count = input.read(&mut buf[..to_read])?;
        if count == 0 {
            break;
        }
        let next_total = total.saturating_add(count as u64);
        if next_total > expected_bytes {
            return Err(LifecycleError::prerequisite(
                "KERNEL_PACKAGE_DOWNLOAD_GREW",
                "downloaded kernel package exceeded expected byte length",
            ));
        }
        hasher.update(&buf[..count]);
        output.write_all(&buf[..count]).map_err(|err| {
            LifecycleError::prerequisite(
                "KERNEL_PACKAGE_COPY_SHORT_WRITE",
                format!(
                    "failed writing sealed package {}: {err}",
                    destination.display()
                ),
            )
        })?;
        total = next_total;
    }

    let actual_sha = hex::encode(hasher.finalize());
    if total != expected_bytes || actual_sha != expected_sha256 {
        return Err(LifecycleError::prerequisite(
            "KERNEL_PACKAGE_DOWNLOAD_DIGEST_MISMATCH",
            "downloaded kernel package SHA-256 or byte size mismatch",
        ));
    }

    if !same_stat_identity(&before, &input.metadata()?)
        || !same_stat_identity(&before, &fs::symlink_metadata(source)?)
    {
        return Err(LifecycleError::prerequisite(
            "KERNEL_PACKAGE_DOWNLOAD_CHANGED",
            "downloaded kernel package changed during copy",
        ));
    }

    output.sync_all()?;
    let after = output.metadata()?;
    let target = fs::symlink_metadata(destination)?;
    if !after.is_file()
        || after.dev() != named.dev()
        || after.ino() != named.ino()
        || after.len() != expected_bytes
        || after.nlink() != 1
        || (after.mode() & 0o777) != 0o600
        || !same_stat_identity(&after, &target)
    {
        return Err(LifecycleError::prerequisite(
            "KERNEL_PACKAGE_COPY_TARGET_CHANGED",
            "sealed kernel package target failed post-sync verification",
        ));
    }

    Ok(CopyPackageReport {
        sha256: expected_sha256.to_string(),
        bytes: total,
    })
}

/// Validates `dpkg --audit` output against fresh or resume kernel package mode.
pub fn validate_kernel_audit(
    audit: &str,
    target: &KernelPackageRow,
    mode: KernelPlanMode,
) -> Result<()> {
    if target.previous.is_none() {
        if !audit.is_empty() {
            return Err(kernel_err(
                "DIRTY_DPKG",
                "dpkg audit is non-empty for fresh kernel package plan",
            ));
        }
        return Ok(());
    }

    let lines: Vec<&str> = audit.trim_end().split('\n').collect();
    if mode != KernelPlanMode::Resume
        || target.previous.as_deref() != Some(target.version.as_str())
        || lines.len() != 4
        || lines[0] != "The following packages have been unpacked but not yet configured."
        || lines[1] != "They must be configured using dpkg --configure or the configure"
        || lines[2] != "menu option in dselect for them to work:"
    {
        return Err(kernel_err(
            "PARTIAL_DPKG",
            "dpkg audit does not match expected partial target state",
        ));
    }

    let line4 = lines[3];
    let Some(rest) = line4.strip_prefix(' ') else {
        return Err(kernel_err(
            "PARTIAL_DPKG",
            "unexpected dpkg audit package line",
        ));
    };
    let mut parts = rest.splitn(2, ' ');
    let slot = parts.next().unwrap_or("");
    let desc = parts.next().unwrap_or("").trim_start_matches(' ');
    let expected_amd64 = format!("{}:amd64", target.name);
    if (slot != target.name && slot != expected_amd64)
        || desc.is_empty()
        || !desc.bytes().all(|b| (0x20..=0x7e).contains(&b))
    {
        return Err(kernel_err(
            "PARTIAL_DPKG",
            "dpkg audit mentions unexpected package slot",
        ));
    }
    Ok(())
}

fn parse_dep_clause(clause: &str) -> Option<(String, Option<(String, String)>)> {
    let trimmed = clause.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (pkg_part, ver_part) = if let Some(idx) = trimmed.find('(') {
        let head = trimmed[..idx].trim_end();
        let rest = trimmed[idx..].trim();
        let inner = rest.strip_prefix('(')?.strip_suffix(')')?;
        (head, Some(inner))
    } else {
        (trimmed, None)
    };

    let name = if let Some(base) = pkg_part.strip_suffix(":native") {
        base
    } else if let Some(base) = pkg_part.strip_suffix(":amd64") {
        base
    } else {
        pkg_part
    };

    if !is_debian_pkg_name_min1(name) {
        return None;
    }

    let constraint = if let Some(inner) = ver_part {
        let mut iter = inner.splitn(2, ' ');
        let op = iter.next()?;
        let ver = iter.next()?.trim_start();
        if !matches!(op, "<<" | "<=" | "=" | ">=" | ">>") || !is_debian_version(ver) {
            return None;
        }
        Some((op.to_string(), ver.to_string()))
    } else {
        None
    };

    Some((name.to_string(), constraint))
}

/// Validates closed kernel dependency closure across `rows` and returns `(dep_version, op, wanted)` constraints.
pub fn validate_kernel_closure(rows: &[KernelPackageRow]) -> Result<Vec<(String, String, String)>> {
    if rows.is_empty() || rows.len() > MAX_KERNEL_PACKAGES {
        return Err(kernel_err(
            "PACKAGE_COUNT",
            "kernel closure package count out of bounds",
        ));
    }

    let mut unique_names = BTreeSet::new();
    for (idx, row) in rows.iter().enumerate() {
        if !unique_names.insert(row.name.as_str()) {
            return Err(kernel_err(
                "PACKAGE_COUNT",
                "duplicate package in kernel closure",
            ));
        }
        let valid_identity = is_debian_pkg_name(&row.name)
            && is_debian_version(&row.version)
            && matches!(row.arch.as_str(), "amd64" | "all")
            && if idx == 0 {
                parse_target_release(&row.name).is_some()
                    && row.arch == "amd64"
                    && (row.previous.is_none()
                        || row.previous.as_deref() == Some(row.version.as_str()))
            } else {
                row.previous.is_none() && !is_kernel_family_package(&row.name)
            };
        if !valid_identity {
            return Err(kernel_err(
                "PACKAGE_IDENTITY",
                format!("invalid kernel closure package identity '{}'", row.name),
            ));
        }
    }

    let by_name: BTreeMap<&str, &KernelPackageRow> =
        rows.iter().map(|r| (r.name.as_str(), r)).collect();
    let mut reached = BTreeSet::new();
    let mut queue = Vec::new();
    let mut constraints = Vec::new();

    reached.insert(rows[0].name.as_str());
    queue.push(rows[0].name.as_str());

    while let Some(name) = queue.pop() {
        let row = by_name[name];
        for source in [&row.depends, &row.pre_depends] {
            if source.is_empty() {
                continue;
            }
            for clause in source.split(',') {
                if let Some((dep_name, ver_constraint)) = parse_dep_clause(clause)
                    && let Some(dep_row) = by_name.get(dep_name.as_str())
                {
                    if reached.insert(dep_row.name.as_str()) {
                        queue.push(dep_row.name.as_str());
                    }
                    if let Some((op, wanted)) = ver_constraint {
                        constraints.push((dep_row.version.clone(), op, wanted));
                    }
                }
            }
        }
    }

    if reached.len() != rows.len() {
        return Err(kernel_err(
            "UNRELATED_ARCHIVE",
            "kernel archive closure contains unreachable dependencies",
        ));
    }

    Ok(constraints)
}

/// Verifies no installed package already provides any added dependency in `rows[1..]`.
pub fn validate_kernel_providers(rows: &[KernelPackageRow], output: &str) -> Result<()> {
    let additions: BTreeSet<&str> = rows[1..].iter().map(|r| r.name.as_str()).collect();
    for line in output.trim_end().split('\n') {
        let bytes = line.as_bytes();
        if bytes.len() <= 4 || bytes[1] != b'i' || bytes[3] != b'\t' {
            continue;
        }
        for provision in line[4..].split(',') {
            let trimmed = provision.trim_start();
            let name: String = trimmed
                .chars()
                .take_while(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '+' | '.' | '-')
                })
                .collect();
            if !name.is_empty() && additions.contains(name.as_str()) {
                return Err(kernel_err(
                    "EXISTING_PROVIDER",
                    format!("installed package already provides dependency '{name}'"),
                ));
            }
        }
    }
    Ok(())
}

/// Validates that every `Pre-Depends` of a resuming target is already installed and configured.
pub fn configured_kernel_pre_depends<F, C>(value: &str, mut query: F, mut compare: C) -> Result<()>
where
    F: FnMut(&str) -> Option<(String, String, String, String)>,
    C: FnMut(&str, &str, &str) -> bool,
{
    if value.len() > 8192 {
        return Err(kernel_err(
            "PREDEPENDS",
            "Pre-Depends metadata exceeds 8192 bytes",
        ));
    }
    if value.is_empty() {
        return Ok(());
    }
    let terms: Vec<&str> = value.split(',').collect();
    if terms.len() > 32 {
        return Err(kernel_err("PREDEPENDS", "too many Pre-Depends terms"));
    }
    for term in terms {
        let Some((name, constraint)) = parse_dep_clause(term) else {
            return Err(kernel_err("PREDEPENDS", "unsupported Pre-Depends clause"));
        };
        if !is_debian_pkg_name(&name) {
            return Err(kernel_err("PREDEPENDS", "invalid Pre-Depends package name"));
        }
        let Some((state, pkg, version, arch)) = query(&name) else {
            return Err(kernel_err(
                "PREDEPENDS",
                format!("Pre-Depends package '{name}' is not installed"),
            ));
        };
        if state != "ii "
            || pkg != name
            || !is_debian_version(&version)
            || !matches!(arch.as_str(), "all" | "amd64")
        {
            return Err(kernel_err(
                "PREDEPENDS",
                format!("Pre-Depends package '{name}' is not configured"),
            ));
        }
        if let Some((op, wanted)) = constraint
            && !compare(&version, &op, &wanted)
        {
            return Err(kernel_err(
                "PREDEPENDS",
                format!("Pre-Depends '{name}' version {version} fails {op} {wanted}"),
            ));
        }
    }
    Ok(())
}

/// Computes canonical order-independent SHA-256 of all non-target stanzas in `/var/lib/dpkg/status`.
pub fn other_kernel_status_sha256(status: &str, target: &str, partial: bool) -> Result<String> {
    if parse_target_release(target).is_none()
        || status.is_empty()
        || status.len() > MAX_STATUS_BYTES
        || status.contains('\0')
        || status.contains('\r')
        || status.contains('\u{fffd}')
    {
        return Err(kernel_err("STATUS_DATA", "invalid dpkg status payload"));
    }

    let trimmed = status.trim_end_matches('\n');
    let mut records: BTreeMap<String, String> = BTreeMap::new();
    let mut found = false;

    for paragraph in trimmed.split("\n\n").filter(|p| !p.is_empty()) {
        let mut fields: Vec<String> = Vec::new();
        for line in paragraph.split('\n') {
            if line.starts_with(' ') || line.starts_with('\t') {
                if let Some(last) = fields.last_mut() {
                    last.push('\n');
                    last.push_str(line);
                } else {
                    return Err(kernel_err(
                        "STATUS_DATA",
                        "orphan continuation line in dpkg status",
                    ));
                }
            } else {
                fields.push(line.to_string());
            }
        }

        let mut header: BTreeMap<&str, &str> = BTreeMap::new();
        for field in &fields {
            let Some(colon) = field.find(':') else {
                return Err(kernel_err("STATUS_DATA", "malformed dpkg status field"));
            };
            let key = &field[..colon];
            if key.is_empty()
                || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                || header.contains_key(key)
            {
                return Err(kernel_err(
                    "STATUS_DATA",
                    "duplicate or invalid dpkg status key",
                ));
            }
            header.insert(key, field.as_str());
        }

        let name = header.get("Package").and_then(|v| v.get(9..)).unwrap_or("");
        let arch = header
            .get("Architecture")
            .and_then(|v| v.get(14..))
            .unwrap_or("");
        if !is_debian_pkg_name(name)
            || arch.is_empty()
            || arch.len() > 32
            || !(arch.as_bytes()[0].is_ascii_lowercase() || arch.as_bytes()[0].is_ascii_digit())
            || !arch
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(kernel_err(
                "STATUS_ID",
                "invalid package or architecture in dpkg status",
            ));
        }

        if header.contains_key("Triggers-Awaited") || header.contains_key("Triggers-Pending") {
            return Err(kernel_err(
                "TRIGGER_BACKLOG",
                "pending dpkg triggers present",
            ));
        }

        let state = header.get("Status").and_then(|v| v.get(8..)).unwrap_or("");
        let state_ok = if name == target && partial {
            state == "install ok unpacked"
        } else {
            let mut parts = state.split(' ');
            matches!(
                (parts.next(), parts.next(), parts.next(), parts.next()),
                (
                    Some("install" | "hold" | "deinstall" | "purge" | "unknown"),
                    Some("ok"),
                    Some("installed" | "config-files" | "not-installed"),
                    None
                )
            )
        };
        if !state_ok {
            return Err(kernel_err(
                "PENDING_PACKAGE",
                format!("package '{name}' has non-settled dpkg status '{state}'"),
            ));
        }

        if name == target {
            if found || arch != "amd64" {
                return Err(kernel_err(
                    "STATUS_TARGET",
                    "unexpected target stanza in dpkg status",
                ));
            }
            found = true;
        } else {
            let id = format!("{name}:{arch}");
            if records.contains_key(&id) || records.len() >= 65_536 {
                return Err(kernel_err(
                    "STATUS_ID",
                    "duplicate or excessive dpkg status records",
                ));
            }
            fields.sort();
            let encoded = serde_json::to_string(&fields)?;
            records.insert(id, sha256_bytes(encoded.as_bytes()));
        }
    }

    if partial && !found {
        return Err(kernel_err(
            "STATUS_TARGET",
            "partial target missing from dpkg status",
        ));
    }

    let pairs: Vec<(String, String)> = records.into_iter().collect();
    let encoded_all = serde_json::to_string(&pairs)?;
    Ok(sha256_bytes(encoded_all.as_bytes()))
}

fn expect_operation<'a>(
    seen: &mut BTreeSet<String>,
    action: &str,
    name: &str,
    rows: &'a [KernelPackageRow],
) -> Result<&'a KernelPackageRow> {
    let row = rows
        .iter()
        .find(|r| r.name == name)
        .ok_or_else(|| kernel_err("UNEXPECTED_ACTION", format!("unexpected package '{name}'")))?;
    let key = format!("{action}:{name}");
    if seen.contains(&key) {
        return Err(kernel_err(
            "UNEXPECTED_ACTION",
            format!("duplicate action {key}"),
        ));
    }
    if row.name == rows[0].name && row.previous.is_some() {
        if action != "Conf"
            || !rows[1..]
                .iter()
                .all(|dep| seen.contains(&format!("Conf:{}", dep.name)))
        {
            return Err(kernel_err(
                "PARTIAL_TARGET_ACTION",
                "resuming target must configure only after all dependencies",
            ));
        }
    } else if action == "Conf" && !seen.contains(&format!("Inst:{name}")) {
        return Err(kernel_err(
            "CONFIGURE_BEFORE_UNPACK",
            format!("configure before unpack for '{name}'"),
        ));
    }
    seen.insert(key);
    Ok(row)
}

type SimulationLine<'a> = (
    &'a str,
    &'a str,
    Option<&'a str>,
    Option<&'a str>,
    &'a str,
    &'a str,
    Option<&'a str>,
);

fn parse_simulation_line(line: &str) -> Option<SimulationLine<'_>> {
    let (action, after_action) = if let Some(rest) = line.strip_prefix("Inst ") {
        ("Inst", rest)
    } else {
        let rest = line.strip_prefix("Conf ")?;
        ("Conf", rest)
    };

    let slot_end = after_action.find(' ')?;
    let slot = &after_action[..slot_end];
    let mut rest = &after_action[slot_end + 1..];

    let (name, arch) = if let Some((n, a)) = slot.split_once(':') {
        if !matches!(a, "amd64" | "all") {
            return None;
        }
        (n, Some(a))
    } else {
        (slot, None)
    };
    if !is_debian_pkg_name_min1(name) {
        return None;
    }

    let old = if let Some(after_open) = rest.strip_prefix('[') {
        let close = after_open.find("] ")?;
        let old_ver = &after_open[..close];
        if !is_debian_version(old_ver) {
            return None;
        }
        rest = &after_open[close + 2..];
        Some(old_ver)
    } else {
        None
    };

    let after_paren = rest.strip_prefix('(')?;
    let space_idx = after_paren.find(' ')?;
    let version = &after_paren[..space_idx];
    if !is_debian_version(version) {
        return None;
    }
    let after_ver = &after_paren[space_idx + 1..];
    let close_paren = after_ver.find(')')?;
    let release = &after_ver[..close_paren];
    if release.contains('(') || release.contains('\r') || release.contains('\n') {
        return None;
    }
    let tail = &after_ver[close_paren + 1..];

    let broken = if tail.is_empty() {
        None
    } else {
        let inner = tail.strip_prefix(" [")?.strip_suffix(']')?;
        if !inner.bytes().all(|b| {
            b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || matches!(b, b'+' | b'.' | b':' | b' ' | b'-')
        }) {
            return None;
        }
        Some(inner)
    };

    Some((action, name, arch, old, version, release, broken))
}

/// Validates `apt-get -s -qq` simulation lines against the sealed kernel closure.
pub fn validate_kernel_simulation(output: &str, rows: &[KernelPackageRow]) -> Result<()> {
    validate_kernel_closure(rows)?;
    if output.len() > MAX_SIMULATION_BYTES || output.contains('\0') || output.contains('\r') {
        return Err(kernel_err("SIMULATION_SHAPE", "simulation output invalid"));
    }

    let mut seen = BTreeSet::new();
    for line in output.split('\n') {
        if line.is_empty() {
            continue;
        }
        let Some((action, name, arch, old, version, release, broken)) = parse_simulation_line(line)
        else {
            return Err(kernel_err(
                "SIMULATION_ACTION",
                "unrecognized simulation action line",
            ));
        };
        let row = expect_operation(&mut seen, action, name, rows)?;
        let expected_old = if action == "Inst" {
            row.previous.as_deref()
        } else {
            None
        };
        let arch_ok = arch.is_none_or(|a| a == "amd64" || a == row.arch);
        let release_ok = release.ends_with(&format!("[{}]", row.arch));
        let broken_ok = broken.is_none_or(|b| {
            b.trim().split(' ').filter(|s| !s.is_empty()).all(|id| {
                let pkg = id.split(':').next().unwrap_or("");
                rows.iter().any(|r| r.name == pkg)
            })
        });
        if !arch_ok || version != row.version || old != expected_old || !release_ok || !broken_ok {
            return Err(kernel_err(
                "SIMULATION_TUPLE",
                "simulation line disagrees with sealed row",
            ));
        }
    }

    let expected_count = rows.len() * 2 - if rows[0].previous.is_none() { 0 } else { 1 };
    if seen.len() != expected_count {
        return Err(kernel_err(
            "INCOMPLETE_SIMULATION",
            "simulation action count incomplete",
        ));
    }
    Ok(())
}

fn is_valid_hook_deb_path(path: &str) -> bool {
    path.starts_with('/')
        && path.ends_with(".deb")
        && path.len() > 5
        && !path.split('/').any(|part| part == "." || part == "..")
        && path[1..].bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'_' | b'+' | b'.' | b'/' | b'%' | b':' | b'~' | b'-')
        })
}

/// Validates APT `DPkg::Pre-Install-Pkgs` Version 3 hook stdin frame.
pub fn validate_kernel_hook(input: &str, rows: &[KernelPackageRow]) -> Result<Vec<HookArchive>> {
    validate_kernel_closure(rows)?;
    if input.len() > MAX_HOOK_BYTES
        || input.contains('\0')
        || input.contains('\r')
        || !input.starts_with("VERSION 3\n")
        || !input.ends_with('\n')
    {
        return Err(kernel_err("HOOK_FRAME", "invalid APT Version 3 hook frame"));
    }

    let Some(split) = input.find("\n\n") else {
        return Err(kernel_err(
            "HOOK_CONFIGURATION",
            "missing APT hook config separator",
        ));
    };
    if split < 10 {
        return Err(kernel_err(
            "HOOK_CONFIGURATION",
            "empty APT hook configuration block",
        ));
    }

    let config_block = &input[10..split];
    for entry in config_block.split('\n') {
        let Some(eq) = entry.find('=') else {
            return Err(kernel_err(
                "HOOK_CONFIGURATION",
                "malformed APT hook config entry",
            ));
        };
        let raw_key = &entry[..eq];
        if raw_key.is_empty() || raw_key.chars().any(char::is_whitespace) {
            return Err(kernel_err(
                "HOOK_CONFIGURATION",
                "invalid APT hook config key",
            ));
        }
        if rows[0].previous.is_some() {
            let key = raw_key.to_ascii_lowercase();
            let value = &entry[eq + 1..];
            if matches!(key.as_str(), "dir" | "rootdir" | "dpkg::chroot-directory") && value != "/"
            {
                return Err(kernel_err(
                    "HOOK_INSTALLATION_ROOT",
                    "unexpected APT root override",
                ));
            }
            if key == "dir::state::status" && value != "/var/lib/dpkg/status" {
                return Err(kernel_err(
                    "HOOK_INSTALLATION_ROOT",
                    "unexpected dpkg status override",
                ));
            }
            if key == "dir::bin::dpkg" && value != "/usr/bin/dpkg" {
                return Err(kernel_err(
                    "HOOK_INSTALLATION_ROOT",
                    "unexpected dpkg binary override",
                ));
            }
            if key == "dpkg::options" || key.starts_with("dpkg::options::") {
                return Err(kernel_err(
                    "HOOK_INSTALLATION_ROOT",
                    "dpkg options override forbidden",
                ));
            }
        }
    }

    let actions_block = &input[split + 2..input.len() - 1];
    let mut seen = BTreeSet::new();
    let mut archives = Vec::new();

    for line in actions_block.split('\n') {
        let fields: Vec<&str> = line.split(' ').collect();
        if fields.len() != 9 {
            return Err(kernel_err(
                "HOOK_ACTION",
                "APT hook action line must have 9 fields",
            ));
        }
        let (name, old, old_arch, old_multi, change, version, arch, multi, operation) = (
            fields[0], fields[1], fields[2], fields[3], fields[4], fields[5], fields[6], fields[7],
            fields[8],
        );
        let action = if operation == "**CONFIGURE**" {
            "Conf"
        } else {
            "Inst"
        };
        let row = expect_operation(&mut seen, action, name, rows)?;
        let history_ok = match row.previous.as_deref() {
            None => old == "-" && old_arch == "-" && old_multi == "none" && change == "<",
            Some(prev) => {
                old == prev
                    && old_arch == row.arch
                    && Some(old_multi) == row.previous_multi_arch.as_deref()
                    && change == "="
            }
        };
        if version != row.version || arch != row.arch || multi != row.multi_arch || !history_ok {
            return Err(kernel_err(
                "HOOK_TUPLE",
                "APT hook action disagrees with sealed closure",
            ));
        }
        if action == "Inst" {
            if !is_valid_hook_deb_path(operation) {
                return Err(kernel_err("HOOK_ARCHIVE", "invalid APT hook archive path"));
            }
            archives.push(HookArchive {
                name: name.to_string(),
                path: operation.to_string(),
            });
        }
    }

    let expected_count = rows.len() * 2 - if rows[0].previous.is_none() { 0 } else { 1 };
    if seen.len() != expected_count {
        return Err(kernel_err(
            "INCOMPLETE_HOOK",
            "APT hook action count incomplete",
        ));
    }

    Ok(archives)
}

/// Checks `/proc/locks` lines for an active POSIX advisory write lock owned by `pid`
/// on `(dev, ino)` (`/var/lib/dpkg/lock-frontend`).
pub fn apt_owns_frontend_lock(lines: &[&str], dev: u64, ino: u64, pid: u32) -> bool {
    let expected_major = ((dev >> 8) & 0xfff) | ((dev >> 32) & 0xffff_f000);
    let expected_minor = (dev & 0xff) | ((dev >> 12) & 0xffff_ff00);

    lines.iter().any(|line| {
        let tokens: Vec<&str> = line.split_ascii_whitespace().collect();
        if tokens.len() != 8 {
            return false;
        }
        let Some(lock_id) = tokens[0].strip_suffix(':') else {
            return false;
        };
        if lock_id.is_empty()
            || !lock_id.bytes().all(|b| b.is_ascii_digit())
            || tokens[1] != "POSIX"
            || tokens[2] != "ADVISORY"
            || tokens[3] != "WRITE"
            || tokens[6] != "0"
            || tokens[7] != "EOF"
        {
            return false;
        }
        let Ok(line_pid) = tokens[4].parse::<u32>() else {
            return false;
        };
        if line_pid != pid {
            return false;
        }
        let mut dev_parts = tokens[5].split(':');
        let (Some(maj_hex), Some(min_hex), Some(ino_dec), None) = (
            dev_parts.next(),
            dev_parts.next(),
            dev_parts.next(),
            dev_parts.next(),
        ) else {
            return false;
        };
        let Ok(maj) = u64::from_str_radix(maj_hex, 16) else {
            return false;
        };
        let Ok(min) = u64::from_str_radix(min_hex, 16) else {
            return false;
        };
        let Ok(line_ino) = ino_dec.parse::<u64>() else {
            return false;
        };
        maj == expected_major && min == expected_minor && line_ino == ino
    })
}

fn module_index_contains(module_index: &str, module_name: &str) -> bool {
    let prefix = format!("{module_name}.ko");
    module_index.lines().any(|line| {
        let head = line.split(':').next().unwrap_or("").trim();
        let base = head.rsplit('/').next().unwrap_or(head);
        if base == prefix {
            return true;
        }
        if let Some(ext) = base.strip_prefix(&format!("{prefix}.")) {
            return !ext.is_empty() && ext.bytes().all(|b| b.is_ascii_lowercase());
        }
        false
    })
}

/// Returns true when a kernel's `modules.builtin` + `modules.dep` index lacks `quota_v2` or `quota_tree`.
pub fn kernel_lacks_quota_format(module_index: &str) -> bool {
    !module_index_contains(module_index, "quota_v2")
        || !module_index_contains(module_index, "quota_tree")
}

fn run_clean_command(program: &str, args: &[&str]) -> CommandOutput {
    match Command::new(program)
        .args(args)
        .env_clear()
        .env("PATH", TRUSTED_CMD_PATH)
        .env("LANG", "C")
        .env("LC_ALL", "C")
        .output()
    {
        Ok(out) => CommandOutput {
            ok: out.status.success(),
            code: out.status.code().unwrap_or(1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        },
        Err(err) => CommandOutput {
            ok: false,
            code: 127,
            stdout: String::new(),
            stderr: err.to_string(),
        },
    }
}

fn resolve_command_path<'a>(candidates: &[&'a str]) -> &'a str {
    for &candidate in candidates {
        if Path::new(candidate).exists() {
            return candidate;
        }
    }
    candidates[0]
}

fn detect_host_os_family() -> Option<OsFamily> {
    let raw = read_os_release().ok()?;
    classify_release(&raw).ok().map(|s| s.family)
}

/// Inspects `/boot/vmlinuz-*`, `/lib/modules/<release>/modules.{dep,builtin}`, and distro
/// quota-module packages (`linux-image-extra-virtual*` / `linux-modules-extra-*` on Debian/Ubuntu,
/// `kernel-modules-extra` on EL).
pub fn check_kernel_quota_modules() -> Result<KernelQuotaModuleStatus> {
    let os_family = detect_host_os_family();
    let boot_dir = Path::new("/boot");
    let entries = match fs::read_dir(boot_dir) {
        Ok(e) => e,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(KernelQuotaModuleStatus {
                os_family: os_family.map(|f| format!("{f:?}").to_lowercase()),
                kernels_observed: false,
                ok: false,
                kernels: Vec::new(),
                missing_releases: Vec::new(),
                recommended_packages: Vec::new(),
                detail: Some("/boot is not present on this host".to_string()),
            });
        }
        Err(err) => return Err(LifecycleError::io("failed to read /boot", err)),
    };

    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.starts_with("vmlinuz-"))
        .collect();
    names.sort();

    let mut kernels = Vec::new();
    let mut missing_releases = Vec::new();
    let mut recommended_packages = Vec::new();

    for name in names {
        let release = name.trim_start_matches("vmlinuz-");
        if os_family == Some(OsFamily::Rhel) && release.starts_with("0-rescue-") {
            continue;
        }
        let mod_dir = Path::new("/lib/modules").join(release);
        let dep_path = mod_dir.join("modules.dep");
        let Ok(dep_content) = fs::read_to_string(&dep_path) else {
            continue;
        };
        let builtin_content =
            fs::read_to_string(mod_dir.join("modules.builtin")).unwrap_or_default();
        let combined = format!("{builtin_content}\n{dep_content}");
        let mut missing_modules = Vec::new();
        if !module_index_contains(&combined, "quota_v2") {
            missing_modules.push("quota_v2".to_string());
        }
        if !module_index_contains(&combined, "quota_tree") {
            missing_modules.push("quota_tree".to_string());
        }
        let has_formats = missing_modules.is_empty();
        if !has_formats {
            missing_releases.push(release.to_string());
            match os_family {
                Some(OsFamily::Debian) => {
                    recommended_packages.push(format!("linux-modules-extra-{release}"));
                }
                Some(OsFamily::Rhel) => {
                    recommended_packages.push(format!("kernel-modules-extra-{release}"));
                }
                None => {}
            }
        }
        kernels.push(KernelModuleCheck {
            release: release.to_string(),
            has_quota_formats: has_formats,
            missing_modules,
        });
    }

    if os_family == Some(OsFamily::Debian) {
        let dpkg_out = run_clean_command(
            resolve_command_path(&["/usr/bin/dpkg-query", "/bin/dpkg-query"]),
            &[
                "-W",
                "-f=${db:Status-Abbrev} ${Package}\n",
                "linux-image-virtual*",
            ],
        );
        if dpkg_out.ok {
            for line in dpkg_out.stdout.lines() {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() == 2 && parts[0] == "ii" {
                    let extra_meta =
                        parts[1].replacen("linux-image-virtual", "linux-image-extra-virtual", 1);
                    let extra_check = run_clean_command(
                        resolve_command_path(&["/usr/bin/dpkg-query", "/bin/dpkg-query"]),
                        &["-W", "-f=${db:Status-Abbrev}", &extra_meta],
                    );
                    if !extra_check.ok || extra_check.stdout.trim() != "ii" {
                        recommended_packages.push(extra_meta);
                    }
                }
            }
        }
    } else if os_family == Some(OsFamily::Rhel) && !missing_releases.is_empty() {
        let rpm_check = run_clean_command(
            resolve_command_path(&["/usr/bin/rpm", "/bin/rpm"]),
            &["-q", "kernel-modules-extra"],
        );
        if !rpm_check.ok
            && !recommended_packages
                .iter()
                .any(|p| p == "kernel-modules-extra")
        {
            recommended_packages.push("kernel-modules-extra".to_string());
        }
    }

    recommended_packages.sort();
    recommended_packages.dedup();

    let kernels_observed = !kernels.is_empty();
    let ok = kernels_observed && missing_releases.is_empty();
    Ok(KernelQuotaModuleStatus {
        os_family: os_family.map(|f| format!("{f:?}").to_lowercase()),
        kernels_observed,
        ok,
        kernels,
        missing_releases,
        recommended_packages,
        detail: if kernels_observed {
            None
        } else {
            Some("no bootable kernel with /lib/modules/<release>/modules.dep observed".to_string())
        },
    })
}

fn require_linux_root_ids(code: &str) -> Result<()> {
    let uid = unsafe { libc::getuid() };
    let euid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getgid() };
    let egid = unsafe { libc::getegid() };
    if !cfg!(target_os = "linux") || uid != 0 || euid != 0 || gid != 0 || egid != 0 {
        return Err(LifecycleError::prerequisite(
            code,
            "Linux root privileges (uid/euid/gid/egid == 0) are required",
        ));
    }
    Ok(())
}

fn read_protected_text(path: &Path, limit: usize, private_file: bool) -> Result<String> {
    let parent = path.parent().ok_or_else(|| {
        LifecycleError::usage("KERNEL_PLAN_PARENT_PATH", "protected path lacks parent")
    })?;
    let _pins = verify_trusted_dir(parent)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|err| {
            LifecycleError::prerequisite(
                "KERNEL_PLAN_FILE_AUTHORITY",
                format!("cannot open protected file {}: {err}", path.display()),
            )
        })?;
    let before = file.metadata()?;
    let named = fs::symlink_metadata(path)?;
    if !before.is_file()
        || before.len() > limit as u64
        || before.uid() != 0
        || before.gid() != 0
        || (before.mode() & 0o022) != 0
        || (private_file && (before.nlink() != 1 || (before.mode() & 0o777) != 0o600))
        || !same_stat_identity(&before, &named)
    {
        return Err(LifecycleError::prerequisite(
            "KERNEL_PLAN_FILE_AUTHORITY",
            format!("protected file {} failed authority checks", path.display()),
        ));
    }

    let mut content = String::new();
    (&file)
        .take((limit + 1) as u64)
        .read_to_string(&mut content)?;
    if content.len() > limit {
        return Err(kernel_err(
            "INPUT_SIZE",
            "protected file exceeded size bound",
        ));
    }
    if !same_stat_identity(&before, &file.metadata()?)
        || !same_stat_identity(&before, &fs::symlink_metadata(path)?)
    {
        return Err(kernel_err(
            "FILE_CHANGED",
            "protected file changed during read",
        ));
    }
    Ok(content)
}

fn read_protected_digest(path: &Path, limit: u64, private_file: bool) -> Result<(u64, String)> {
    let parent = path.parent().ok_or_else(|| {
        LifecycleError::usage("KERNEL_PLAN_PARENT_PATH", "protected path lacks parent")
    })?;
    let _pins = verify_trusted_dir(parent)?;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|err| {
            LifecycleError::prerequisite(
                "KERNEL_PLAN_FILE_AUTHORITY",
                format!("cannot open protected file {}: {err}", path.display()),
            )
        })?;
    let before = file.metadata()?;
    let named = fs::symlink_metadata(path)?;
    if !before.is_file()
        || before.len() > limit
        || before.uid() != 0
        || before.gid() != 0
        || (before.mode() & 0o022) != 0
        || (private_file && (before.nlink() != 1 || (before.mode() & 0o777) != 0o600))
        || !same_stat_identity(&before, &named)
    {
        return Err(LifecycleError::prerequisite(
            "KERNEL_PLAN_FILE_AUTHORITY",
            format!("protected file {} failed authority checks", path.display()),
        ));
    }

    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > limit {
            return Err(kernel_err(
                "INPUT_SIZE",
                "protected file exceeded digest size bound",
            ));
        }
        hasher.update(&buf[..n]);
    }
    if !same_stat_identity(&before, &file.metadata()?)
        || !same_stat_identity(&before, &fs::symlink_metadata(path)?)
    {
        return Err(kernel_err(
            "FILE_CHANGED",
            "protected file changed during digest",
        ));
    }
    Ok((total, hex::encode(hasher.finalize())))
}

fn dpkg_package_state(name: &str) -> Result<Option<(String, String, String, String)>> {
    let out = run_clean_command(
        "/usr/bin/dpkg-query",
        &[
            "-W",
            "-f=${db:Status-Abbrev}\t${Package}\t${Version}\t${Architecture}\t${Multi-Arch}\n",
            "--",
            name,
        ],
    );
    if !out.ok
        && out.code == 1
        && out.stdout.is_empty()
        && out.stderr == format!("dpkg-query: no packages found matching {name}\n")
    {
        return Ok(None);
    }
    if !out.ok || !out.stderr.is_empty() {
        return Err(kernel_err(
            "NATIVE_INSPECTION",
            "dpkg-query inspection failed",
        ));
    }
    let trimmed = out.stdout.trim_end_matches('\n');
    let fields: Vec<&str> = trimmed.split('\t').collect();
    if fields.len() != 5 || fields[1] != name || fields.iter().any(|v| v.contains('\n')) {
        return Err(kernel_err("AMBIGUOUS_STATE", "ambiguous dpkg-query output"));
    }
    if fields[0] == "un " && fields[2].is_empty() {
        return Ok(None);
    }
    Ok(Some((
        fields[0].to_string(),
        fields[1].to_string(),
        fields[2].to_string(),
        fields[3].to_string(),
    )))
}

type DpkgMultiArchState = (String, String, String, String, String);

fn dpkg_package_multi_arch(name: &str) -> Result<Option<DpkgMultiArchState>> {
    let out = run_clean_command(
        "/usr/bin/dpkg-query",
        &[
            "-W",
            "-f=${db:Status-Abbrev}\t${Package}\t${Version}\t${Architecture}\t${Multi-Arch}\n",
            "--",
            name,
        ],
    );
    if !out.ok
        && out.code == 1
        && out.stdout.is_empty()
        && out.stderr == format!("dpkg-query: no packages found matching {name}\n")
    {
        return Ok(None);
    }
    if !out.ok || !out.stderr.is_empty() {
        return Err(kernel_err(
            "NATIVE_INSPECTION",
            "dpkg-query inspection failed",
        ));
    }
    let trimmed = out.stdout.trim_end_matches('\n');
    let fields: Vec<&str> = trimmed.split('\t').collect();
    if fields.len() != 5 || fields[1] != name || fields.iter().any(|v| v.contains('\n')) {
        return Err(kernel_err("AMBIGUOUS_STATE", "ambiguous dpkg-query output"));
    }
    if fields[0] == "un " && fields[2].is_empty() {
        return Ok(None);
    }
    let ma = match fields[4] {
        "" | "no" => "none",
        other @ ("same" | "foreign" | "allowed") => other,
        _ => return Err(kernel_err("MULTIARCH", "unsupported Multi-Arch value")),
    };
    Ok(Some((
        fields[0].to_string(),
        fields[1].to_string(),
        fields[2].to_string(),
        fields[3].to_string(),
        ma.to_string(),
    )))
}

fn require_no_deferred_triggers() -> Result<()> {
    let dir = Path::new("/var/lib/dpkg/triggers");
    let _pins = verify_trusted_dir(dir)?;
    let unincorp = dir.join("Unincorp");
    match read_protected_text(&unincorp, 1024, false) {
        Ok(text) if text.is_empty() => Ok(()),
        Ok(_) => Err(kernel_err("TRIGGER_BACKLOG", "pending dpkg triggers exist")),
        Err(LifecycleError::Prerequisite { code, .. }) if code == "KERNEL_PLAN_FILE_AUTHORITY" => {
            if fs::symlink_metadata(&unincorp).is_err_and(|e| e.kind() == ErrorKind::NotFound) {
                Ok(())
            } else {
                Err(kernel_err(
                    "TRIGGER_BACKLOG",
                    "unreadable dpkg trigger backlog",
                ))
            }
        }
        Err(err) => Err(err),
    }
}

fn require_apt_frontend_lock() -> Result<()> {
    if std::env::var("APT_HOOK_INFO_FD").as_deref() != Ok("0") {
        return Err(kernel_err("HOOK_FD", "APT_HOOK_INFO_FD=0 is required"));
    }
    let key = fs::symlink_metadata("/var/lib/dpkg/lock-frontend")?;
    if !key.is_file() || key.uid() != 0 || key.gid() != 0 || (key.mode() & 0o002) != 0 {
        return Err(kernel_err(
            "LOCK_FILE",
            "dpkg lock-frontend metadata invalid",
        ));
    }
    let locks_raw = fs::read_to_string("/proc/locks")?;
    let lock_lines: Vec<&str> = locks_raw.lines().collect();

    let mut pid = unsafe { libc::getppid() } as u32;
    for _ in 0..8 {
        if pid <= 1 {
            break;
        }
        let exe_path = format!("/proc/{pid}/exe");
        if let Ok(target) = fs::read_link(&exe_path)
            && target == Path::new("/usr/bin/apt-get")
            && apt_owns_frontend_lock(&lock_lines, key.dev(), key.ino(), pid)
        {
            return Ok(());
        }
        let status_raw = fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        let next_pid = status_raw
            .lines()
            .find_map(|l| l.strip_prefix("PPid:"))
            .and_then(|v| v.trim().parse::<u32>().ok());
        match next_pid {
            Some(p) => pid = p,
            None => break,
        }
    }

    Err(kernel_err(
        "NO_APT_FRONTEND_LOCK",
        "APT frontend lock is not held by a parent apt-get process",
    ))
}

fn observe_kernel_plan(
    dir: &str,
    target: &str,
    version: &str,
    image_sha256: &str,
    mode: KernelPlanMode,
) -> Result<KernelPlanReport> {
    let release = parse_target_release(target)
        .ok_or_else(|| kernel_err("ARGUMENT", "invalid target kernel module package"))?;
    if !is_valid_snapshot_dir(dir) || !is_debian_version(version) || !is_lower_hex_64(image_sha256)
    {
        return Err(kernel_err("ARGUMENT", "invalid kernel plan arguments"));
    }

    let status_path = Path::new("/var/lib/dpkg/status");
    let status = read_protected_text(status_path, MAX_STATUS_BYTES, false)?;
    let status_sha256 = sha256_bytes(status.as_bytes());
    require_no_deferred_triggers()?;

    let image = format!("linux-image-{release}");
    let boot = format!("/boot/vmlinuz-{release}");
    let image_state = dpkg_package_state(&image)?;
    let owns_boot = run_clean_command("/usr/bin/dpkg-query", &["-S", "--", &boot]);
    let (_, boot_sha) = read_protected_digest(Path::new(&boot), 256 * 1024 * 1024, false)?;
    match image_state {
        Some((st, _, ver, arch))
            if st == "ii "
                && ver == version
                && arch == "amd64"
                && owns_boot.ok
                && owns_boot.stderr.is_empty()
                && owns_boot.stdout == format!("{image}: {boot}\n")
                && boot_sha == image_sha256 => {}
        _ => return Err(kernel_err("BOOT_IMAGE", "installed boot image mismatch")),
    }

    let dir_path = Path::new(dir);
    let table = read_protected_text(&dir_path.join("package-set.tsv"), 16_384, true)?;
    if !table.ends_with('\n') || table.contains('\r') {
        return Err(kernel_err("ARCHIVE_SET", "package-set.tsv format invalid"));
    }
    let entries: Vec<&str> = table[..table.len() - 1].split('\n').collect();
    if entries.is_empty() || entries.len() > MAX_KERNEL_PACKAGES {
        return Err(kernel_err(
            "PACKAGE_COUNT",
            "package-set.tsv entry count invalid",
        ));
    }

    let mut total_bytes: u64 = 0;
    let mut rows = Vec::with_capacity(entries.len());

    for (idx, line) in entries.iter().enumerate() {
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 5 {
            return Err(kernel_err(
                "ARCHIVE_SET",
                "package-set.tsv column count invalid",
            ));
        }
        let (name, v, arch, sha, size_str) =
            (fields[0], fields[1], fields[2], fields[3], fields[4]);
        let size: u64 = size_str
            .parse()
            .map_err(|_| kernel_err("ARCHIVE_SET", "invalid package byte size"))?;
        if !is_debian_pkg_name(name)
            || !is_debian_version(v)
            || !matches!(arch, "amd64" | "all")
            || !is_lower_hex_64(sha)
            || size == 0
            || size > MAX_KERNEL_PACKAGE_BYTES
            || (idx == 0 && (name != target || v != version || arch != "amd64"))
        {
            return Err(kernel_err("ARCHIVE_SET", "invalid package-set.tsv row"));
        }
        total_bytes = total_bytes.saturating_add(size);
        if total_bytes > MAX_KERNEL_SET_BYTES {
            return Err(kernel_err(
                "ARCHIVE_SET_SIZE",
                "total kernel closure exceeds size limit",
            ));
        }

        let file_path = if idx == 0 {
            dir_path.join("authenticated.deb")
        } else {
            dir_path.join(format!("dependency-{name}.deb"))
        };
        let (measured_bytes, measured_sha) = read_protected_digest(&file_path, size, true)?;
        if measured_bytes != size || measured_sha != sha {
            return Err(kernel_err(
                "ARCHIVE_DIGEST",
                "sealed archive digest or size mismatch",
            ));
        }

        let file_str = file_path.to_string_lossy().into_owned();
        let deb_out = run_clean_command(
            "/usr/bin/dpkg-deb",
            &[
                "--show",
                "--showformat=${Package}\\t${Version}\\t${Architecture}\\t${Multi-Arch}\\t${Depends}\\t${Pre-Depends}",
                "--",
                &file_str,
            ],
        );
        if !deb_out.ok || !deb_out.stderr.is_empty() {
            return Err(kernel_err(
                "NATIVE_INSPECTION",
                "dpkg-deb inspection failed",
            ));
        }
        let ctrl: Vec<&str> = deb_out.stdout.split('\t').collect();
        if ctrl.len() != 6 || ctrl[0] != name || ctrl[1] != v || ctrl[2] != arch {
            return Err(kernel_err(
                "ARCHIVE_CONTROL",
                "deb control metadata disagrees with package-set",
            ));
        }
        let multi_arch = match ctrl[3] {
            "" | "no" => "none",
            other @ ("same" | "foreign" | "allowed") => other,
            _ => return Err(kernel_err("MULTIARCH", "unsupported deb Multi-Arch")),
        };

        let old = dpkg_package_multi_arch(name)?;
        if let Some((ref st, _, ref old_ver, ref old_arch, _)) = old
            && !(idx == 0
                && mode == KernelPlanMode::Resume
                && st == "iU "
                && old_ver == v
                && old_arch == arch)
        {
            return Err(kernel_err(
                "PACKAGE_PRESTATE",
                "unexpected pre-existing package state",
            ));
        }

        rows.push(KernelPackageRow {
            name: name.to_string(),
            version: v.to_string(),
            arch: arch.to_string(),
            sha256: sha.to_string(),
            bytes: size,
            file: file_str,
            depends: ctrl[4].to_string(),
            pre_depends: ctrl[5].to_string(),
            multi_arch: multi_arch.to_string(),
            previous: old.as_ref().map(|o| o.2.clone()),
            previous_multi_arch: old.map(|o| o.4),
        });
    }

    let constraints = validate_kernel_closure(&rows)?;
    for (dep_ver, op, wanted) in constraints {
        let cmp = run_clean_command(
            "/usr/bin/dpkg",
            &["--compare-versions", &dep_ver, &op, &wanted],
        );
        if !cmp.ok || !cmp.stderr.is_empty() {
            return Err(kernel_err(
                "NATIVE_INSPECTION",
                "dpkg version constraint comparison failed",
            ));
        }
    }

    if rows.len() > 1 {
        let prov = run_clean_command(
            "/usr/bin/dpkg-query",
            &["-W", "-f=${db:Status-Abbrev}\\t${Provides}\\n"],
        );
        if !prov.ok || !prov.stderr.is_empty() {
            return Err(kernel_err(
                "NATIVE_INSPECTION",
                "dpkg-query Provides check failed",
            ));
        }
        validate_kernel_providers(&rows, &prov.stdout)?;
    }

    if rows[0].previous.is_some() {
        configured_kernel_pre_depends(
            &rows[0].pre_depends,
            |pkg| dpkg_package_state(pkg).ok().flatten(),
            |v, op, wanted| {
                let cmp =
                    run_clean_command("/usr/bin/dpkg", &["--compare-versions", v, op, wanted]);
                cmp.ok && cmp.stderr.is_empty()
            },
        )?;
    }

    let audit_out = run_clean_command("/usr/bin/dpkg", &["--audit"]);
    if !audit_out.ok || !audit_out.stderr.is_empty() {
        return Err(kernel_err("NATIVE_INSPECTION", "dpkg --audit failed"));
    }
    validate_kernel_audit(&audit_out.stdout, &rows[0], mode)?;

    let simulation =
        read_protected_text(&dir_path.join("simulation.txt"), MAX_SIMULATION_BYTES, true)?;
    validate_kernel_simulation(&simulation, &rows)?;

    let other_status_sha256 =
        other_kernel_status_sha256(&status, target, rows[0].previous.is_some())?;
    let (_, after_status_sha) = read_protected_digest(status_path, MAX_STATUS_BYTES as u64, false)?;
    if after_status_sha != status_sha256 {
        return Err(kernel_err(
            "STATE_CHANGED",
            "dpkg status changed during kernel plan observation",
        ));
    }
    require_no_deferred_triggers()?;

    Ok(KernelPlanReport {
        schema_version: 1,
        mode,
        target: target.to_string(),
        version: version.to_string(),
        image_sha256: image_sha256.to_string(),
        status_sha256,
        other_status_sha256,
        simulation_sha256: sha256_bytes(simulation.as_bytes()),
        rows,
    })
}

fn write_exclusive_receipt(path: &Path, data: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .mode(0o600)
        .open(path)
        .map_err(|err| {
            LifecycleError::prerequisite(
                "KERNEL_PLAN_RECEIPT_EXISTS",
                format!(
                    "failed to create exclusive receipt {}: {err}",
                    path.display()
                ),
            )
        })?;
    file.write_all(data).map_err(|err| {
        LifecycleError::prerequisite(
            "KERNEL_PLAN_RECEIPT_SHORT_WRITE",
            format!("failed writing receipt {}: {err}", path.display()),
        )
    })?;
    file.sync_all()?;
    Ok(())
}

fn check_hook_archives(
    dir: &str,
    actions: &[HookArchive],
    rows: &[KernelPackageRow],
) -> Result<()> {
    let expected_archives_dir = format!("{dir}/archives");
    for item in actions {
        let row = rows
            .iter()
            .find(|r| r.name == item.name)
            .ok_or_else(|| kernel_err("HOOK_ARCHIVE_LOCATION", "hook archive unknown package"))?;
        let parent = Path::new(&item.path)
            .parent()
            .and_then(|p| p.to_str())
            .unwrap_or("");
        if item.path != row.file && parent != expected_archives_dir {
            return Err(kernel_err(
                "HOOK_ARCHIVE_LOCATION",
                "hook archive resides outside snapshot boundary",
            ));
        }
        let (bytes, sha) = read_protected_digest(Path::new(&item.path), row.bytes, false)?;
        if bytes != row.bytes || sha != row.sha256 {
            return Err(kernel_err(
                "HOOK_ARCHIVE_DIGEST",
                "hook archive digest or byte size mismatch",
            ));
        }
    }
    Ok(())
}

fn run_plan_command(apply: bool, args: &[String]) -> Result<serde_json::Value> {
    if args.len() != 5 {
        return Err(LifecycleError::usage(
            "KERNEL_PLAN_ARGUMENT",
            "expected <snapshotDir> <targetPackage> <version> <imageSha256> <fresh|resume>",
        ));
    }
    let dir = &args[0];
    let target = &args[1];
    let version = &args[2];
    let image_sha256 = &args[3];
    let mode = match args[4].as_str() {
        "fresh" => KernelPlanMode::Fresh,
        "resume" => KernelPlanMode::Resume,
        _ => {
            return Err(kernel_err(
                "ARGUMENT",
                "kernel plan mode must be fresh or resume",
            ));
        }
    };

    if apply {
        require_apt_frontend_lock()?;
    }

    let expected = observe_kernel_plan(dir, target, version, image_sha256, mode)?;
    let mut encoded = serde_json::to_string(&expected)?;
    encoded.push('\n');

    let record_path = Path::new(dir).join("admitted-plan.json");
    if !apply {
        write_exclusive_receipt(&record_path, encoded.as_bytes())?;
        return Ok(serde_json::json!({
            "status": "kernel-package-plan-checked",
            "mode": "plan",
            "target": target,
            "version": version,
        }));
    }

    let recorded = read_protected_text(&record_path, 131_072, true)?;
    if recorded != encoded {
        return Err(kernel_err(
            "PRESTATE_CHANGED",
            "admitted kernel plan changed before apply",
        ));
    }

    let mut hook_buf = String::new();
    std::io::stdin()
        .take((MAX_HOOK_BYTES + 1) as u64)
        .read_to_string(&mut hook_buf)?;
    let actions = validate_kernel_hook(&hook_buf, &expected.rows)?;
    check_hook_archives(dir, &actions, &expected.rows)?;
    require_apt_frontend_lock()?;

    let admitted_plan_sha256 = sha256_bytes(encoded.as_bytes());
    let hook_sha256 = sha256_bytes(hook_buf.as_bytes());
    let mut reunpack_json = serde_json::Value::Null;

    if expected.rows[0].previous.is_some() {
        let row0 = &expected.rows[0];
        let expected_deb = format!("{dir}/authenticated.deb");
        if expected.mode != KernelPlanMode::Resume
            || row0.previous.as_deref() != Some(row0.version.as_str())
            || row0.file != expected_deb
        {
            return Err(kernel_err(
                "UNPACK_TARGET",
                "invalid resume re-unpack target",
            ));
        }
        let (_, current_status_sha) = read_protected_digest(
            Path::new("/var/lib/dpkg/status"),
            MAX_STATUS_BYTES as u64,
            false,
        )?;
        if current_status_sha != expected.status_sha256 {
            return Err(kernel_err(
                "UNPACK_PRESTATE",
                "dpkg status changed before re-unpack",
            ));
        }

        let intent = serde_json::json!({
            "schemaVersion": 1,
            "target": row0.name,
            "version": row0.version,
            "architecture": row0.arch,
            "archiveSha256": row0.sha256,
            "planSha256": admitted_plan_sha256,
            "hookSha256": hook_sha256,
            "statusSha256": expected.status_sha256,
            "otherStatus": expected.other_status_sha256,
            "argv": ["--no-triggers", "--unpack", "--", row0.file],
        });
        let mut intent_raw = serde_json::to_string(&intent)?;
        intent_raw.push('\n');
        write_exclusive_receipt(
            &Path::new(dir).join("target-reunpack-intent.json"),
            intent_raw.as_bytes(),
        )?;
        crate::trust::fsync_dir(Path::new(dir))?;
        require_apt_frontend_lock()?;

        let started_at = now_iso_utc_compact();
        let dpkg_out = Command::new("/usr/bin/dpkg")
            .args(["--no-triggers", "--unpack", "--", &row0.file])
            .env_clear()
            .env("PATH", TRUSTED_CMD_PATH)
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .env("HOME", "/root")
            .env("DEBIAN_FRONTEND", "noninteractive")
            .env("DPKG_FRONTEND_LOCKED", "1")
            .env("NEEDRESTART_MODE", "l")
            .output();
        let finished_at = now_iso_utc_compact();

        let (ok, exit_code) = match &dpkg_out {
            Ok(out) => (out.status.success(), out.status.code()),
            Err(_) => (false, None),
        };
        let terminal = serde_json::json!({
            "schemaVersion": 1,
            "intentSha256": sha256_bytes(intent_raw.as_bytes()),
            "startedAt": started_at,
            "finishedAt": finished_at,
            "exitCode": exit_code,
            "spawnError": dpkg_out.is_err(),
        });
        let mut term_raw = serde_json::to_string(&terminal)?;
        term_raw.push('\n');
        write_exclusive_receipt(
            &Path::new(dir).join("target-reunpack-result.json"),
            term_raw.as_bytes(),
        )?;
        crate::trust::fsync_dir(Path::new(dir))?;
        if !ok {
            return Err(kernel_err(
                "UNPACK_UNCONFIRMED",
                "authenticated dpkg re-unpack failed",
            ));
        }

        require_apt_frontend_lock()?;
        let mut after = observe_kernel_plan(dir, target, version, image_sha256, mode)?;
        after.status_sha256 = expected.status_sha256.clone();
        if after != expected {
            return Err(kernel_err(
                "UNPACK_STATE_CHANGED",
                "package state changed unexpectedly after re-unpack",
            ));
        }
        reunpack_json = serde_json::json!({
            "resultSha256": sha256_bytes(term_raw.as_bytes()),
            "statusSha256": expected.status_sha256,
        });
        check_hook_archives(dir, &actions, &expected.rows)?;
    }

    require_apt_frontend_lock()?;
    let apply_receipt = serde_json::json!({
        "schemaVersion": 1,
        "admittedPlanSha256": admitted_plan_sha256,
        "archives": actions.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
        "reunpack": reunpack_json,
    });
    let mut apply_raw = serde_json::to_string(&apply_receipt)?;
    apply_raw.push('\n');
    write_exclusive_receipt(
        &Path::new(dir).join("apply-plan.json"),
        apply_raw.as_bytes(),
    )?;
    crate::trust::fsync_dir(Path::new(dir))?;

    Ok(serde_json::json!({
        "status": "kernel-package-plan-checked",
        "mode": "apply-plan",
        "target": target,
        "version": version,
    }))
}

fn validate_verify_deb_paths(source: &str, destination: &str) -> Result<()> {
    let src_path = Path::new(source);
    let dst_path = Path::new(destination);
    let Some(src_dir) = src_path.parent() else {
        return Err(LifecycleError::usage(
            "KERNEL_PACKAGE_COPY_LOCATION_INVALID",
            "invalid source path",
        ));
    };
    let Some(root) = src_dir.parent() else {
        return Err(LifecycleError::usage(
            "KERNEL_PACKAGE_COPY_LOCATION_INVALID",
            "invalid snapshot root",
        ));
    };
    let root_str = root.to_str().unwrap_or("");
    if !is_valid_snapshot_dir(root_str)
        || src_dir != root.join("download")
        || dst_path.parent() != Some(root)
    {
        return Err(LifecycleError::usage(
            "KERNEL_PACKAGE_COPY_LOCATION_INVALID",
            "source/destination paths must stay inside an authenticated snapshot directory",
        ));
    }
    let src_name = src_path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let dst_name = dst_path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if !src_name.ends_with(".deb")
        || src_name.len() <= 4
        || !src_name.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'%' | b'~' | b':' | b'-')
        })
    {
        return Err(LifecycleError::usage(
            "KERNEL_PACKAGE_COPY_LOCATION_INVALID",
            "invalid source .deb filename",
        ));
    }
    let valid_dst = dst_name == "authenticated.deb"
        || dst_name
            .strip_prefix("dependency-")
            .and_then(|s| s.strip_suffix(".deb"))
            .is_some_and(is_debian_pkg_name);
    if !valid_dst {
        return Err(LifecycleError::usage(
            "KERNEL_PACKAGE_COPY_LOCATION_INVALID",
            "invalid sealed destination .deb filename",
        ));
    }
    let _pins = verify_trusted_dir(root)?;
    if fs::canonicalize(src_dir)? != src_dir {
        return Err(LifecycleError::prerequisite(
            "KERNEL_PACKAGE_COPY_LOCATION_INVALID",
            "download directory must not contain symlinks",
        ));
    }
    Ok(())
}

/// CLI entrypoint for `xpanel-ctl kernel-package <verify-deb|plan|apply-plan|--check|--plan>`.
pub fn run_kernel_package(args: &[String]) -> Result<serde_json::Value> {
    let filtered: Vec<String> = args
        .iter()
        .filter(|a| a.as_str() != "--json")
        .cloned()
        .collect();

    if filtered.is_empty()
        || matches!(filtered[0].as_str(), "--check" | "check")
        || (matches!(filtered[0].as_str(), "--plan" | "plan") && filtered.len() == 1)
    {
        if filtered.len() > 1 {
            return Err(LifecycleError::usage(
                "KERNEL_PACKAGE_USAGE_INVALID",
                "unexpected arguments for kernel-package check",
            ));
        }
        let status = check_kernel_quota_modules()?;
        return Ok(serde_json::json!({
            "status": if status.ok { "ok" } else { "attention" },
            "mode": if filtered.first().map(String::as_str) == Some("--plan") || filtered.first().map(String::as_str) == Some("plan") { "plan" } else { "check" },
            "modules": status,
        }));
    }

    match filtered[0].as_str() {
        "--plan" | "plan" => {
            require_linux_root_ids("KERNEL_PACKAGE_COPY_ROOT_REQUIRED")?;
            run_plan_command(false, &filtered[1..])
        }
        "--apply-plan" | "apply-plan" => {
            require_linux_root_ids("KERNEL_PACKAGE_COPY_ROOT_REQUIRED")?;
            run_plan_command(true, &filtered[1..])
        }
        "verify-deb" => {
            require_linux_root_ids("KERNEL_PACKAGE_COPY_ROOT_REQUIRED")?;
            if filtered.len() != 5 {
                return Err(LifecycleError::usage(
                    "KERNEL_PACKAGE_COPY_INPUT_INVALID",
                    "verify-deb requires <source> <destination> <sha256> <bytes>",
                ));
            }
            let bytes: u64 = filtered[4].parse().map_err(|_| {
                LifecycleError::usage(
                    "KERNEL_PACKAGE_COPY_INPUT_INVALID",
                    "kernel package byte length must be a positive integer",
                )
            })?;
            validate_verify_deb_paths(&filtered[1], &filtered[2])?;
            let report = copy_verified_kernel_package(
                Path::new(&filtered[1]),
                Path::new(&filtered[2]),
                &filtered[3],
                bytes,
            )?;
            Ok(serde_json::json!({
                "status": "kernel-package-sealed",
                "sha256": report.sha256,
                "bytes": report.bytes,
            }))
        }
        _ if filtered.len() == 4 => {
            require_linux_root_ids("KERNEL_PACKAGE_COPY_ROOT_REQUIRED")?;
            let bytes: u64 = filtered[3].parse().map_err(|_| {
                LifecycleError::usage(
                    "KERNEL_PACKAGE_COPY_INPUT_INVALID",
                    "kernel package byte length must be a positive integer",
                )
            })?;
            validate_verify_deb_paths(&filtered[0], &filtered[1])?;
            let report = copy_verified_kernel_package(
                Path::new(&filtered[0]),
                Path::new(&filtered[1]),
                &filtered[2],
                bytes,
            )?;
            Ok(serde_json::json!({
                "status": "kernel-package-sealed",
                "sha256": report.sha256,
                "bytes": report.bytes,
            }))
        }
        _ => Err(LifecycleError::usage(
            "KERNEL_PACKAGE_USAGE_INVALID",
            "usage: kernel-package [--check|--plan|--json] | plan <dir> <pkg> <ver> <imageSha256> <fresh|resume> | apply-plan ... | verify-deb <src> <dst> <sha256> <bytes>",
        )),
    }
}

/// Validates a canonical absolute filesystem mount/target path (no traversal, `<= 1024` bytes).
pub fn validate_quota_filesystem(value: &str) -> Result<String> {
    let bytes = value.as_bytes();
    if bytes.is_empty()
        || bytes.len() > MAX_QUOTA_PATH_BYTES
        || !value.starts_with('/')
        || (value != "/" && value.ends_with('/'))
        || value.contains("//")
        || value.split('/').any(|part| part == "." || part == "..")
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'.' | b'+' | b'-'))
    {
        return Err(LifecycleError::usage(
            "QUOTA_FILESYSTEM_INVALID",
            "quota filesystem must be a canonical absolute mount path",
        ));
    }
    Ok(value.to_string())
}

/// Parses one exact `quotaon --print-state --verbose` line.
pub fn parse_user_quota_state(
    stdout: &str,
    filesystem: &str,
    source: &str,
    filesystem_type: &str,
) -> QuotaEnforcementStatus {
    let lines: Vec<&str> = stdout
        .trim()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() != 1 {
        return QuotaEnforcementStatus::Unavailable;
    }
    let line = lines[0];
    if line == format!("user quota on {filesystem} ({source}) is on (enforced)") {
        return QuotaEnforcementStatus::Enabled;
    }
    if filesystem_type != "xfs" && line == format!("user quota on {filesystem} ({source}) is on") {
        return QuotaEnforcementStatus::Enabled;
    }
    if line == format!("user quota on {filesystem} ({source}) is on (accounting)")
        || line == format!("user quota on {filesystem} ({source}) is off")
    {
        return QuotaEnforcementStatus::Disabled;
    }
    QuotaEnforcementStatus::Unavailable
}

fn split_fstab_entry(line: &str) -> Option<(&str, &str, &str)> {
    // Capture prefix up to options, options field, and trailing fields/whitespace.
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let mut idx = 0usize;
    let bytes = line.as_bytes();
    for field_idx in 0..3 {
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        let start = idx;
        while idx < bytes.len() && !bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx == start {
            return None;
        }
        let _ = field_idx;
    }
    while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    let opt_start = idx;
    while idx < bytes.len() && !bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    if idx == opt_start {
        return None;
    }
    Some((&line[..opt_start], &line[opt_start..idx], &line[idx..]))
}

/// Inspects `/etc/fstab` for user and group quota options on `mountpoint`.
pub fn observe_fstab_quota(fstab: &str, mountpoint: &str) -> Result<FstabQuotaObservation> {
    let mut matching_indices = Vec::new();
    let lines: Vec<&str> = fstab.split('\n').collect();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = trimmed.split_whitespace().collect();
        if fields.len() >= 4 && fields[1] == mountpoint {
            matching_indices.push(idx);
        }
    }
    if matching_indices.len() != 1 {
        return Err(LifecycleError::prerequisite(
            "QUOTA_FSTAB_ENTRY_INVALID",
            format!(
                "quota setup requires exactly one /etc/fstab entry for '{mountpoint}' (found {})",
                matching_indices.len()
            ),
        ));
    }

    let line = lines[matching_indices[0]];
    let (_, options_str, _) = split_fstab_entry(line).ok_or_else(|| {
        LifecycleError::prerequisite(
            "QUOTA_FSTAB_ENTRY_INVALID",
            "unable to parse /etc/fstab options field",
        )
    })?;
    let options: Vec<String> = options_str.split(',').map(ToString::to_string).collect();
    let user_configured = options
        .iter()
        .any(|o| o == "usrquota" || o == "quota" || o.starts_with("usrjquota="));
    let group_configured = options
        .iter()
        .any(|o| o == "grpquota" || o.starts_with("grpjquota="));

    Ok(FstabQuotaObservation {
        mountpoint: mountpoint.to_string(),
        user_configured,
        group_configured,
        options,
    })
}

/// Adds journaled user quota (`usrjquota=aquota.user,jqfmt=vfsv1`) to `mountpoint`'s `/etc/fstab` line.
/// Returns `Ok(None)` when user quota is already configured.
pub fn fstab_with_user_quota(fstab: &str, mountpoint: &str) -> Result<Option<String>> {
    fstab_with_quota(fstab, mountpoint, false)
}

/// Adds journaled user quota (and optionally `grpjquota=aquota.group`) to `mountpoint`'s `/etc/fstab` line.
/// Returns `Ok(None)` when the requested quota options are already present.
pub fn fstab_with_quota(
    fstab: &str,
    mountpoint: &str,
    include_group: bool,
) -> Result<Option<String>> {
    let obs = observe_fstab_quota(fstab, mountpoint)?;
    let needs_user = !obs.user_configured;
    let needs_group = include_group && !obs.group_configured;
    if !needs_user && !needs_group {
        return Ok(None);
    }

    let mut lines: Vec<String> = fstab.split('\n').map(ToString::to_string).collect();
    let target_idx = lines
        .iter()
        .enumerate()
        .find_map(|(idx, line)| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                return None;
            }
            let fields: Vec<&str> = trimmed.split_whitespace().collect();
            (fields.len() >= 4 && fields[1] == mountpoint).then_some(idx)
        })
        .ok_or_else(|| {
            LifecycleError::prerequisite(
                "QUOTA_FSTAB_ENTRY_INVALID",
                format!("missing /etc/fstab entry for '{mountpoint}'"),
            )
        })?;

    let original_line = lines[target_idx].clone();
    let (head, options_str, tail) = split_fstab_entry(&original_line).ok_or_else(|| {
        LifecycleError::prerequisite(
            "QUOTA_FSTAB_ENTRY_INVALID",
            "unable to parse /etc/fstab options field",
        )
    })?;
    let mut next_opts: Vec<String> = options_str.split(',').map(ToString::to_string).collect();
    if needs_user {
        next_opts.push("usrjquota=aquota.user".to_string());
    }
    if needs_group {
        next_opts.push("grpjquota=aquota.group".to_string());
    }
    if !next_opts.iter().any(|o| o.starts_with("jqfmt=")) {
        next_opts.push("jqfmt=vfsv1".to_string());
    }
    lines[target_idx] = format!("{head}{}{tail}", next_opts.join(","));
    Ok(Some(lines.join("\n")))
}

fn findmnt_field(field: &str, target: &str) -> Result<String> {
    let findmnt = resolve_command_path(&["/usr/bin/findmnt", "/bin/findmnt"]);
    let out = run_clean_command(
        findmnt,
        &[
            "--noheadings",
            "--raw",
            "--output",
            field,
            "--target",
            target,
        ],
    );
    let trimmed = out.stdout.trim();
    if !out.ok || trimmed.is_empty() || trimmed.contains('\n') || trimmed.contains('\r') {
        return Err(LifecycleError::prerequisite(
            "QUOTA_MOUNT_OBSERVATION_FAILED",
            format!("unable to observe mount field {field} for {target}"),
        ));
    }
    Ok(trimmed.to_string())
}

/// quota-tools 4.09 walks every mount with quota options and cannot stat a pseudo-filesystem's device:
/// Ubuntu 26.04 mounts /tmp as tmpfs with usrquota, so each call warns once per such mount. Those lines
/// name a device that is not a path, never the block device asked about; any other line stays unconfirmed.
fn quota_stderr_is_clean(stderr: &str) -> bool {
    stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .all(|line| {
            line.strip_prefix("quotaon: Cannot stat() mounted device ")
                .and_then(|rest| rest.strip_suffix(": No such file or directory"))
                .is_some_and(|device| {
                    !device.is_empty()
                        && !device.starts_with('/')
                        && !device.contains(char::is_whitespace)
                })
        })
}

fn observe_user_quota(filesystem: &str) -> Result<UserQuotaObservation> {
    let fs_path = validate_quota_filesystem(filesystem)?;
    let target = findmnt_field("TARGET", &fs_path)?;
    let source = findmnt_field("SOURCE", &fs_path)?;
    let fstype = findmnt_field("FSTYPE", &fs_path)?;

    if target != fs_path {
        return Ok(UserQuotaObservation {
            filesystem: fs_path,
            source: Some(source),
            filesystem_type: Some(fstype),
            status: QuotaEnforcementStatus::Unavailable,
            reason: Some("exact_mount_required".to_string()),
        });
    }
    if !matches!(fstype.as_str(), "ext4" | "xfs") {
        return Ok(UserQuotaObservation {
            filesystem: fs_path,
            source: Some(source),
            filesystem_type: Some(fstype),
            status: QuotaEnforcementStatus::Unavailable,
            reason: Some("filesystem_not_supported".to_string()),
        });
    }

    let quotaon = resolve_command_path(&["/usr/sbin/quotaon", "/sbin/quotaon"]);
    let res = run_clean_command(quotaon, &["--print-state", "--verbose", "--user", &fs_path]);
    let parsed = parse_user_quota_state(&res.stdout, &fs_path, &source, &fstype);
    let expected_code = if res.stdout.trim().ends_with(" is off") {
        0
    } else {
        1
    };
    let status = if parsed != QuotaEnforcementStatus::Unavailable
        && res.code == expected_code
        && quota_stderr_is_clean(&res.stderr)
    {
        parsed
    } else {
        QuotaEnforcementStatus::Unavailable
    };
    Ok(UserQuotaObservation {
        filesystem: fs_path,
        source: Some(source),
        filesystem_type: Some(fstype),
        status,
        reason: (status == QuotaEnforcementStatus::Unavailable)
            .then(|| "quota_state_unconfirmed".to_string()),
    })
}

fn now_iso_utc_compact() -> String {
    let now = OffsetDateTime::now_utc();
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuotaRunMode {
    Plan,
    Check,
    Apply,
}

/// CLI entrypoint for `xpanel-ctl quota-setup [--plan|--apply --yes|--check|--json] [--group] [<path>]`.
pub fn run_quota_setup(args: &[String]) -> Result<serde_json::Value> {
    let mut mode: Option<QuotaRunMode> = None;
    let mut confirmed_yes = false;
    let mut include_group = false;
    let mut target_path: Option<String> = None;

    for arg in args {
        match arg.as_str() {
            "--json" => {}
            "--yes" => confirmed_yes = true,
            "--group" | "--grpquota" => include_group = true,
            "--plan" => {
                if mode.is_some() {
                    return Err(LifecycleError::usage(
                        "QUOTA_USAGE_INVALID",
                        "select at most one mode (--plan, --check, --apply)",
                    ));
                }
                mode = Some(QuotaRunMode::Plan);
            }
            "--check" => {
                if mode.is_some() {
                    return Err(LifecycleError::usage(
                        "QUOTA_USAGE_INVALID",
                        "select at most one mode (--plan, --check, --apply)",
                    ));
                }
                mode = Some(QuotaRunMode::Check);
            }
            "--apply" => {
                if mode.is_some() {
                    return Err(LifecycleError::usage(
                        "QUOTA_USAGE_INVALID",
                        "select at most one mode (--plan, --check, --apply)",
                    ));
                }
                mode = Some(QuotaRunMode::Apply);
            }
            flag if flag.starts_with('-') => {
                return Err(LifecycleError::usage(
                    "QUOTA_USAGE_INVALID",
                    format!("unknown quota-setup flag '{flag}'"),
                ));
            }
            path => {
                if target_path.is_some() {
                    return Err(LifecycleError::usage(
                        "QUOTA_USAGE_INVALID",
                        "at most one filesystem path argument may be provided",
                    ));
                }
                target_path = Some(validate_quota_filesystem(path)?);
            }
        }
    }

    let effective_mode = mode.unwrap_or(QuotaRunMode::Plan);
    if effective_mode == QuotaRunMode::Apply && !confirmed_yes {
        return Err(LifecycleError::usage(
            "QUOTA_CONFIRMATION_REQUIRED",
            "quota setup mutation requires both --apply and --yes",
        ));
    }

    let requested_path = target_path.unwrap_or_else(|| "/home".to_string());
    let validated_path = validate_quota_filesystem(&requested_path)?;
    let kernel_modules = check_kernel_quota_modules()?;
    let mountpoint = findmnt_field("TARGET", &validated_path)?;
    let observation = observe_user_quota(&mountpoint)?;
    let fstab_raw = fs::read_to_string(QUOTA_FSTAB_PATH).ok();
    let fstab_obs = fstab_raw
        .as_deref()
        .and_then(|raw| observe_fstab_quota(raw, &mountpoint).ok());
    let fstab_planned = fstab_raw
        .as_deref()
        .and_then(|raw| fstab_with_quota(raw, &mountpoint, include_group).ok())
        .flatten();

    if effective_mode != QuotaRunMode::Apply {
        let mode_str = match effective_mode {
            QuotaRunMode::Plan => "plan",
            QuotaRunMode::Check => "check",
            QuotaRunMode::Apply => unreachable!(),
        };
        return Ok(serde_json::json!({
            "mode": mode_str,
            "path": validated_path,
            "filesystem": observation.filesystem,
            "source": observation.source,
            "filesystemType": observation.filesystem_type,
            "status": observation.status,
            "reason": observation.reason,
            "enforced": observation.status == QuotaEnforcementStatus::Enabled,
            "includeGroup": include_group,
            "fstab": fstab_obs,
            "fstabUpdateRequired": fstab_planned.is_some(),
            "kernelModules": kernel_modules,
        }));
    }

    if unsafe { libc::geteuid() } != 0 {
        return Err(LifecycleError::prerequisite(
            "QUOTA_ROOT_REQUIRED",
            "quota setup --apply requires root privileges",
        ));
    }

    if observation.status == QuotaEnforcementStatus::Enabled {
        return Ok(serde_json::json!({
            "status": "already_enforced",
            "changed": false,
            "filesystem": observation.filesystem,
            "filesystemType": observation.filesystem_type,
            "fstabBackup": serde_json::Value::Null,
            "kernelModules": kernel_modules,
        }));
    }

    if observation.filesystem_type.as_deref() != Some("ext4") {
        return Err(LifecycleError::prerequisite(
            "QUOTA_XFS_BOOT_OPTION_REQUIRED",
            "automatic quota setup supports ext4; XFS user quota requires the uquota mount option at boot",
        ));
    }

    if !kernel_modules.ok {
        return Err(LifecycleError::prerequisite(
            "QUOTA_KERNEL_MODULES_MISSING",
            format!(
                "every bootable kernel needs quota_v2 and quota_tree before /etc/fstab updates (missing: {})",
                kernel_modules.missing_releases.join(", ")
            ),
        ));
    }

    let fstab = fstab_raw.ok_or_else(|| {
        LifecycleError::prerequisite("QUOTA_FSTAB_MISSING", "/etc/fstab is missing")
    })?;
    let updated = fstab_with_quota(&fstab, &mountpoint, include_group)?;
    let stamp = now_iso_utc_compact();
    let fstab_backup = updated
        .as_ref()
        .map(|_| format!("{QUOTA_FSTAB_PATH}.bak.{stamp}"));

    if let (Some(backup_path), Some(next_fstab)) = (&fstab_backup, &updated) {
        write_atomic_file(Path::new(backup_path), fstab.as_bytes(), 0o644)?;
        write_atomic_file(Path::new(QUOTA_FSTAB_PATH), next_fstab.as_bytes(), 0o644)?;
    }

    let mount_bin = resolve_command_path(&["/usr/bin/mount", "/bin/mount"]);
    let remount = run_clean_command(mount_bin, &["-o", "remount", &mountpoint]);
    if !remount.ok {
        if updated.is_some() {
            let _ = write_atomic_file(Path::new(QUOTA_FSTAB_PATH), fstab.as_bytes(), 0o644);
        }
        return Err(LifecycleError::prerequisite(
            "QUOTA_REMOUNT_FAILED",
            format!(
                "kernel refused quota mount options on {mountpoint}; /etc/fstab restored ({})",
                remount.stderr.trim()
            ),
        ));
    }

    let quotacheck = resolve_command_path(&["/usr/sbin/quotacheck", "/sbin/quotacheck"]);
    let mut scan_args = vec!["--create-files", "--user"];
    if include_group {
        scan_args.push("--group");
    }
    scan_args.extend(["--no-remount", "--format=vfsv1", &mountpoint]);
    let scan = run_clean_command(quotacheck, &scan_args);
    if !scan.ok {
        return Err(LifecycleError::attention(
            "QUOTA_CHECK_FAILED",
            format!(
                "quotacheck failed on {mountpoint}; /etc/fstab backup retained at {:?}: {}",
                fstab_backup,
                scan.stderr.trim()
            ),
        ));
    }

    let quotaon = resolve_command_path(&["/usr/sbin/quotaon", "/sbin/quotaon"]);
    let mut on_args = vec!["--user"];
    if include_group {
        on_args.push("--group");
    }
    on_args.push(&mountpoint);
    let on = run_clean_command(quotaon, &on_args);
    if !on.ok {
        return Err(LifecycleError::attention(
            "QUOTA_ENABLE_FAILED",
            format!(
                "quotaon failed on {mountpoint}; verification required: {}",
                on.stderr.trim()
            ),
        ));
    }

    let after = observe_user_quota(&mountpoint)?;
    if after.status != QuotaEnforcementStatus::Enabled
        || after.filesystem != observation.filesystem
        || after.source != observation.source
        || after.filesystem_type != observation.filesystem_type
    {
        return Err(LifecycleError::attention(
            "QUOTA_VERIFICATION_FAILED",
            format!("quota enforcement could not be confirmed on {mountpoint}"),
        ));
    }

    Ok(serde_json::json!({
        "status": "enabled",
        "changed": true,
        "filesystem": after.filesystem,
        "filesystemType": after.filesystem_type,
        "fstabBackup": fstab_backup,
        "includeGroup": include_group,
        "kernelModules": kernel_modules,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_row(name: &str, version: &str, arch: &str, depends: &str) -> KernelPackageRow {
        KernelPackageRow {
            name: name.to_string(),
            version: version.to_string(),
            arch: arch.to_string(),
            sha256: "a".repeat(64),
            bytes: 1024,
            file: "/var/lib/xpanel-kernel-inputs/snapshot.ABCD1234/authenticated.deb".to_string(),
            depends: depends.to_string(),
            pre_depends: String::new(),
            multi_arch: "none".to_string(),
            previous: None,
            previous_multi_arch: None,
        }
    }

    #[test]
    fn fstab_quota_edits_and_idempotency() {
        let fstab = "# /etc/fstab\nUUID=1111 / ext4 errors=remount-ro 0 1\nUUID=2222 /home ext4 defaults 0 2\n";
        let updated = fstab_with_user_quota(fstab, "/home")
            .expect("valid fstab")
            .expect("should update");
        assert!(
            updated.contains("UUID=2222 /home ext4 defaults,usrjquota=aquota.user,jqfmt=vfsv1 0 2")
        );
        assert!(
            fstab_with_user_quota(&updated, "/home")
                .expect("valid fstab")
                .is_none()
        );

        let with_group = fstab_with_quota(fstab, "/home", true)
            .expect("valid fstab")
            .expect("should update with user+group");
        assert!(
            with_group
                .contains("defaults,usrjquota=aquota.user,grpjquota=aquota.group,jqfmt=vfsv1")
        );

        let obs = observe_fstab_quota(&with_group, "/home").unwrap();
        assert!(obs.user_configured);
        assert!(obs.group_configured);
    }

    #[test]
    fn fstab_rejects_missing_or_duplicate_mountpoints() {
        let empty = "UUID=1111 / ext4 defaults 0 1\n";
        assert_eq!(
            fstab_with_user_quota(empty, "/home").unwrap_err().code(),
            "QUOTA_FSTAB_ENTRY_INVALID"
        );
        let dup = "UUID=1 /home ext4 defaults 0 2\nUUID=2 /home ext4 defaults 0 2\n";
        assert_eq!(
            fstab_with_user_quota(dup, "/home").unwrap_err().code(),
            "QUOTA_FSTAB_ENTRY_INVALID"
        );
    }

    #[test]
    fn quota_state_reads_past_tmpfs_quota_mount_warnings() {
        assert!(quota_stderr_is_clean(""));
        // Ubuntu 26.04: /tmp is tmpfs with usrquota, and quotaon 4.09 warns about it on every call.
        let tmpfs = "quotaon: Cannot stat() mounted device tmpfs: No such file or directory\n";
        assert!(quota_stderr_is_clean(&tmpfs.repeat(2)));
        assert!(!quota_stderr_is_clean(
            "quotaon: Cannot stat() mounted device /dev/sda1: No such file or directory\n"
        ));
        assert!(!quota_stderr_is_clean(&format!(
            "{tmpfs}quotaon: Quota format not supported in kernel.\n"
        )));
    }

    #[test]
    fn parse_user_quota_state_handles_ext4_and_xfs() {
        assert_eq!(
            parse_user_quota_state(
                "user quota on /home (/dev/sda1) is on (enforced)\n",
                "/home",
                "/dev/sda1",
                "ext4"
            ),
            QuotaEnforcementStatus::Enabled
        );
        assert_eq!(
            parse_user_quota_state(
                "user quota on /home (/dev/sda1) is on\n",
                "/home",
                "/dev/sda1",
                "ext4"
            ),
            QuotaEnforcementStatus::Enabled
        );
        assert_eq!(
            parse_user_quota_state(
                "user quota on /home (/dev/sda1) is on (accounting)\n",
                "/home",
                "/dev/sda1",
                "xfs"
            ),
            QuotaEnforcementStatus::Disabled
        );
        assert_eq!(
            parse_user_quota_state(
                "user quota on /home (/dev/sda1) is off\n",
                "/home",
                "/dev/sda1",
                "ext4"
            ),
            QuotaEnforcementStatus::Disabled
        );
        assert_eq!(
            parse_user_quota_state("unexpected output\n", "/home", "/dev/sda1", "ext4"),
            QuotaEnforcementStatus::Unavailable
        );
    }

    #[test]
    fn kernel_lacks_quota_format_checks_builtin_and_dep_indexes() {
        let complete = "kernel/fs/quota/quota_v2.ko.zst: kernel/fs/quota/quota_tree.ko.zst\nkernel/fs/quota/quota_tree.ko.zst:\n";
        assert!(!kernel_lacks_quota_format(complete));

        let builtin = "kernel/fs/quota/quota_v2.ko\nkernel/fs/quota/quota_tree.ko\n";
        assert!(!kernel_lacks_quota_format(builtin));

        let missing_format = "kernel/fs/quota/quota_tree.ko:\n";
        assert!(kernel_lacks_quota_format(missing_format));
    }

    #[test]
    fn kernel_closure_simulation_and_hook_validation() {
        let rows = vec![
            sample_row(
                "linux-modules-extra-6.8.0-45-generic",
                "6.8.0-45.45",
                "amd64",
                "linux-image-6.8.0-45-generic | linux-image-unsigned-6.8.0-45-generic, wireless-regdb (>= 2024.01.01)",
            ),
            sample_row("wireless-regdb", "2024.05.08-0ubuntu1", "all", ""),
        ];
        let constraints = validate_kernel_closure(&rows).expect("valid closure");
        assert_eq!(
            constraints,
            vec![(
                "2024.05.08-0ubuntu1".to_string(),
                ">=".to_string(),
                "2024.01.01".to_string()
            )]
        );

        let sim = "\
Inst wireless-regdb (2024.05.08-0ubuntu1 Ubuntu:24.04/noble-updates [all])
Inst linux-modules-extra-6.8.0-45-generic (6.8.0-45.45 Ubuntu:24.04/noble-updates [amd64])
Conf wireless-regdb (2024.05.08-0ubuntu1 Ubuntu:24.04/noble-updates [all])
Conf linux-modules-extra-6.8.0-45-generic (6.8.0-45.45 Ubuntu:24.04/noble-updates [amd64])
";
        validate_kernel_simulation(sim, &rows).expect("valid simulation");

        let hook = "\
VERSION 3
Dir=/

wireless-regdb - - none < 2024.05.08-0ubuntu1 all none /var/lib/xpanel-kernel-inputs/snapshot.ABCD1234/dependency-wireless-regdb.deb
linux-modules-extra-6.8.0-45-generic - - none < 6.8.0-45.45 amd64 none /var/lib/xpanel-kernel-inputs/snapshot.ABCD1234/authenticated.deb
wireless-regdb - - none < 2024.05.08-0ubuntu1 all none **CONFIGURE**
linux-modules-extra-6.8.0-45-generic - - none < 6.8.0-45.45 amd64 none **CONFIGURE**
";
        let archives = validate_kernel_hook(hook, &rows).expect("valid hook");
        assert_eq!(archives.len(), 2);
    }

    #[test]
    fn apt_frontend_lock_parser_verifies_major_minor_inode_and_pid() {
        let dev: u64 = (8 << 8) | 1; // major 8, minor 1
        let lines = vec![
            "1: POSIX  ADVISORY  WRITE 4242 08:01:987654 0 EOF",
            "2: FLOCK  ADVISORY  WRITE 9999 08:01:111111 0 EOF",
        ];
        assert!(apt_owns_frontend_lock(&lines, dev, 987_654, 4242));
        assert!(!apt_owns_frontend_lock(&lines, dev, 987_654, 1234));
        assert!(!apt_owns_frontend_lock(&lines, dev, 999_999, 4242));
    }

    #[test]
    fn quota_setup_requires_yes_for_apply_and_validates_paths() {
        let err = run_quota_setup(&["--apply".to_string()]).unwrap_err();
        assert_eq!(err.code(), "QUOTA_CONFIRMATION_REQUIRED");

        let err_path = validate_quota_filesystem("/home/../etc").unwrap_err();
        assert_eq!(err_path.code(), "QUOTA_FILESYSTEM_INVALID");
    }
}
