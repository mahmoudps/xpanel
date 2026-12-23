//! Generation snapshots, applied/desired tracking, manifests, config drift
//! detection, and transactional generation rollback.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use nix::unistd::{Gid, Group, Uid, User};
use serde::Deserialize;
use xpanel_core::{ErrorCode, Id, Result, XpanelError};

use crate::atomic::{
    atomic_write_json, confined_state_path, ensure_state_dir, list_json_files, now_iso_utc,
    read_json_if_exists, read_json_value_if_exists, sha256_hex,
};
use crate::lock::WriterLock;
use crate::paths::Scope;
use crate::types::{
    AppliedGenerationState, ConfigDriftItem, ConfigDriftReason, ConfigDriftReport, CronJobState,
    Database, DnsZoneState, Domain, DomainCustomConfig, FeatureList, FileMetaExpectation,
    GenerationActiveRef, GenerationDesiredState, GenerationIdentity, GenerationManifest,
    GenerationRollbackAdmission, GenerationRollbackRequest, GenerationTargetRef, Plan,
    StateSnapshot, StoredAccount, StoredCertificate, StoredDatabaseUser, StoredFirewallState,
    StoredReseller, StoredServiceUser, UidAllocation, UidAllocatorState,
};
use crate::validate::{
    assert_sha256_hex, checksum_state_tree, effective_plan, validate_account_file,
    validate_certificate_file, validate_cron_job, validate_database_file,
    validate_database_user_file, validate_dns_zone_file, validate_domain_custom_config,
    validate_domain_file, validate_feature_list, validate_ip_pool, validate_ipv6_ranges,
    validate_mail_ip_config, validate_plan, validate_postgresql_database_file,
    validate_postgresql_user_file, validate_reseller_acl_list, validate_service_user_file,
    validate_stored_firewall_state, validate_stored_reseller, validate_stored_server,
    validate_uid_allocator,
};
use crate::{MutationOptions, WriterLease};

pub(crate) fn encode_uri_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        let is_unreserved = byte.is_ascii_alphanumeric()
            || matches!(
                *byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if is_unreserved {
            out.push(*byte as char);
        } else {
            out.push('%');
            let hi = (byte >> 4) & 0x0f;
            let lo = byte & 0x0f;
            out.push(
                char::from_digit(hi as u32, 16)
                    .unwrap()
                    .to_ascii_uppercase(),
            );
            out.push(
                char::from_digit(lo as u32, 16)
                    .unwrap()
                    .to_ascii_uppercase(),
            );
        }
    }
    out
}

fn validation(msg: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, msg)
}

fn conflict(msg: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::Conflict, msg)
}

pub fn parse_generation_id(raw: &str) -> Result<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(validation(format!("invalid generation id \"{raw}\"")));
    }
    let id: u64 = trimmed
        .parse()
        .map_err(|_| validation(format!("invalid generation id \"{raw}\"")))?;
    if id == 0 {
        return Err(validation("generation id must be >= 1"));
    }
    Ok(id)
}

pub fn generation_snapshot_path(root: &Path, generation_id: u64) -> Result<PathBuf> {
    if generation_id == 0 {
        return Err(validation("generation id must be >= 1"));
    }
    confined_state_path(root, &format!("generations/{generation_id}.json"))
}

pub fn generation_manifest_path(root: &Path, generation_id: u64) -> Result<PathBuf> {
    if generation_id == 0 {
        return Err(validation("generation id must be >= 1"));
    }
    confined_state_path(
        root,
        &format!("generations/manifests/gen-{generation_id}.json"),
    )
}

pub fn applied_generation_path(root: &Path) -> PathBuf {
    root.join("generations/applied.json")
}

pub fn drift_report_path(root: &Path) -> PathBuf {
    root.join("generations/drift.json")
}

pub fn validate_snapshot(snapshot: &StateSnapshot) -> Result<StateSnapshot> {
    let server = match &snapshot.server {
        Some(s) => Some(validate_stored_server(s)?),
        None => None,
    };
    let firewall: StoredFirewallState = validate_stored_firewall_state(&snapshot.firewall)?;
    let uid_allocator: UidAllocatorState = validate_uid_allocator(&snapshot.uid_allocator)?;

    let feature_lists: Vec<FeatureList> = snapshot
        .feature_lists
        .iter()
        .map(validate_feature_list)
        .collect::<Result<Vec<_>>>()?;
    let plans: Vec<Plan> = snapshot
        .plans
        .iter()
        .map(validate_plan)
        .collect::<Result<Vec<_>>>()?;
    let resellers: Vec<StoredReseller> = snapshot
        .resellers
        .iter()
        .map(validate_stored_reseller)
        .collect::<Result<Vec<_>>>()?;
    let accounts: Vec<StoredAccount> = snapshot
        .accounts
        .iter()
        .map(validate_account_file)
        .collect::<Result<Vec<_>>>()?;

    let plans_by_id: BTreeMap<xpanel_core::Id, Plan> =
        plans.iter().map(|p| (p.id.clone(), p.clone())).collect();
    let accounts_by_id: BTreeMap<xpanel_core::Id, StoredAccount> =
        accounts.iter().map(|a| (a.id.clone(), a.clone())).collect();
    let mut eff_plans_by_account: BTreeMap<xpanel_core::Id, Plan> = BTreeMap::new();
    for acc in &accounts {
        let plan = plans_by_id.get(&acc.plan_id).ok_or_else(|| {
            validation(format!(
                "account {} references unknown plan {}",
                acc.id, acc.plan_id
            ))
        })?;
        eff_plans_by_account.insert(acc.id.clone(), effective_plan(plan, acc));
    }

    let mut reserved_ports = BTreeSet::from([80u16, 443u16, 2083u16, 2087u16, 2096u16]);
    if let Some(srv) = &server {
        reserved_ports.insert(srv.settings.panel_port);
        reserved_ports.insert(srv.settings.ssh_port);
        reserved_ports.insert(srv.settings.backend_port);
        reserved_ports.insert(srv.settings.backend_tls_port);
    }

    let domains: Vec<Domain> = snapshot
        .domains
        .iter()
        .map(|d| {
            let acc = accounts_by_id.get(&d.account_id).ok_or_else(|| {
                validation(format!(
                    "domain {} references unknown account {}",
                    d.id, d.account_id
                ))
            })?;
            let plan = eff_plans_by_account
                .get(&d.account_id)
                .ok_or_else(|| validation(format!("domain {} has no resolved plan", d.id)))?;
            validate_domain_file(d, acc, plan, &reserved_ports)
        })
        .collect::<Result<Vec<_>>>()?;

    let domains_by_id: BTreeMap<xpanel_core::Id, Domain> =
        domains.iter().map(|d| (d.id.clone(), d.clone())).collect();

    let service_users: Vec<StoredServiceUser> = snapshot
        .service_users
        .iter()
        .map(|u| {
            let acc = accounts_by_id.get(&u.account_id).ok_or_else(|| {
                validation(format!(
                    "service user {} references unknown account {}",
                    u.id, u.account_id
                ))
            })?;
            let plan = eff_plans_by_account
                .get(&u.account_id)
                .ok_or_else(|| validation(format!("service user {} has no resolved plan", u.id)))?;
            validate_service_user_file(u, acc, plan, &domains_by_id)
        })
        .collect::<Result<Vec<_>>>()?;

    let databases: Vec<Database> = snapshot
        .databases
        .iter()
        .map(|d| {
            let acc = accounts_by_id.get(&d.account_id).ok_or_else(|| {
                validation(format!(
                    "database {} references unknown account {}",
                    d.id, d.account_id
                ))
            })?;
            validate_database_file(d, acc)
        })
        .collect::<Result<Vec<_>>>()?;

    let databases_by_id: BTreeMap<xpanel_core::Id, Database> = databases
        .iter()
        .map(|d| (d.id.clone(), d.clone()))
        .collect();

    let database_users: Vec<StoredDatabaseUser> = snapshot
        .database_users
        .iter()
        .map(|u| {
            let acc = accounts_by_id.get(&u.account_id).ok_or_else(|| {
                validation(format!(
                    "database user {} references unknown account {}",
                    u.id, u.account_id
                ))
            })?;
            validate_database_user_file(u, acc, &databases_by_id)
        })
        .collect::<Result<Vec<_>>>()?;

    let certificates: Vec<StoredCertificate> = snapshot
        .certificates
        .iter()
        .map(validate_certificate_file)
        .collect::<Result<Vec<_>>>()?;
    let zones: Vec<DnsZoneState> = snapshot
        .zones
        .iter()
        .map(validate_dns_zone_file)
        .collect::<Result<Vec<_>>>()?;
    let cron_jobs: Vec<CronJobState> = snapshot
        .cron_jobs
        .iter()
        .map(|c| {
            if !c.account_id.is_empty() && !accounts_by_id.contains_key(&c.account_id) {
                return Err(validation(format!(
                    "cron job {} references unknown account {}",
                    c.id, c.account_id
                )));
            }
            validate_cron_job(c, &c.account_id)
        })
        .collect::<Result<Vec<_>>>()?;

    let domain_custom_configs: Option<Vec<DomainCustomConfig>> =
        match &snapshot.domain_custom_configs {
            Some(list) => Some(
                list.iter()
                    .map(|cfg| {
                        let acc = accounts_by_id.get(&cfg.account_id).ok_or_else(|| {
                            validation(format!(
                                "custom config references unknown account {}",
                                cfg.account_id
                            ))
                        })?;
                        validate_domain_custom_config(cfg, acc, &domains_by_id)
                    })
                    .collect::<Result<Vec<_>>>()?,
            ),
            None => None,
        };
    let ip_pool = match &snapshot.ip_pool {
        Some(entries) => Some(validate_ip_pool(entries)?),
        None => None,
    };
    let ipv6_ranges = match &snapshot.ipv6_ranges {
        Some(ranges) => Some(validate_ipv6_ranges(ranges)?),
        None => None,
    };
    let acl_lists = match &snapshot.acl_lists {
        Some(lists) => Some(
            lists
                .iter()
                .map(validate_reseller_acl_list)
                .collect::<Result<Vec<_>>>()?,
        ),
        None => None,
    };
    let mail_ip_config = match &snapshot.mail_ip_config {
        Some(cfg) => Some(validate_mail_ip_config(cfg)?),
        None => None,
    };
    let postgresql_users = match &snapshot.postgresql_users {
        Some(users) => Some(
            users
                .iter()
                .map(|u| {
                    let acc = accounts_by_id.get(&u.account_id).ok_or_else(|| {
                        validation(format!(
                            "PostgreSQL user {} references unknown account {}",
                            u.id, u.account_id
                        ))
                    })?;
                    validate_postgresql_user_file(u, acc)
                })
                .collect::<Result<Vec<_>>>()?,
        ),
        None => None,
    };
    let mut pg_owners_by_account: BTreeMap<xpanel_core::Id, BTreeSet<String>> = BTreeMap::new();
    if let Some(users) = &postgresql_users {
        for u in users {
            pg_owners_by_account
                .entry(u.account_id.clone())
                .or_default()
                .insert(u.name.clone());
        }
    }
    let postgresql_databases = match &snapshot.postgresql_databases {
        Some(dbs) => Some(
            dbs.iter()
                .map(|d| {
                    let acc = accounts_by_id.get(&d.account_id).ok_or_else(|| {
                        validation(format!(
                            "PostgreSQL database {} references unknown account {}",
                            d.id, d.account_id
                        ))
                    })?;
                    let owners = pg_owners_by_account
                        .get(&d.account_id)
                        .cloned()
                        .unwrap_or_default();
                    validate_postgresql_database_file(d, acc, &owners)
                })
                .collect::<Result<Vec<_>>>()?,
        ),
        None => None,
    };

    let mut validated = StateSnapshot {
        checksum: snapshot.checksum.clone(),
        revision: snapshot.revision,
        server,
        firewall,
        uid_allocator,
        feature_lists,
        plans,
        resellers,
        accounts,
        domains,
        service_users,
        databases,
        database_users,
        certificates,
        zones,
        cron_jobs,
        domain_custom_configs,
        ip_pool,
        ipv6_ranges,
        acl_lists,
        mail_ip_config,
        mail_routing: snapshot.mail_routing.clone(),
        postgresql_databases,
        postgresql_users,
    };

    let expected_checksum = checksum_state_tree(&validated);
    if !validated.checksum.is_empty() && validated.checksum != expected_checksum {
        return Err(conflict(format!(
            "generation snapshot checksum mismatch (expected {expected_checksum}, got {})",
            validated.checksum
        )));
    }
    validated.checksum = expected_checksum;
    Ok(validated)
}

pub fn save_generation_snapshot(
    root: &Path,
    generation_id: u64,
    snapshot: &StateSnapshot,
    state_gid: Option<u32>,
) -> Result<()> {
    let dir = root.join("generations");
    ensure_state_dir(&dir, state_gid)?;
    let path = generation_snapshot_path(root, generation_id)?;
    atomic_write_json(&path, snapshot, 0o600, state_gid)
}

pub fn read_generation_snapshot(root: &Path, generation_id: u64) -> Result<Option<StateSnapshot>> {
    let path = generation_snapshot_path(root, generation_id)?;
    read_json_if_exists(&path)
}

pub fn read_validated_generation_snapshot(
    root: &Path,
    generation_id: u64,
) -> Result<Option<StateSnapshot>> {
    let Some(snapshot) = read_generation_snapshot(root, generation_id)? else {
        return Ok(None);
    };
    Ok(Some(validate_snapshot(&snapshot)?))
}

pub fn list_generation_ids(root: &Path) -> Result<Vec<u64>> {
    let files = list_json_files(&root.join("generations"))?;
    let mut ids = Vec::new();
    for path in files {
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Ok(id) = parse_generation_id(stem) {
            ids.push(id);
        }
    }
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

pub fn read_applied_generation(root: &Path) -> Result<Option<AppliedGenerationState>> {
    read_json_if_exists(&applied_generation_path(root))
}

pub fn record_applied_generation(
    root: &Path,
    applied: &AppliedGenerationState,
    state_gid: Option<u32>,
) -> Result<()> {
    if applied.generation_id == 0 {
        return Err(validation("applied.generationId must be >= 1"));
    }
    assert_sha256_hex(&applied.state_checksum, "applied.stateChecksum")?;
    assert_sha256_hex(&applied.files_checksum, "applied.filesChecksum")?;
    ensure_state_dir(&root.join("generations"), state_gid)?;
    atomic_write_json(&applied_generation_path(root), applied, 0o600, state_gid)
}

pub fn compute_generation_desired_state(
    revision: u64,
    current_checksum: &str,
    applied: Option<&AppliedGenerationState>,
) -> GenerationDesiredState {
    let applied_checksum = applied.map(|a| a.state_checksum.clone());
    let applied_generation_id = applied.map(|a| a.generation_id);
    let pending = applied_checksum.as_deref() != Some(current_checksum);
    GenerationDesiredState {
        revision,
        checksum: current_checksum.to_owned(),
        applied_checksum,
        applied_generation_id,
        pending,
    }
}

pub fn save_generation_manifest(
    root: &Path,
    manifest: &GenerationManifest,
    state_gid: Option<u32>,
) -> Result<()> {
    if manifest.generation_id == 0 {
        return Err(validation("manifest.generationId must be >= 1"));
    }
    let dir = root.join("generations/manifests");
    ensure_state_dir(&dir, state_gid)?;
    let path = generation_manifest_path(root, manifest.generation_id)?;
    atomic_write_json(&path, manifest, 0o600, state_gid)
}

pub fn read_generation_manifest(
    root: &Path,
    generation_id: u64,
) -> Result<Option<GenerationManifest>> {
    let path = generation_manifest_path(root, generation_id)?;
    read_json_if_exists(&path)
}

fn resolve_owner_name(uid: u32) -> String {
    if uid == 0 {
        return "root".to_owned();
    }
    User::from_uid(Uid::from_raw(uid))
        .ok()
        .flatten()
        .map(|u| u.name)
        .unwrap_or_else(|| uid.to_string())
}

fn resolve_group_name(gid: u32) -> String {
    if gid == 0 {
        return "root".to_owned();
    }
    Group::from_gid(Gid::from_raw(gid))
        .ok()
        .flatten()
        .map(|g| g.name)
        .unwrap_or_else(|| gid.to_string())
}

pub fn detect_config_drift(root: &Path) -> Result<ConfigDriftReport> {
    let checked_at = now_iso_utc();
    let Some(applied) = read_applied_generation(root)? else {
        return Ok(ConfigDriftReport {
            has_drift: false,
            manifest_missing: false,
            generation_id: None,
            checked_at,
            items: Vec::new(),
        });
    };

    let Some(manifest) = read_generation_manifest(root, applied.generation_id)? else {
        return Ok(ConfigDriftReport {
            has_drift: true,
            manifest_missing: true,
            generation_id: Some(applied.generation_id),
            checked_at,
            items: Vec::new(),
        });
    };

    let mut items = Vec::new();
    for entry in &manifest.files {
        let expected_meta = FileMetaExpectation {
            mode: entry.mode & 0o7777,
            owner: entry.owner.clone(),
            group: entry.group.clone(),
        };
        let path = Path::new(&entry.path);
        let meta = match fs::metadata(path) {
            Ok(m) => m,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                items.push(ConfigDriftItem {
                    path: entry.path.clone(),
                    reason: ConfigDriftReason::Missing,
                    expected_sha256: entry.sha256.clone(),
                    observed_sha256: None,
                    expected_meta,
                    observed_meta: None,
                });
                continue;
            }
            Err(err) => {
                return Err(XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    format!("failed to stat managed file {}: {err}", entry.path),
                ));
            }
        };

        let bytes = fs::read(path).map_err(|err| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed to read managed file {}: {err}", entry.path),
            )
        })?;
        let observed_sha256 = sha256_hex(&bytes);
        let observed_meta = FileMetaExpectation {
            mode: meta.mode() & 0o7777,
            owner: resolve_owner_name(meta.uid()),
            group: resolve_group_name(meta.gid()),
        };

        if observed_sha256 != entry.sha256 {
            items.push(ConfigDriftItem {
                path: entry.path.clone(),
                reason: ConfigDriftReason::ContentMismatch,
                expected_sha256: entry.sha256.clone(),
                observed_sha256: Some(observed_sha256),
                expected_meta,
                observed_meta: Some(observed_meta),
            });
        } else if observed_meta != expected_meta {
            items.push(ConfigDriftItem {
                path: entry.path.clone(),
                reason: ConfigDriftReason::MetadataMismatch,
                expected_sha256: entry.sha256.clone(),
                observed_sha256: Some(observed_sha256),
                expected_meta,
                observed_meta: Some(observed_meta),
            });
        }
    }

    items.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(ConfigDriftReport {
        has_drift: !items.is_empty(),
        manifest_missing: false,
        generation_id: Some(applied.generation_id),
        checked_at,
        items,
    })
}

pub fn save_drift_report(
    root: &Path,
    report: &ConfigDriftReport,
    state_gid: Option<u32>,
) -> Result<()> {
    ensure_state_dir(&root.join("generations"), state_gid)?;
    atomic_write_json(&drift_report_path(root), report, 0o600, state_gid)
}

pub fn read_drift_report(root: &Path) -> Result<Option<ConfigDriftReport>> {
    read_json_if_exists(&drift_report_path(root))
}

// ---------------------------------------------------------------------------
// Retention
// ---------------------------------------------------------------------------

/// How many generations that went live stay, and at most as many failed ones among them. Fifty
/// covers every generation the agent and the panel list, so what a reader sees is there to roll
/// back to, and keeps the folder to a few tens of megabytes on a small host.
pub const KEPT_GENERATIONS: usize = 50;

/// What [`kept_generations`] decided.
#[derive(Debug, PartialEq, Eq)]
pub struct KeptGenerations {
    /// The newest listed generation, never removed: the ids go on from it.
    pub newest: u64,
    pub ids: BTreeSet<u64>,
    /// The accounts deleted for good that no kept generation holds.
    pub settled_accounts: BTreeSet<Id>,
}

impl KeptGenerations {
    pub fn is_old(&self, id: u64) -> bool {
        id < self.newest && !self.ids.contains(&id)
    }
}

#[derive(Deserialize)]
struct SnapshotAccounts {
    accounts: Vec<SnapshotAccount>,
}

#[derive(Deserialize)]
struct SnapshotAccount {
    id: Id,
}

/// The accounts a stored snapshot holds; `None` when it is missing or cannot be read as one.
fn snapshot_accounts(root: &Path, generation_id: u64) -> Result<Option<BTreeSet<Id>>> {
    match read_json_if_exists::<SnapshotAccounts>(&generation_snapshot_path(root, generation_id)?) {
        Ok(found) => Ok(found.map(|s| s.accounts.into_iter().map(|a| a.id).collect())),
        Err(e) if e.code == ErrorCode::Validation => Ok(None),
        Err(e) => Err(e),
    }
}

/// The accounts deleted for good that a stored generation may still hold.
pub fn removed_accounts(root: &Path) -> Result<BTreeSet<Id>> {
    Ok(read_json_if_exists(&root.join(crate::paths::REMOVED_ACCOUNTS_FILE))?.unwrap_or_default())
}

/// The one rule of which `listed` generations stay; `None` before one is live, when all do.
/// Always: the live one, the newest, and what an open reconciliation names. Then the newest
/// [`KEPT_GENERATIONS`] that went live, with the failed ones among them. One without its snapshot
/// restores nothing and goes. One that holds an account deleted for good goes whole: its
/// checksums cover every record, so none can be taken out of it, and a rollback to it would bring
/// the records back without the user, files and databases.
pub fn kept_generations(
    root: &Path,
    listed: &[GenerationIdentity],
) -> Result<Option<KeptGenerations>> {
    let mut newest_first: Vec<&GenerationIdentity> = listed.iter().collect();
    newest_first.sort_unstable_by_key(|g| std::cmp::Reverse(g.id));
    let Some(active) = newest_first
        .iter()
        .find(|g| g.status == crate::GenerationStatus::Active)
        .map(|g| g.id)
    else {
        return Ok(None);
    };
    let newest = newest_first[0].id;
    let open = read_json_value_if_exists(&root.join("generations/journal/active-journal.json"))?
        .unwrap_or_default();
    let mut ids = BTreeSet::from([active, newest]);
    ids.extend(
        ["generationId", "previousActiveGenerationId"]
            .iter()
            .filter_map(|key| open[key].as_u64()),
    );

    let mut deleted = removed_accounts(root)?;
    if !deleted.is_empty() {
        // An account the live generation still holds waits for the one that replaces it.
        match snapshot_accounts(root, active)? {
            Some(live) => deleted.retain(|id| !live.contains(id)),
            None => deleted.clear(),
        }
    }
    let mut settled_accounts = deleted.clone();
    if !deleted.is_empty() {
        for id in &ids {
            match snapshot_accounts(root, *id)? {
                Some(held) => settled_accounts.retain(|account| !held.contains(account)),
                None => settled_accounts.clear(),
            }
        }
    }

    let stored: BTreeSet<u64> = list_generation_ids(root)?.into_iter().collect();
    let (mut went_live, mut failed) = (0, 0);
    for generation in newest_first {
        let count = match generation.status {
            crate::GenerationStatus::Active | crate::GenerationStatus::Superseded => &mut went_live,
            _ => &mut failed,
        };
        if !ids.contains(&generation.id) {
            if *count == KEPT_GENERATIONS
                || !stored.contains(&generation.id)
                || (!deleted.is_empty()
                    && !snapshot_accounts(root, generation.id)?
                        .is_some_and(|held| held.is_disjoint(&deleted)))
            {
                continue;
            }
            ids.insert(generation.id);
        }
        *count += 1;
        if went_live == KEPT_GENERATIONS {
            break;
        }
    }
    Ok(Some(KeptGenerations {
        newest,
        ids,
        settled_accounts,
    }))
}

/// Removes the snapshot, manifest, journal and staged files of every old generation, listed or
/// not: the list names none of them by now, so what a crash or a failure leaves behind goes the
/// next time. Answers how many generations went.
pub fn remove_old_generation_files(root: &Path, kept: &KeptGenerations) -> Result<usize> {
    let mut removed = BTreeSet::new();
    let mut failed = None;
    for (dir, prefix, suffix) in [
        ("generations", "", ".json"),
        ("generations/manifests", "gen-", ".json"),
        ("generations/journal", "gen-", ".json"),
        ("generations/staging", "gen-", ""),
    ] {
        let dir = root.join(dir);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    format!("failed to list directory {}: {e}", dir.display()),
                ));
            }
        };
        for entry in entries.flatten() {
            let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix(prefix)?.strip_suffix(suffix))
                .and_then(|id| parse_generation_id(id).ok())
                .filter(|id| kept.is_old(*id))
            else {
                continue;
            };
            let path = entry.path();
            // Not synced one by one: a removal the disk loses is repeated the next time.
            let gone = if entry.file_type().is_ok_and(|t| t.is_dir()) {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
            match gone {
                Ok(()) => {
                    removed.insert(id);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    failed.get_or_insert(XpanelError::new(
                        ErrorCode::ServiceUnavailable,
                        format!("failed to remove file {}: {e}", path.display()),
                    ));
                }
            }
        }
    }
    failed.map_or(Ok(removed.len()), Err)
}

// ---------------------------------------------------------------------------
// Rollback helpers (parity with packages/state/src/generation-rollback.ts)
// ---------------------------------------------------------------------------

pub fn parse_generation_rollback_request(
    req: &GenerationRollbackRequest,
) -> Result<GenerationRollbackRequest> {
    if req.expected_current_generation_id == 0 {
        return Err(validation("expectedCurrentGenerationId must be >= 1"));
    }
    let expected_target_checksum =
        assert_sha256_hex(&req.expected_target_checksum, "expectedTargetChecksum")?;
    Ok(GenerationRollbackRequest {
        expected_current_generation_id: req.expected_current_generation_id,
        expected_current_state_revision: req.expected_current_state_revision,
        expected_target_checksum,
    })
}

pub fn generation_source_checksum(root: &Path, generation_id: u64) -> Result<Option<String>> {
    let Some(snapshot) = read_validated_generation_snapshot(root, generation_id)? else {
        return Ok(None);
    };
    Ok(Some(snapshot.checksum))
}

pub fn generation_source_is_linked(
    root: &Path,
    generation_id: u64,
    expected_checksum: &str,
) -> Result<bool> {
    let Some(actual) = generation_source_checksum(root, generation_id)? else {
        return Ok(false);
    };
    Ok(actual == expected_checksum.trim().to_ascii_lowercase())
}

pub fn assert_generation_rollback_preconditions(
    target: &GenerationIdentity,
    active_generation: Option<&GenerationIdentity>,
    current_state_revision: u64,
    target_source_linked: bool,
    request: &GenerationRollbackRequest,
) -> Result<()> {
    let Some(active) = active_generation else {
        return Err(conflict(
            "no active generation is recorded for rollback comparison",
        ));
    };
    if target.id == active.id {
        return Err(validation(
            "cannot rollback to the already active generation",
        ));
    }
    if target.status == crate::GenerationStatus::Failed
        || target.status == crate::GenerationStatus::Pending
    {
        return Err(conflict(format!(
            "generation {} has status {:?} and is not eligible for rollback",
            target.id, target.status
        )));
    }
    if !target_source_linked {
        return Err(conflict(format!(
            "generation {} snapshot is missing or fails checksum verification",
            target.id
        )));
    }
    if request.expected_current_generation_id != active.id {
        return Err(conflict(format!(
            "active generation changed (expected {}, current {})",
            request.expected_current_generation_id, active.id
        )));
    }
    if request.expected_current_state_revision != current_state_revision {
        return Err(conflict(format!(
            "state revision changed (expected {}, current {current_state_revision})",
            request.expected_current_state_revision
        )));
    }
    if request.expected_target_checksum != target.checksum.to_ascii_lowercase() {
        return Err(conflict(format!(
            "target generation {} checksum mismatch",
            target.id
        )));
    }
    Ok(())
}

pub fn build_generation_rollback_admission(
    generations: &[GenerationIdentity],
    source_revision: Option<u64>,
    linked_source_ids: &BTreeSet<u64>,
) -> GenerationRollbackAdmission {
    let active = generations
        .iter()
        .find(|g| g.status == crate::GenerationStatus::Active)
        .map(|g| GenerationActiveRef {
            id: g.id,
            checksum: g.checksum.clone(),
        });

    let active_id = active.as_ref().map(|a| a.id);
    let eligible_targets: Vec<GenerationTargetRef> = generations
        .iter()
        .filter(|g| {
            Some(g.id) != active_id
                && g.status != crate::GenerationStatus::Failed
                && g.status != crate::GenerationStatus::Pending
                && linked_source_ids.contains(&g.id)
        })
        .map(|g| GenerationTargetRef {
            generation_id: g.id,
            checksum: g.checksum.clone(),
        })
        .collect();

    let can_rollback = active.is_some() && !eligible_targets.is_empty();
    GenerationRollbackAdmission {
        guard_version: 1,
        source: "reconcile-checkpoint".to_owned(),
        executor: "agent".to_owned(),
        can_rollback,
        active_generation: active,
        source_revision,
        eligible_targets,
    }
}

// ---------------------------------------------------------------------------
// Snapshot restore entries & transactional restore
// ---------------------------------------------------------------------------

pub struct RestoreEntry {
    pub rel_path: String,
    pub value: serde_json::Value,
    pub mode: u32,
}

fn to_json_entry(rel: String, val: impl serde::Serialize, mode: u32) -> Result<RestoreEntry> {
    let value = serde_json::to_value(val).map_err(|e| {
        XpanelError::new(
            ErrorCode::ServiceUnavailable,
            format!("failed to serialize snapshot entry {rel}: {e}"),
        )
    })?;
    Ok(RestoreEntry {
        rel_path: rel,
        value,
        mode,
    })
}

fn merge_uid_allocator_monotonically(
    current: Option<&UidAllocatorState>,
    target: &UidAllocatorState,
) -> UidAllocatorState {
    let Some(curr) = current else {
        return target.clone();
    };
    let mut by_uid: BTreeMap<u32, UidAllocation> = BTreeMap::new();
    for rec in &curr.allocated {
        by_uid.insert(rec.uid, rec.clone());
    }
    for rec in &target.allocated {
        by_uid.insert(rec.uid, rec.clone());
    }
    let next_uid = curr.next_uid.max(target.next_uid);
    UidAllocatorState {
        next_uid,
        allocated: by_uid.into_values().collect(),
    }
}

pub fn restore_entries_for_snapshot(
    snapshot: &StateSnapshot,
    current_uid_allocator: Option<&UidAllocatorState>,
) -> Result<Vec<RestoreEntry>> {
    let mut entries = Vec::new();
    if let Some(server) = &snapshot.server {
        entries.push(to_json_entry(
            crate::paths::server_record(crate::paths::ServerRecord::Settings),
            server,
            0o600,
        )?);
    }
    entries.push(to_json_entry(
        crate::paths::server_record(crate::paths::ServerRecord::Firewall),
        &snapshot.firewall,
        0o600,
    )?);
    let merged_uids =
        merge_uid_allocator_monotonically(current_uid_allocator, &snapshot.uid_allocator);
    entries.push(to_json_entry(
        crate::paths::UID_ALLOCATOR_FILE.to_owned(),
        &merged_uids,
        0o600,
    )?);

    let reseller_usernames: BTreeMap<&str, &str> = snapshot
        .resellers
        .iter()
        .map(|r| (r.id.as_str(), r.username.as_str()))
        .collect();
    let owner_scope = |owner_id: Option<&str>| -> Result<Scope<'_>> {
        match owner_id {
            None => Ok(Scope::Server),
            Some(id) => reseller_usernames
                .get(id)
                .map(|username| Scope::Reseller(username))
                .ok_or_else(|| validation(format!("snapshot references unknown reseller {id}"))),
        }
    };
    for item in &snapshot.feature_lists {
        entries.push(to_json_entry(
            crate::paths::feature_list(owner_scope(item.owner_id.as_deref())?, &item.id),
            item,
            0o600,
        )?);
    }
    for item in &snapshot.plans {
        entries.push(to_json_entry(
            crate::paths::plan(owner_scope(item.owner_id.as_deref())?, &item.id),
            item,
            0o600,
        )?);
    }
    for item in &snapshot.resellers {
        entries.push(to_json_entry(
            crate::paths::reseller_file(&item.username),
            item,
            0o600,
        )?);
    }
    if let Some(acls) = &snapshot.acl_lists {
        for item in acls {
            entries.push(to_json_entry(
                crate::paths::acl_list(&item.name),
                item,
                0o600,
            )?);
        }
    }
    let accounts_by_id: BTreeMap<&str, &StoredAccount> = snapshot
        .accounts
        .iter()
        .map(|acc| (acc.id.as_str(), acc))
        .collect();
    let account_username = |account_id: &str| -> Result<&str> {
        accounts_by_id
            .get(account_id)
            .map(|acc| acc.username.as_str())
            .ok_or_else(|| validation(format!("snapshot references unknown account {account_id}")))
    };
    for item in &snapshot.accounts {
        entries.push(to_json_entry(
            crate::paths::account_file(&item.username),
            item,
            0o600,
        )?);
    }
    for item in &snapshot.domains {
        let username = account_username(&item.account_id)?;
        entries.push(to_json_entry(
            crate::paths::account_domain(username, &item.name),
            item,
            0o600,
        )?);
    }
    if let Some(cfgs) = &snapshot.domain_custom_configs {
        for item in cfgs {
            let username = account_username(&item.account_id)?;
            entries.push(to_json_entry(
                crate::paths::account_userdata(username, &item.domain_id),
                item,
                0o600,
            )?);
        }
    }
    for item in &snapshot.service_users {
        let username = account_username(&item.account_id)?;
        entries.push(to_json_entry(
            crate::paths::account_user(username, &item.id),
            item,
            0o640,
        )?);
    }
    for item in &snapshot.databases {
        let username = account_username(&item.account_id)?;
        entries.push(to_json_entry(
            crate::paths::account_database(
                username,
                crate::paths::DatabaseEngine::Mariadb,
                &item.name,
            ),
            item,
            0o600,
        )?);
    }
    for item in &snapshot.database_users {
        let username = account_username(&item.account_id)?;
        entries.push(to_json_entry(
            crate::paths::account_database_user(
                username,
                crate::paths::DatabaseEngine::Mariadb,
                &item.name,
            ),
            item,
            0o640,
        )?);
    }
    if let Some(pg_dbs) = &snapshot.postgresql_databases {
        for item in pg_dbs {
            let username = account_username(&item.account_id)?;
            entries.push(to_json_entry(
                crate::paths::account_database(
                    username,
                    crate::paths::DatabaseEngine::Postgresql,
                    &item.name,
                ),
                item,
                0o600,
            )?);
        }
    }
    if let Some(pg_users) = &snapshot.postgresql_users {
        for item in pg_users {
            let username = account_username(&item.account_id)?;
            entries.push(to_json_entry(
                crate::paths::account_database_user(
                    username,
                    crate::paths::DatabaseEngine::Postgresql,
                    &item.name,
                ),
                item,
                0o640,
            )?);
        }
    }
    let account_scope = |account_id: Option<&str>| -> Result<Scope<'_>> {
        account_id.map_or(Ok(Scope::Server), |id| {
            account_username(id).map(Scope::Account)
        })
    };
    for item in &snapshot.certificates {
        entries.push(to_json_entry(
            crate::paths::certificate(account_scope(item.account_id.as_deref())?, &item.id),
            item,
            0o600,
        )?);
    }
    for item in &snapshot.zones {
        entries.push(to_json_entry(
            crate::paths::zone(account_scope(item.account_id.as_deref())?, &item.name),
            item,
            0o600,
        )?);
    }
    for acc in &snapshot.accounts {
        let jobs: Vec<&CronJobState> = snapshot
            .cron_jobs
            .iter()
            .filter(|job| job.account_id == acc.id)
            .collect();
        if !jobs.is_empty() {
            entries.push(to_json_entry(
                crate::paths::account_cron(&acc.username),
                &jobs,
                0o600,
            )?);
        }
    }
    if let Some(pool) = &snapshot.ip_pool
        && !pool.is_empty()
    {
        entries.push(to_json_entry(
            crate::paths::server_record(crate::paths::ServerRecord::IpPool),
            pool,
            0o600,
        )?);
    }
    if let Some(ranges) = &snapshot.ipv6_ranges
        && !ranges.is_empty()
    {
        entries.push(to_json_entry(
            crate::paths::server_record(crate::paths::ServerRecord::Ipv6Ranges),
            ranges,
            0o600,
        )?);
    }
    if let Some(mail_ip) = &snapshot.mail_ip_config {
        entries.push(to_json_entry(
            crate::paths::server_record(crate::paths::ServerRecord::MailIps),
            mail_ip,
            0o600,
        )?);
    }
    if let Some(routing) = &snapshot.mail_routing {
        let has_unreadable = routing
            .forwarders
            .iter()
            .chain(routing.domain_forwarders.iter())
            .chain(routing.default_addresses.iter())
            .chain(routing.filters.iter())
            .chain(routing.vacations.iter())
            .chain(routing.autoresponders.iter().flatten())
            .chain(routing.mailing_lists.iter().flatten())
            .chain(routing.spam_policies.iter().flatten())
            .any(|record| {
                !record.is_object()
                    || record
                        .as_object()
                        .is_some_and(|obj| obj.contains_key("unreadable"))
            });
        if has_unreadable {
            return Err(validation(
                "generation snapshot holds unreadable mail routing and cannot be restored",
            ));
        }
        let owners = crate::account_mail::MailOwners::new(
            snapshot
                .accounts
                .iter()
                .map(|a| (a.id.as_str(), a.username.as_str())),
            snapshot
                .domains
                .iter()
                .map(|d| (d.name.as_str(), d.account_id.as_str())),
        );
        // A record whose account the snapshot no longer holds is not restored.
        let files = crate::account_mail::split(routing, &owners)?;
        for (rel, value) in files.files {
            entries.push(to_json_entry(
                rel,
                &value,
                crate::account_mail::MAIL_FILE_MODE,
            )?);
        }
    }

    Ok(entries)
}

fn collect_recursive_json_rel_paths(
    root: &Path,
    dir: &Path,
    out: &mut BTreeSet<String>,
) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed to list directory {}: {e}", dir.display()),
            ));
        }
    };
    for item in entries {
        let entry = item.map_err(|e| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed reading directory entry in {}: {e}", dir.display()),
            )
        })?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with('.') {
            continue;
        }
        let ft = entry.file_type().map_err(|e| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed to stat entry in {}: {e}", dir.display()),
            )
        })?;
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            collect_recursive_json_rel_paths(root, &path, out)?;
        } else if ft.is_file()
            && name_str.ends_with(".json")
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.insert(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(())
}

fn prune_empty_subdirs(dir: &Path) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed to inspect directory {}: {e}", dir.display()),
            ));
        }
    };
    for item in entries {
        let entry = item.map_err(|e| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed reading directory entry in {}: {e}", dir.display()),
            )
        })?;
        let Some(name_str) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name_str.starts_with('.') {
            continue;
        }
        let ft = entry.file_type().map_err(|e| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed to stat entry in {}: {e}", dir.display()),
            )
        })?;
        if ft.is_dir() && !ft.is_symlink() {
            let sub = entry.path();
            prune_empty_subdirs(&sub)?;
            let is_empty = fs::read_dir(&sub)
                .map(|mut rd| rd.next().is_none())
                .unwrap_or(false);
            if is_empty {
                let _ = fs::remove_dir(&sub);
            }
        }
    }
    Ok(())
}

/// The managed files on disk. An account or reseller the restore keeps keeps its settings and
/// preferences; one it removes loses its whole folder.
fn collect_existing_managed_rel_paths(
    root: &Path,
    kept_accounts: &BTreeSet<&str>,
    kept_resellers: &BTreeSet<&str>,
) -> Result<BTreeSet<String>> {
    let mut existing = BTreeSet::new();
    if root.join(crate::paths::UID_ALLOCATOR_FILE).exists() {
        existing.insert(crate::paths::UID_ALLOCATOR_FILE.to_owned());
    }
    let mut server_files = BTreeSet::new();
    collect_recursive_json_rel_paths(
        root,
        &root.join(crate::paths::SERVER_DIR),
        &mut server_files,
    )?;
    existing.extend(
        server_files
            .into_iter()
            .filter(|rel| crate::paths::is_generation_managed_server_file(rel)),
    );
    let mut reseller_files = BTreeSet::new();
    collect_recursive_json_rel_paths(
        root,
        &root.join(crate::paths::RESELLERS_DIR),
        &mut reseller_files,
    )?;
    existing.extend(reseller_files.into_iter().filter(|rel| {
        crate::paths::is_generation_managed_reseller_file(rel)
            || !crate::paths::reseller_of(rel).is_some_and(|u| kept_resellers.contains(u))
    }));
    let mut account_files = BTreeSet::new();
    collect_recursive_json_rel_paths(
        root,
        &root.join(crate::paths::ACCOUNTS_DIR),
        &mut account_files,
    )?;
    existing.extend(account_files.into_iter().filter(|rel| {
        crate::paths::is_generation_managed_account_file(rel)
            || !crate::paths::account_of(rel).is_some_and(|u| kept_accounts.contains(u))
    }));
    Ok(existing)
}

/// Restores a validated desired-state snapshot transactionally under the
/// writer lease lock, recording a write intent journal for crash recovery and
/// returning the committed revision number.
pub fn restore_snapshot_with_lock(
    lock: &WriterLock,
    root: &Path,
    snapshot: &StateSnapshot,
    opts: &MutationOptions,
) -> Result<u64> {
    let validated = validate_snapshot(snapshot)?;

    let mut lease = lock.acquire()?;
    lease.assert_fencing_token(opts.fencing_token)?;
    if let Some(expected_rev) = opts.expected_revision
        && lease.initial_authority().revision != expected_rev
    {
        return Err(conflict(format!(
            "state revision conflict: expected {expected_rev}, current {}",
            lease.initial_authority().revision
        )));
    }

    if validated.accounts.iter().any(|a| a.trash.is_some()) {
        return Err(conflict("snapshot contains accounts in the trash"));
    }
    let current_uids: Option<UidAllocatorState> =
        read_json_if_exists(&root.join(crate::paths::UID_ALLOCATOR_FILE))?;
    let entries = restore_entries_for_snapshot(&validated, current_uids.as_ref())?;

    let target_set: BTreeSet<String> = entries.iter().map(|e| e.rel_path.clone()).collect();
    let kept_accounts: BTreeSet<&str> = target_set
        .iter()
        .filter_map(|rel| {
            crate::paths::account_of(rel).filter(|u| *rel == crate::paths::account_file(u))
        })
        .collect();
    let kept_resellers: BTreeSet<&str> = target_set
        .iter()
        .filter_map(|rel| {
            crate::paths::reseller_of(rel).filter(|u| *rel == crate::paths::reseller_file(u))
        })
        .collect();
    let existing = collect_existing_managed_rel_paths(root, &kept_accounts, &kept_resellers)?;

    let mut created_rel = Vec::new();
    let mut backup_rel = Vec::new();
    for rel in &target_set {
        if existing.contains(rel) {
            backup_rel.push(rel.clone());
        } else {
            created_rel.push(rel.clone());
        }
    }
    let to_remove: Vec<String> = existing.difference(&target_set).cloned().collect();
    for rel in &to_remove {
        backup_rel.push(rel.clone());
    }

    let backup_refs: Vec<&str> = backup_rel.iter().map(String::as_str).collect();
    lease.record_intent("restore-snapshot", created_rel, &backup_refs)?;

    for entry in &entries {
        let target_path = confined_state_path(root, &entry.rel_path)?;
        if let Err(err) = lease.write_state_json(&target_path, &entry.value, entry.mode) {
            let _ = lease.rollback_intent();
            return Err(err);
        }
    }

    for rel in &to_remove {
        let target_path = confined_state_path(root, rel)?;
        if let Err(err) = lease.remove_state_path(&target_path) {
            let _ = lease.rollback_intent();
            return Err(err);
        }
    }

    let explicit_rev = validated
        .revision
        .filter(|&r| r > lease.initial_authority().revision);
    let authority = lease.commit_authority(true, explicit_rev, BTreeMap::new(), BTreeMap::new())?;
    for scope in [
        crate::paths::SERVER_DIR,
        crate::paths::RESELLERS_DIR,
        crate::paths::ACCOUNTS_DIR,
    ] {
        let _ = prune_empty_subdirs(&root.join(scope));
    }
    lease.release()?;
    Ok(authority.revision)
}
