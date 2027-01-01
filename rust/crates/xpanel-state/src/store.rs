//! Complete desired-state JSON store implementing `DesiredStateStore` and
//! repository APIs for accounts, domains, plans, resellers, mail, databases,
//! DNS, SSL certificates, server settings, firewall, IP pool, panel branding,
//! access gate, sign-in policy, external auth, team files, and generations.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use nix::unistd::{Group, Uid, User};
use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;
use xpanel_core::cron::cron_to_on_calendar;
use xpanel_core::domain_names::{NameClash, NameOwners, name_clash};
use xpanel_core::validation::{MAX_UPLOAD_MB, UPLOAD_SIZE_DIRECTIVES, assert_db_privileges};
use xpanel_core::{Account, AccountStatus, DomainKind, ErrorCode, Id, Limit, Result, XpanelError};

use crate::atomic::{
    atomic_remove, atomic_write_bytes, confined_state_path, ensure_state_dir, list_json_files,
    list_subdirs, now_iso_utc, parse_iso_utc, read_json_if_exists, read_json_value_if_exists,
    sha256_hex,
};
use crate::domain_forwards::{DOMAIN_FORWARDS_FILE, parse_forwards};
use crate::generation::{
    detect_config_drift, list_generation_ids, parse_generation_id, read_applied_generation,
    read_drift_report, read_generation_manifest, read_validated_generation_snapshot,
    record_applied_generation, removed_accounts, restore_snapshot_with_lock, save_drift_report,
    save_generation_manifest, save_generation_snapshot,
};
use crate::lock::{FileWriterLease, WriterLock, WriterLockOptions};
use crate::paths::{self, AccountSetting, MAIL_ROUTES_FILE, Scope};
use crate::server_settings::ServerSettingsStore;
use crate::types::{
    AccountFilter, AccountLimits, AccountPatch, AppliedGenerationState, AttackMode, BrandingAsset,
    BrandingAssetKind, ConfigDriftReport, CronJobState, Database, DatabaseEngine, DatabaseGrant,
    DatabaseUser, DnsRecord, DnsRecordType, DnsZoneState, Domain, DomainCustomConfig, DomainMove,
    DomainPatch, ExternalAuthFile, FeatureList, FeatureListPatch, GenerationManifest, IpRole,
    Ipv6Range, MailIpConfig, MailRoutingState, NewAccount, NewCertificate, NewDatabaseUser,
    NewDomain, NewDomainCustomConfig, NewFeatureList, NewPlan, NewReseller, NewServiceUser,
    PanelBrandingFields, PanelBrandingRecord, PanelBrandingView, PanelGatePolicy,
    PanelSettingsFields, PanelSettingsRecord, PanelSettingsView, PanelTemporaryLogins, Plan,
    PlanPatch, PostgresqlUser, PrimaryRename, Reseller, ResellerAclList, ResellerPatch,
    ResellerUsage, SecCompilerAccessPolicy, SecFloodPolicy, SecPanelAccessPolicy, SecRecord,
    SecWafPolicy, SecWafSites, ServerIpEntry, ServerSettings, ServerWebSettings, ServiceUser,
    ServiceUserPatch, SignInPolicy, SignInPolicyRecord, SignInPolicyView, SnapshotSchedule,
    StateSnapshot, StoredAccount, StoredCertificate, StoredDatabaseUser, StoredFirewallState,
    StoredPostgresqlUser, StoredReseller, StoredResellerOversell, StoredServerSettings,
    StoredServiceUser, TeamFile, UidAllocation, UidAllocatorState, WebExtrasConfig,
};
use crate::validate::{
    MARIADB_EVENT_SCHEDULER, MAX_ACCOUNT_UID, MIN_ACCOUNT_UID, assert_cap_available,
    assert_db_auth, assert_db_name_owned, assert_domain_change, assert_email, assert_id,
    assert_line, assert_mariadb_name, assert_mariadb_user_name, assert_name,
    assert_postgresql_role_name, assert_postgresql_verifier, assert_service_hash,
    assert_service_user_in_plan, assert_sha256_hex, checksum_state_tree, db_user_name,
    effective_plan, format_short_reference, mariadb_name_keeps, panel_config_revision,
    parse_service_login, refuse_server_upload_sizes, reseller_policy, sum_limits,
    validate_account_file, validate_attack_mode, validate_certificate_file, validate_cron_job,
    validate_database_file, validate_database_user_file, validate_dns_zone_file,
    validate_domain_custom_config, validate_domain_file, validate_domain_name,
    validate_feature_keys, validate_feature_list, validate_ip_pool, validate_ipv6_ranges,
    validate_mail_ip_config, validate_new_plan, validate_panel_branding_fields,
    validate_panel_branding_record, validate_panel_gate_policy, validate_panel_settings_fields,
    validate_panel_settings_record, validate_panel_temporary_logins, validate_plan,
    validate_postgresql_database_file, validate_postgresql_user_file, validate_reseller_acl_list,
    validate_sec_compiler_access_policy, validate_sec_panel_access_policy, validate_sec_record,
    validate_sec_waf_policy, validate_sec_waf_sites, validate_server_settings,
    validate_service_user_file, validate_sign_in_policy, validate_stored_firewall_state,
    validate_stored_flood_policy, validate_stored_reseller, validate_stored_server,
    validate_uid_allocator, validate_username,
};
use crate::{
    DesiredStateStore, MutationOptions, StateAuthorityMetadata, StateStoreConfig, WriterLease,
};

/// Beside the lasting settings: the attack mode ends by itself.
const ATTACK_MODE_FILE: &str = "attack-mode.json";

fn validation(msg: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, msg)
}

fn not_found(msg: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::NotFound, msg)
}

fn conflict(msg: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::Conflict, msg)
}

fn forbidden(msg: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::Forbidden, msg)
}

/// The names a refusal lists, the first of them when there are many; `None` when there is none.
fn named<'a>(names: impl Iterator<Item = &'a str>) -> Option<String> {
    const NAMED: usize = 10;
    let names: Vec<&str> = names.collect();
    let (shown, more) = names.split_at(names.len().min(NAMED));
    let more = if more.is_empty() {
        String::new()
    } else {
        format!(" +{}", more.len())
    };
    (!shown.is_empty()).then(|| format!("{}{more}", shown.join(", ")))
}

/// Refuses the name of a system user or group the server has already: with an account of that name
/// and another uid the host refuses every later change.
pub(crate) fn assert_no_system_user(username: &str) -> Result<()> {
    if matches!(User::from_name(username), Ok(Some(_)))
        || matches!(Group::from_name(username), Ok(Some(_)))
    {
        return Err(already_exists(format!(
            "this server already has a system user or group named \"{username}\"; choose another username"
        )));
    }
    Ok(())
}

fn already_exists(msg: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::Conflict, msg)
}

/// No list shows a domain of an account in the Trash, so the refusal says where the name is.
fn domain_taken(name: &str, account_id: &str, accounts: &[StoredAccount]) -> XpanelError {
    let trashed = accounts
        .iter()
        .any(|a| a.id == account_id && a.trash.is_some());
    already_exists(if trashed {
        format!(
            "domain \"{name}\" belongs to an account in the Trash; restore that account or delete it permanently first"
        )
    } else {
        format!("domain \"{name}\" already exists")
    })
}

/// Accounts that keep a plan or a reseller from being deleted, by name.
enum Holders {
    Live(String),
    /// Only accounts in the Trash are left, which no list shows.
    Trashed(String),
}

impl Holders {
    fn of(accounts: &[StoredAccount]) -> Option<Self> {
        let names = |trashed: bool| {
            let held = accounts.iter().filter(|a| a.trash.is_some() == trashed);
            named(held.map(|a| a.username.as_str()))
        };
        names(false)
            .map(Self::Live)
            .or_else(|| names(true).map(Self::Trashed))
    }
}

pub(crate) fn new_id() -> Id {
    Uuid::new_v4().to_string()
}

/// Refuses what a change takes more than the reseller's totals leave over what it has allocated
/// already. The totals it may oversell are held to real use, which the API reads from the host.
fn assert_reseller_totals(
    reseller: &Reseller,
    allocated: &ResellerUsage,
    taken: &ResellerUsage,
) -> Result<()> {
    if taken.accounts > 0 {
        assert_cap_available(
            reseller.max_accounts,
            allocated.accounts as u64,
            taken.accounts as u64,
            "reseller accounts",
        )?;
    }
    let may_oversell = reseller.may_oversell();
    for (oversold, total, allocated, taken, what) in [
        (
            may_oversell.disk,
            reseller.total_disk_mb,
            allocated.disk_mb,
            taken.disk_mb,
            "disk",
        ),
        (
            may_oversell.bandwidth,
            reseller.total_bandwidth_mb,
            allocated.bandwidth_mb,
            taken.bandwidth_mb,
            "bandwidth",
        ),
    ] {
        if oversold || total.is_unlimited() || taken == Limit::Bounded(0) {
            continue;
        }
        let (Limit::Bounded(allocated), Limit::Bounded(taken)) = (allocated, taken) else {
            return Err(XpanelError::new(
                ErrorCode::LimitExceeded,
                format!(
                    "an unlimited {what} plan cannot fit a finite reseller {what} total while overselling is off"
                ),
            ));
        };
        assert_cap_available(total, allocated, taken, &format!("reseller {what}"))?;
    }
    Ok(())
}

fn safe_rel_segment(raw: &str, field: &str) -> Result<String> {
    if raw.is_empty()
        || raw == "."
        || raw == ".."
        || raw.contains("..")
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(validation(format!("invalid {field}: \"{raw}\"")));
    }
    Ok(raw.to_owned())
}

/// The state files under `dir`, by their path under `root`. What lies in the folders beside the
/// transfer records is no state and is not looked at.
pub(crate) fn collect_rel_files_in_dir(
    root: &Path,
    dir: &Path,
    out: &mut Vec<String>,
) -> Result<()> {
    let entries = match std::fs::read_dir(dir) {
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
        if !ft.is_file() && dir == root.join(paths::TRANSFERS_DIR) {
            continue;
        }
        if ft.is_symlink() {
            return Err(validation(format!(
                "state directory contains symbolic link {}",
                entry.path().display()
            )));
        }
        let path = entry.path();
        if ft.is_dir() {
            collect_rel_files_in_dir(root, &path, out)?;
        } else if ft.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct StateStore {
    config: StateStoreConfig,
    lock: WriterLock,
    server_settings: ServerSettingsStore,
    live: bool,
}

/// While the administrator holds a suspension locked, only the administrator changes or lifts it.
fn assert_suspension_open(account: &StoredAccount, opts: &MutationOptions) -> Result<()> {
    if account.suspend_locked == Some(true) && !opts.by_administrator {
        return Err(forbidden(
            "the administrator locked this suspension; only the server administrator can change it",
        ));
    }
    Ok(())
}

impl StateStore {
    pub fn new(config: StateStoreConfig) -> Self {
        let lock = WriterLock::new(
            &config.root,
            WriterLockOptions {
                acquire_timeout_ms: 15_000,
                retry_interval_ms: 25,
                state_gid: config.state_gid,
            },
        );
        let server_settings = ServerSettingsStore::new(lock.clone());
        Self {
            config,
            lock,
            server_settings,
            live: false,
        }
    }

    /// The same state without the accounts in the Trash and everything they own: what every list,
    /// picker, count and total reads. It is read-only, because a change must see the names, uids
    /// and addresses a trashed account still holds.
    pub fn live(&self) -> Self {
        Self {
            live: true,
            ..self.clone()
        }
    }

    pub fn from_root(root: impl Into<PathBuf>) -> Self {
        Self::new(StateStoreConfig {
            root: root.into(),
            state_gid: None,
        })
    }

    pub fn config(&self) -> &StateStoreConfig {
        &self.config
    }

    pub fn root(&self) -> &Path {
        &self.config.root
    }

    pub fn state_gid(&self) -> Option<u32> {
        self.config.state_gid
    }

    pub fn acquire_writer_lease(&self) -> Result<FileWriterLease> {
        self.lock.acquire()
    }

    pub fn server_settings(&self) -> &ServerSettingsStore {
        &self.server_settings
    }

    pub fn authority(&self) -> Result<StateAuthorityMetadata> {
        self.lock.read_authority()
    }

    pub fn allocate_reference(
        &self,
        kind: &str,
        entity_id: Option<&str>,
        opts: &MutationOptions,
    ) -> Result<String> {
        self.lock.allocate_reference(kind, entity_id, opts)
    }

    pub fn get_allocated_reference(&self, kind: &str, entity_id: &str) -> Result<Option<String>> {
        self.lock.get_allocated_reference(kind, entity_id)
    }

    pub fn format_short_reference(kind: &str, sequence: u64) -> Result<String> {
        format_short_reference(kind, sequence)
    }

    pub fn read_json<T: DeserializeOwned>(&self, rel_path: &str) -> Result<Option<T>> {
        let path = confined_state_path(&self.config.root, rel_path)?;
        read_json_if_exists(&path)
    }

    pub fn read_json_value(&self, rel_path: &str) -> Result<Option<serde_json::Value>> {
        let path = confined_state_path(&self.config.root, rel_path)?;
        read_json_value_if_exists(&path)
    }

    pub fn write_json<T: Serialize>(
        &self,
        rel_path: &str,
        value: &T,
        mode: u32,
        opts: &MutationOptions,
    ) -> Result<StateAuthorityMetadata> {
        let clean_rel = rel_path.trim_start_matches('/').to_owned();
        self.run_locked_mutation_value("write-json", opts, |lease| {
            let target = confined_state_path(&self.config.root, rel_path)?;
            if target.exists() {
                lease.record_intent("write-json", Vec::new(), &[clean_rel.as_str()])?;
            } else {
                lease.record_intent("write-json", vec![clean_rel.clone()], &[])?;
            }
            if let Err(err) = lease.write_state_json(&target, value, mode) {
                let _ = lease.rollback_intent();
                return Err(err);
            }
            Ok(())
        })
    }

    pub fn remove_path(
        &self,
        rel_path: &str,
        opts: &MutationOptions,
    ) -> Result<StateAuthorityMetadata> {
        let clean_rel = rel_path.trim_start_matches('/').to_owned();
        self.run_locked_mutation_value("remove-path", opts, |lease| {
            let target = confined_state_path(&self.config.root, rel_path)?;
            if target.exists() {
                lease.record_intent("remove-path", Vec::new(), &[clean_rel.as_str()])?;
                if let Err(err) = lease.remove_state_path(&target) {
                    let _ = lease.rollback_intent();
                    return Err(err);
                }
            }
            Ok(())
        })
    }

    /// Writes a settings file that changes on its own, outside generation snapshots (an
    /// account setting, a preference), under the writer lease without moving the revision.
    pub fn write_setting_json<T: Serialize>(
        &self,
        rel_path: &str,
        value: &T,
        mode: u32,
    ) -> Result<()> {
        crate::lock::write_setting(&self.lock, rel_path, value, mode)
    }

    pub fn remove_setting(&self, rel_path: &str) -> Result<()> {
        crate::lock::remove_setting(&self.lock, rel_path)
    }

    /// The file of an account's setting, by account id; `None` when no such account exists.
    pub fn account_setting_path(
        &self,
        account_id: &str,
        setting: crate::paths::AccountSetting,
    ) -> Result<Option<String>> {
        Ok(self
            .get_account_by_id(account_id)?
            .map(|acc| crate::paths::account_setting(&acc.username, setting)))
    }

    /// An account's saved setting; `None` when nothing is saved or no such account exists.
    pub fn read_account_setting<T: DeserializeOwned>(
        &self,
        account_id: &str,
        setting: crate::paths::AccountSetting,
    ) -> Result<Option<T>> {
        match self.account_setting_path(account_id, setting)? {
            Some(rel) => self.read_json(&rel),
            None => Ok(None),
        }
    }

    pub fn write_account_setting<T: Serialize>(
        &self,
        account_id: &str,
        setting: crate::paths::AccountSetting,
        value: &T,
    ) -> Result<()> {
        let rel = self
            .account_setting_path(account_id, setting)?
            .ok_or_else(|| not_found("account not found"))?;
        self.write_setting_json(&rel, value, 0o600)
    }

    /// Every saved `setting` with the id of the account it belongs to.
    pub fn account_settings(
        &self,
        setting: crate::paths::AccountSetting,
    ) -> Result<Vec<(String, serde_json::Value)>> {
        let mut out = Vec::new();
        for acc in self.list_stored_accounts(None)? {
            let rel = crate::paths::account_setting(&acc.username, setting);
            if let Some(saved) = self.read_json_value(&rel)? {
                out.push((acc.id, saved));
            }
        }
        Ok(out)
    }

    fn run_locked_mutation<F, T>(
        &self,
        _op: &str,
        opts: &MutationOptions,
        f: F,
    ) -> Result<(T, StateAuthorityMetadata)>
    where
        F: FnOnce(&mut FileWriterLease) -> Result<T>,
    {
        if self.live {
            return Err(XpanelError::new(
                ErrorCode::PreconditionFailed,
                "the view without the Trash is read-only",
            ));
        }
        let mut lease = self.lock.acquire()?;
        lease.assert_fencing_token(opts.fencing_token)?;
        if let Some(expected) = opts.expected_revision
            && lease.initial_authority().revision != expected
        {
            return Err(conflict(format!(
                "state revision conflict: expected {expected}, current {}",
                lease.initial_authority().revision
            )));
        }
        let result = match f(&mut lease) {
            Ok(v) => v,
            Err(e) => {
                let _ = lease.rollback_intent();
                return Err(e);
            }
        };
        let authority = lease.commit_authority(true, None, BTreeMap::new(), BTreeMap::new())?;
        lease.release()?;
        Ok((result, authority))
    }

    pub(crate) fn run_locked_mutation_value<F>(
        &self,
        op: &str,
        opts: &MutationOptions,
        f: F,
    ) -> Result<StateAuthorityMetadata>
    where
        F: FnOnce(&mut FileWriterLease) -> Result<()>,
    {
        let ((), auth) = self.run_locked_mutation(op, opts, f)?;
        Ok(auth)
    }

    /// Loopback ports no site may proxy to on this server.
    fn reserved_loopback_ports(&self) -> Result<BTreeSet<u16>> {
        let of_settings = self.get_server_settings()?.map_or([0; 4], |s| {
            let s = s.settings;
            [s.backend_port, s.backend_tls_port, s.panel_port, s.ssh_port]
        });
        Ok(xpanel_os::validate::reserved_loopback_ports(of_settings))
    }

    pub(crate) fn path_for(&self, rel: &str) -> Result<PathBuf> {
        confined_state_path(&self.config.root, rel)
    }

    /// The usernames of every reseller folder.
    fn reseller_folders(&self) -> Result<Vec<String>> {
        list_subdirs(&self.path_for(paths::RESELLERS_DIR)?)
    }

    /// `rel(scope)` for the server scope and each reseller folder: where plans and feature
    /// lists live.
    fn catalog_rels(&self, rel: impl Fn(Scope) -> String) -> Result<Vec<String>> {
        let mut out = vec![rel(Scope::Server)];
        for username in self.reseller_folders()? {
            out.push(rel(Scope::Reseller(&username)));
        }
        Ok(out)
    }

    /// `rel(scope)` for the server scope and each account folder: where zones and certificates
    /// live.
    fn holding_rels(&self, rel: impl Fn(Scope) -> String) -> Result<Vec<String>> {
        let mut out = vec![rel(Scope::Server)];
        for username in self.account_folders()? {
            out.push(rel(Scope::Account(&username)));
        }
        Ok(out)
    }

    /// The usernames of every account folder.
    fn account_folders(&self) -> Result<Vec<String>> {
        if self.live {
            let accounts = self.list_stored_accounts(None)?;
            return Ok(accounts.into_iter().map(|a| a.username).collect());
        }
        list_subdirs(&self.path_for(paths::ACCOUNTS_DIR)?)
    }

    /// The first of `rels` that exists on disk.
    fn existing_rel(&self, rels: Vec<String>) -> Result<Option<String>> {
        for rel in rels {
            if self.path_for(&rel)?.exists() {
                return Ok(Some(rel));
            }
        }
        Ok(None)
    }

    /// The file of the zone `name`, wherever its owner keeps it.
    pub(crate) fn zone_file(&self, name: &str) -> Result<String> {
        self.existing_rel(self.holding_rels(|s| paths::zone(s, name))?)?
            .ok_or_else(|| not_found(format!("state entry not found: zone {name}")))
    }

    /// The file of the certificate `id`, wherever its owner keeps it.
    pub(crate) fn certificate_file(&self, id: &str) -> Result<String> {
        self.existing_rel(self.holding_rels(|s| paths::certificate(s, id))?)?
            .ok_or_else(|| not_found("certificate not found"))
    }

    /// `rel` in the folder of a plan's or feature list's owner: root's server scope, or the
    /// folder of the reseller `owner_id`.
    fn owner_rel(&self, owner_id: Option<&str>, rel: impl Fn(Scope) -> String) -> Result<String> {
        let Some(id) = owner_id else {
            return Ok(rel(Scope::Server));
        };
        let reseller = self
            .list_stored_resellers()?
            .into_iter()
            .find(|r| r.id == id)
            .ok_or_else(|| not_found("reseller not found"))?;
        Ok(rel(Scope::Reseller(&reseller.username)))
    }

    /// `rel` in the folder of a zone's or certificate's account, or the server scope when no
    /// account owns it.
    fn holder_rel(
        &self,
        account_id: Option<&str>,
        rel: impl Fn(Scope) -> String,
    ) -> Result<String> {
        let Some(id) = account_id else {
            return Ok(rel(Scope::Server));
        };
        let acc = self
            .get_account_by_id(id)?
            .ok_or_else(|| not_found("account not found"))?;
        Ok(rel(Scope::Account(&acc.username)))
    }

    /// Writes `value` at `rel` and removes the file it replaces at `previous` (its owner
    /// changed), as one journaled mutation.
    fn write_moved_entity<T: Serialize>(
        &self,
        op: &str,
        rel: &str,
        previous: Option<&str>,
        value: &T,
        opts: &MutationOptions,
    ) -> Result<()> {
        let stale = previous.filter(|p| *p != rel);
        self.run_locked_mutation_value(op, opts, |lease| {
            let target = self.path_for(rel)?;
            let mut created = Vec::new();
            let mut backups = Vec::new();
            if target.exists() {
                backups.push(rel);
            } else {
                created.push(rel.to_owned());
            }
            backups.extend(stale);
            lease.record_intent(op, created, &backups)?;
            let result = lease
                .write_state_json(&target, value, 0o600)
                .and_then(|()| {
                    stale.map_or(Ok(()), |p| {
                        self.path_for(p)
                            .and_then(|path| lease.remove_state_path(&path))
                            .map(|_| ())
                    })
                });
            if let Err(err) = result {
                let _ = lease.rollback_intent();
                return Err(err);
            }
            Ok(())
        })?;
        Ok(())
    }

    fn read_collections<T: DeserializeOwned>(&self, dirs: Vec<String>) -> Result<Vec<T>> {
        let mut items = Vec::new();
        for dir in dirs {
            items.extend(self.read_collection(&dir)?);
        }
        Ok(items)
    }

    fn read_collection<T: DeserializeOwned>(&self, sub_dir: &str) -> Result<Vec<T>> {
        let dir = self.path_for(sub_dir)?;
        let files = list_json_files(&dir)?;
        let mut items = Vec::with_capacity(files.len());
        for p in files {
            if let Some(v) = read_json_if_exists::<T>(&p)? {
                items.push(v);
            }
        }
        Ok(items)
    }

    fn write_entity_locked<T: Serialize>(
        lease: &mut FileWriterLease,
        root: &Path,
        op: &str,
        rel: &str,
        data: &T,
        mode: u32,
    ) -> Result<()> {
        let target = confined_state_path(root, rel)?;
        let existed = target.exists();
        if existed {
            lease.record_intent(op, Vec::new(), &[rel])?;
        } else {
            lease.record_intent(op, vec![rel.to_owned()], &[])?;
        }
        if let Err(err) = lease.write_state_json(&target, data, mode) {
            let _ = lease.rollback_intent();
            return Err(err);
        }
        Ok(())
    }

    fn remove_entity_locked(
        lease: &mut FileWriterLease,
        root: &Path,
        op: &str,
        rel: &str,
    ) -> Result<()> {
        let target = confined_state_path(root, rel)?;
        if !target.exists() {
            return Err(not_found(format!("state entry not found: {rel}")));
        }
        lease.record_intent(op, Vec::new(), &[rel])?;
        if let Err(err) = lease.remove_state_path(&target) {
            let _ = lease.rollback_intent();
            return Err(err);
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Snapshot & Generation Lifecycle
    // -----------------------------------------------------------------------

    pub fn read_snapshot(&self) -> Result<StateSnapshot> {
        let authority = self.lock.read_authority()?;
        let server = self.get_server_settings()?;
        let firewall = self.get_firewall_state()?;
        let uid_allocator = self.get_uid_allocator()?;
        let feature_lists = self.list_feature_lists(None)?;
        let plans = self.list_plans(None)?;
        let resellers = self.list_stored_resellers()?;
        let accounts = self.list_stored_accounts(None)?;
        let domains = self.list_domains(None)?;
        let service_users = self.list_stored_service_users(None)?;
        let databases = self.list_databases(None)?;
        let database_users = self.list_stored_database_users(None)?;
        let certificates = self.list_certificates(None)?;
        let zones = self.list_zones(None)?;
        let cron_jobs = self.list_cron_jobs(None)?;

        let custom_cfgs = self.list_domain_custom_configs(None)?;
        let domain_custom_configs = if custom_cfgs.is_empty() {
            None
        } else {
            Some(custom_cfgs)
        };

        let pool = self.get_ip_pool()?;
        let ip_pool = if pool.is_empty() { None } else { Some(pool) };
        let ranges = self.get_ipv6_ranges()?;
        let ipv6_ranges = if ranges.is_empty() {
            None
        } else {
            Some(ranges)
        };
        let acls = self.list_reseller_acl_lists()?;
        let acl_lists = if acls.is_empty() { None } else { Some(acls) };
        let mail_ip_config = self.get_mail_ip_config()?;
        let mail_routing = self.get_mail_routing()?;
        let pg_dbs = self.list_postgresql_databases(None)?;
        let pg_users = self.list_stored_postgresql_users(None)?;
        let postgresql_databases = if pg_users.is_empty() {
            None
        } else {
            Some(pg_dbs)
        };
        let postgresql_users = if pg_users.is_empty() {
            None
        } else {
            Some(pg_users)
        };

        let mut snapshot = StateSnapshot {
            checksum: String::new(),
            revision: Some(authority.revision),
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
            mail_routing,
            postgresql_databases,
            postgresql_users,
        };
        snapshot.checksum = checksum_state_tree(&snapshot);
        Ok(snapshot)
    }

    pub fn snapshot_generation_u64(&self, generation_id: u64) -> Result<StateSnapshot> {
        let snapshot = self.read_snapshot()?;
        save_generation_snapshot(
            &self.config.root,
            generation_id,
            &snapshot,
            self.config.state_gid,
        )?;
        Ok(snapshot)
    }

    pub fn rollback_generation_u64(
        &self,
        generation_id: u64,
        opts: &MutationOptions,
    ) -> Result<u64> {
        let snapshot = read_validated_generation_snapshot(&self.config.root, generation_id)
            .map_err(|e| match e.code {
                // A copy an earlier release saved lacks fields of its records.
                ErrorCode::Validation => {
                    conflict("this generation does not hold every setting and cannot be restored")
                }
                _ => e,
            })?
            .ok_or_else(|| not_found("generation snapshot not found"))?;
        // The home, the system user and the databases of an account go by its name of today.
        let now = self.list_stored_accounts(None)?;
        if let Some((then, now)) = snapshot.accounts.iter().find_map(|a| {
            let now = now.iter().find(|n| n.id == a.id)?;
            (now.username != a.username).then_some((&a.username, &now.username))
        }) {
            return Err(conflict(format!(
                "in this generation the account {now} has its earlier user name {then}; give it that name back first"
            )));
        }
        restore_snapshot_with_lock(&self.lock, &self.config.root, &snapshot, opts)
    }

    /// The mail routing an applied generation carried. Only this field is read, so a copy that
    /// an earlier release saved without every setting still answers.
    pub fn read_generation_mail_routing(
        &self,
        generation_id: u64,
    ) -> Result<Option<MailRoutingState>> {
        let path = crate::generation::generation_snapshot_path(&self.config.root, generation_id)?;
        let Some(raw) = read_json_value_if_exists(&path)? else {
            return Ok(None);
        };
        let routing = raw.get("mailRouting").cloned().unwrap_or_default();
        let parsed: Option<MailRoutingState> = serde_json::from_value(routing).map_err(|e| {
            XpanelError::new(
                ErrorCode::Validation,
                format!("generation {generation_id} carries unreadable mail routing: {e}"),
            )
        })?;
        Ok(Some(parsed.unwrap_or_default()))
    }

    pub fn read_validated_generation_snapshot(
        &self,
        generation_id: u64,
    ) -> Result<Option<StateSnapshot>> {
        read_validated_generation_snapshot(&self.config.root, generation_id)
    }

    pub fn list_generation_ids(&self) -> Result<Vec<u64>> {
        list_generation_ids(&self.config.root)
    }

    pub fn read_applied_generation(&self) -> Result<Option<AppliedGenerationState>> {
        read_applied_generation(&self.config.root)
    }

    pub fn record_applied_generation(&self, applied: &AppliedGenerationState) -> Result<()> {
        record_applied_generation(&self.config.root, applied, self.config.state_gid)
    }

    pub fn save_generation_manifest(&self, manifest: &GenerationManifest) -> Result<()> {
        save_generation_manifest(&self.config.root, manifest, self.config.state_gid)
    }

    pub fn read_generation_manifest(
        &self,
        generation_id: u64,
    ) -> Result<Option<GenerationManifest>> {
        read_generation_manifest(&self.config.root, generation_id)
    }

    pub fn detect_config_drift(&self) -> Result<ConfigDriftReport> {
        detect_config_drift(&self.config.root)
    }

    pub fn save_drift_report(&self, report: &ConfigDriftReport) -> Result<()> {
        save_drift_report(&self.config.root, report, self.config.state_gid)
    }

    pub fn read_drift_report(&self) -> Result<Option<ConfigDriftReport>> {
        read_drift_report(&self.config.root)
    }

    // -----------------------------------------------------------------------
    // Server Settings
    // -----------------------------------------------------------------------

    pub fn get_server_settings(&self) -> Result<Option<StoredServerSettings>> {
        let Some(raw) = self.read_json::<StoredServerSettings>(&crate::paths::server_record(
            crate::paths::ServerRecord::Settings,
        ))?
        else {
            return Ok(None);
        };
        Ok(Some(validate_stored_server(&raw)?))
    }

    pub fn save_server_settings(
        &self,
        settings: &ServerSettings,
        setup_completed_at: Option<String>,
        opts: &MutationOptions,
    ) -> Result<StoredServerSettings> {
        let valid_settings = validate_server_settings(settings, false)?;
        let existing = self.get_server_settings()?;
        if existing.as_ref().map(|e| &e.settings.php_ini) != Some(&valid_settings.php_ini) {
            for ini in valid_settings.php_ini.iter().flat_map(BTreeMap::values) {
                refuse_server_upload_sizes(ini)?;
            }
        }
        let completed_at = match setup_completed_at {
            Some(ts) => Some(parse_iso_utc(&ts, "setupCompletedAt")?),
            None => existing.and_then(|e| e.setup_completed_at),
        };
        let stored = StoredServerSettings {
            settings: valid_settings,
            setup_completed_at: completed_at,
            updated_at: now_iso_utc(),
        };
        let (res, _) = self.run_locked_mutation("save-server-settings", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "save-server-settings",
                &crate::paths::server_record(crate::paths::ServerRecord::Settings),
                &stored,
                0o600,
            )?;
            Ok(stored.clone())
        })?;
        Ok(res)
    }

    pub fn mark_setup_completed(&self, opts: &MutationOptions) -> Result<StoredServerSettings> {
        let existing = self
            .get_server_settings()?
            .ok_or_else(|| not_found("server settings not initialized"))?;
        let now = now_iso_utc();
        let stored = StoredServerSettings {
            settings: existing.settings,
            setup_completed_at: Some(existing.setup_completed_at.unwrap_or_else(|| now.clone())),
            updated_at: now,
        };
        let (res, _) = self.run_locked_mutation("mark-setup-completed", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "mark-setup-completed",
                &crate::paths::server_record(crate::paths::ServerRecord::Settings),
                &stored,
                0o600,
            )?;
            Ok(stored.clone())
        })?;
        Ok(res)
    }

    // -----------------------------------------------------------------------
    // Feature Lists
    // -----------------------------------------------------------------------

    /// Cut over the server and reseller lists atomically before either host or API reads.
    /// Keep the originals, including retired controls with no corresponding permission.
    pub fn migrate_feature_lists(&self) -> Result<usize> {
        let revision = self.authority()?.revision;
        let lists: Vec<FeatureList> =
            self.read_collections(self.catalog_rels(paths::feature_lists_dir)?)?;
        let mut originals = Vec::new();
        let mut updates = Vec::new();
        for list in lists {
            let mut next = list.clone();
            next.disabled = crate::feature_list_move::account_keys(&list.disabled);
            let next = validate_feature_list(&next)?;
            if next.disabled == list.disabled {
                continue;
            }
            let rel = self.owner_rel(next.owner_id.as_deref(), |s| {
                paths::feature_list(s, &next.id)
            })?;
            let saved = read_json_if_exists::<FeatureList>(&self.path_for(&rel)?)?;
            if saved.as_ref() != Some(&list) {
                return Err(conflict("feature list changed during migration"));
            }
            originals.push(list);
            updates.push((rel, next));
        }
        if updates.is_empty() {
            return Ok(0);
        }
        let archive = paths::feature_list_backup(&Uuid::new_v4().to_string());
        let opts = MutationOptions {
            expected_revision: Some(revision),
            ..Default::default()
        };
        self.run_locked_mutation_value("migrate-feature-lists", &opts, |lease| {
            let prior: Vec<&str> = updates.iter().map(|(rel, _)| rel.as_str()).collect();
            lease.record_intent("migrate-feature-lists", vec![archive.clone()], &prior)?;
            lease.write_state_json(&self.path_for(&archive)?, &originals, 0o600)?;
            for (rel, next) in &updates {
                lease.write_state_json(&self.path_for(rel)?, next, 0o600)?;
            }
            Ok(())
        })?;
        Ok(updates.len())
    }

    /// A site's saved option `isolated` is `openBasedir`, PHP's name for the limit it sets. Returns
    /// how many sites had one.
    pub fn migrate_site_isolation(&self) -> Result<usize> {
        let revision = self.authority()?.revision;
        let mut updates = Vec::new();
        for username in self.account_folders()? {
            let dir = self.path_for(&paths::account_domains_dir(&username))?;
            for path in list_json_files(&dir)? {
                let Some(mut domain) = read_json_if_exists::<serde_json::Value>(&path)? else {
                    continue;
                };
                let site = domain.get_mut("site").and_then(|s| s.as_object_mut());
                if let Some((site, limited)) = site.and_then(|s| {
                    let limited = s.remove("isolated")?;
                    Some((s, limited))
                }) {
                    site.insert("openBasedir".to_owned(), limited);
                    updates.push((path, domain));
                }
            }
        }
        if updates.is_empty() {
            return Ok(0);
        }
        let opts = MutationOptions {
            expected_revision: Some(revision),
            ..Default::default()
        };
        self.run_locked_mutation_value("migrate-site-isolation", &opts, |lease| {
            let root = &self.config.root;
            let prior: Vec<&str> = updates
                .iter()
                .filter_map(|(path, _)| path.strip_prefix(root).ok()?.to_str())
                .collect();
            lease.record_intent("migrate-site-isolation", Vec::new(), &prior)?;
            for (path, domain) in &updates {
                lease.write_state_json(path, domain, 0o600)?;
            }
            Ok(())
        })?;
        Ok(updates.len())
    }

    /// The largest upload to a site is one setting, `clientMaxBodyMb` of the web server. nginx took
    /// it from the firewall's `maxBodyMb` before, so a saved one becomes the setting (no limit
    /// becomes the highest), and the server's php.ini values lose the two sizes PHP now takes from
    /// it. The replaced values stay in a backup. `default_web` completes a server that never saved
    /// its web server settings. A server that is not set up yet serves no site and has no settings
    /// to hold the value: it stays in the firewall's file until a later start finds them. Returns
    /// whether anything changed.
    pub fn migrate_upload_limit(&self, default_web: &ServerWebSettings) -> Result<bool> {
        let revision = self.authority()?.revision;
        let waf_rel = paths::server_file("sec-waf.json");
        let server_rel = paths::server_record(paths::ServerRecord::Settings);
        let mut waf: Option<serde_json::Value> = read_json_if_exists(&self.path_for(&waf_rel)?)?;
        let Some(mut server): Option<StoredServerSettings> =
            read_json_if_exists(&self.path_for(&server_rel)?)?
        else {
            return Ok(false);
        };

        let from_waf = waf
            .as_mut()
            .and_then(|w| w.pointer_mut("/policy")?.as_object_mut())
            .and_then(|policy| policy.remove("maxBodyMb"));
        let mut php_ini: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        for (version, ini) in server.settings.php_ini.iter_mut().flatten() {
            for key in UPLOAD_SIZE_DIRECTIVES {
                if let Some(value) = ini.remove(key) {
                    let values = php_ini.entry(version.clone()).or_default();
                    values.insert(key.to_owned(), value);
                }
            }
        }
        if from_waf.is_none() && php_ini.is_empty() {
            return Ok(false);
        }
        let waf = waf.filter(|_| from_waf.is_some());

        let replaced = serde_json::json!({
            "maxBodyMb": from_waf,
            "clientMaxBodyMb": server.settings.web.as_ref().map(|w| w.client_max_body_mb),
            "phpIni": php_ini,
        });
        if let Some(mb) = from_waf {
            let web = server
                .settings
                .web
                .get_or_insert_with(|| default_web.clone());
            web.client_max_body_mb = mb
                .as_u64()
                .filter(|mb| *mb > 0)
                .map_or(MAX_UPLOAD_MB, |mb| mb.min(MAX_UPLOAD_MB));
        }
        server.updated_at = now_iso_utc();
        let backup = paths::upload_limit_backup(&Uuid::new_v4().to_string());
        let opts = MutationOptions {
            expected_revision: Some(revision),
            ..Default::default()
        };
        self.run_locked_mutation_value("migrate-upload-limit", &opts, |lease| {
            let mut prior = vec![server_rel.as_str()];
            prior.extend(waf.is_some().then_some(waf_rel.as_str()));
            lease.record_intent("migrate-upload-limit", vec![backup.clone()], &prior)?;
            lease.write_state_json(&self.path_for(&backup)?, &replaced, 0o600)?;
            if let Some(waf) = &waf {
                lease.write_state_json(&self.path_for(&waf_rel)?, waf, 0o600)?;
            }
            lease.write_state_json(&self.path_for(&server_rel)?, &server, 0o600)
        })?;
        Ok(true)
    }

    pub fn list_feature_lists(&self, owner_id: Option<Option<&str>>) -> Result<Vec<FeatureList>> {
        let raw: Vec<FeatureList> =
            self.read_collections(self.catalog_rels(paths::feature_lists_dir)?)?;
        let mut out = Vec::new();
        for item in raw {
            let valid = validate_feature_list(&item)?;
            if let Some(filter_owner) = owner_id
                && valid.owner_id.as_deref() != filter_owner
            {
                continue;
            }
            out.push(valid);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        Ok(out)
    }

    pub fn get_feature_list(&self, id: &str) -> Result<Option<FeatureList>> {
        let valid_id = assert_id(id, "id")?;
        let Some(rel) =
            self.existing_rel(self.catalog_rels(|s| paths::feature_list(s, &valid_id))?)?
        else {
            return Ok(None);
        };
        let Some(raw) = self.read_json::<FeatureList>(&rel)? else {
            return Ok(None);
        };
        Ok(Some(validate_feature_list(&raw)?))
    }

    pub fn create_feature_list(
        &self,
        input: &NewFeatureList,
        opts: &MutationOptions,
    ) -> Result<FeatureList> {
        let fl = validate_feature_list(&FeatureList {
            id: new_id(),
            name: input.name.clone(),
            owner_id: input.owner_id.clone(),
            disabled: input.disabled.clone(),
        })?;
        let existing = self.list_feature_lists(None)?;
        if existing
            .iter()
            .any(|f| f.owner_id == fl.owner_id && f.name.eq_ignore_ascii_case(&fl.name))
        {
            return Err(already_exists(format!(
                "feature list \"{}\" already exists",
                fl.name
            )));
        }
        let rel = self.owner_rel(fl.owner_id.as_deref(), |s| paths::feature_list(s, &fl.id))?;
        let (res, _) = self.run_locked_mutation("create-feature-list", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "create-feature-list",
                &rel,
                &fl,
                0o600,
            )?;
            Ok(fl.clone())
        })?;
        Ok(res)
    }

    pub fn update_feature_list(
        &self,
        id: &str,
        patch: &FeatureListPatch,
        opts: &MutationOptions,
    ) -> Result<FeatureList> {
        let mut current = self
            .get_feature_list(id)?
            .ok_or_else(|| not_found("feature list not found"))?;
        if let Some(name) = &patch.name {
            current.name = assert_name(name, "name")?;
        }
        if let Some(disabled) = &patch.disabled {
            current.disabled = validate_feature_keys(disabled)?;
        }
        let valid = validate_feature_list(&current)?;
        let existing = self.list_feature_lists(None)?;
        if existing.iter().any(|f| {
            f.id != valid.id
                && f.owner_id == valid.owner_id
                && f.name.eq_ignore_ascii_case(&valid.name)
        }) {
            return Err(already_exists(format!(
                "feature list \"{}\" already exists",
                valid.name
            )));
        }
        let rel = self.owner_rel(valid.owner_id.as_deref(), |s| {
            paths::feature_list(s, &valid.id)
        })?;
        let (res, _) = self.run_locked_mutation("update-feature-list", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "update-feature-list",
                &rel,
                &valid,
                0o600,
            )?;
            Ok(valid.clone())
        })?;
        Ok(res)
    }

    pub fn delete_feature_list(&self, id: &str, opts: &MutationOptions) -> Result<()> {
        let valid_id = assert_id(id, "id")?;
        let plans = self.list_plans(None)?;
        let users = plans.iter().filter(|p| p.feature_list_id == valid_id);
        if let Some(users) = named(users.map(|p| p.name.as_str())) {
            return Err(conflict(format!(
                "the feature list is still used by these plans: {users}"
            )));
        }
        let rel = self
            .existing_rel(self.catalog_rels(|s| paths::feature_list(s, &valid_id))?)?
            .ok_or_else(|| not_found("feature list not found"))?;
        self.run_locked_mutation_value("delete-feature-list", opts, |lease| {
            Self::remove_entity_locked(lease, &self.config.root, "delete-feature-list", &rel)
        })?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Plans
    // -----------------------------------------------------------------------

    pub fn list_plans(&self, owner_id: Option<Option<&str>>) -> Result<Vec<Plan>> {
        let raw: Vec<Plan> = self.read_collections(self.catalog_rels(paths::plans_dir)?)?;
        let mut out = Vec::new();
        for item in raw {
            let valid = validate_plan(&item)?;
            if let Some(filter_owner) = owner_id
                && valid.owner_id.as_deref() != filter_owner
            {
                continue;
            }
            out.push(valid);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        Ok(out)
    }

    pub fn get_plan(&self, id: &str) -> Result<Option<Plan>> {
        let valid_id = assert_id(id, "id")?;
        let Some(rel) = self.existing_rel(self.catalog_rels(|s| paths::plan(s, &valid_id))?)?
        else {
            return Ok(None);
        };
        let Some(raw) = self.read_json::<Plan>(&rel)? else {
            return Ok(None);
        };
        Ok(Some(validate_plan(&raw)?))
    }

    pub fn create_plan(&self, input: &NewPlan, opts: &MutationOptions) -> Result<Plan> {
        let now = now_iso_utc();
        let candidate = Plan {
            id: new_id(),
            name: input.name.clone(),
            owner_id: input.owner_id.clone(),
            feature_list_id: input.feature_list_id.clone(),
            resources: input.resources.clone(),
            caps: input.caps.clone(),
            dedicated_ip: input.dedicated_ip,
            shell: input.shell,
            default_mailbox_quota_mb: input.default_mailbox_quota_mb,
            enforce_bandwidth: input.enforce_bandwidth,
            updated_at: Some(input.updated_at.clone().unwrap_or(now)),
            updated_by: input.updated_by.clone(),
        };
        let valid = validate_new_plan(&candidate)?;
        let fl = self
            .get_feature_list(&valid.feature_list_id)?
            .ok_or_else(|| not_found("referenced feature list not found"))?;
        if let Some(oid) = &valid.owner_id
            && fl.owner_id.as_ref().is_some_and(|fo| fo != oid)
        {
            return Err(XpanelError::new(
                ErrorCode::Forbidden,
                "reseller plan cannot use another reseller's feature list",
            ));
        }
        let existing = self.list_plans(None)?;
        if existing
            .iter()
            .any(|p| p.owner_id == valid.owner_id && p.name.eq_ignore_ascii_case(&valid.name))
        {
            return Err(
                already_exists(format!("plan \"{}\" already exists", valid.name)).on_field("name"),
            );
        }
        let rel = self.owner_rel(valid.owner_id.as_deref(), |s| paths::plan(s, &valid.id))?;
        let (res, _) = self.run_locked_mutation("create-plan", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "create-plan",
                &rel,
                &valid,
                0o600,
            )?;
            Ok(valid.clone())
        })?;
        Ok(res)
    }

    /// The plan as `patch` would save it.
    pub fn patched_plan(&self, id: &str, patch: &PlanPatch) -> Result<Plan> {
        let mut current = self
            .get_plan(id)?
            .ok_or_else(|| not_found("plan not found"))?;
        if let Some(name) = &patch.name {
            current.name = name.clone();
        }
        if let Some(fl_id) = &patch.feature_list_id {
            let fl = self
                .get_feature_list(fl_id)?
                .ok_or_else(|| not_found("referenced feature list not found"))?;
            if let Some(oid) = &current.owner_id
                && fl.owner_id.as_ref().is_some_and(|fo| fo != oid)
            {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "reseller plan cannot use another reseller's feature list",
                ));
            }
            current.feature_list_id = fl.id;
        }
        if let Some(r) = &patch.resources {
            if let Some(v) = r.disk_mb {
                current.resources.disk_mb = v;
            }
            if let Some(v) = r.bandwidth_mb_month {
                current.resources.bandwidth_mb_month = v;
            }
            if let Some(v) = r.io_read_bps {
                current.resources.io_read_bps = v;
            }
            if let Some(v) = r.io_write_bps {
                current.resources.io_write_bps = v;
            }
            if let Some(v) = r.io_read_iops {
                current.resources.io_read_iops = v;
            }
            if let Some(v) = r.io_write_iops {
                current.resources.io_write_iops = v;
            }
            if let Some(v) = r.memory_mb {
                current.resources.memory_mb = v;
            }
            if let Some(v) = r.max_processes {
                current.resources.max_processes = v;
            }
            if let Some(v) = r.cpu_percent {
                current.resources.cpu_percent = v;
            }
        }
        if let Some(c) = &patch.caps {
            if let Some(v) = c.addon_domains {
                current.caps.addon_domains = v;
            }
            if let Some(v) = c.alias_domains {
                current.caps.alias_domains = v;
            }
            if let Some(v) = c.subdomains {
                current.caps.subdomains = v;
            }
            if let Some(v) = c.mailboxes {
                current.caps.mailboxes = v;
            }
            if let Some(v) = c.forwarders {
                current.caps.forwarders = v;
            }
            if let Some(v) = c.mailing_lists {
                current.caps.mailing_lists = v;
            }
            if let Some(v) = c.ftp_accounts {
                current.caps.ftp_accounts = v;
            }
            if let Some(v) = c.databases {
                current.caps.databases = v;
            }
            if let Some(v) = c.php_workers {
                current.caps.php_workers = v;
            }
        }
        if let Some(v) = patch.dedicated_ip {
            current.dedicated_ip = v;
        }
        if let Some(v) = patch.enforce_bandwidth {
            current.enforce_bandwidth = Some(v);
        }
        if let Some(v) = patch.shell {
            current.shell = v;
        }
        if let Some(v) = patch.default_mailbox_quota_mb {
            current.default_mailbox_quota_mb = v;
        }
        current.updated_at = Some(patch.updated_at.clone().unwrap_or_else(now_iso_utc));
        if let Some(actor) = &patch.updated_by {
            current.updated_by = Some(actor.clone());
        }

        if patch.name.is_some() {
            validate_new_plan(&current)
        } else {
            validate_plan(&current)
        }
    }

    /// Saves `patch`. A change that raises what a reseller has allocated through its accounts on
    /// the plan must fit the reseller's totals.
    pub fn update_plan(&self, id: &str, patch: &PlanPatch, opts: &MutationOptions) -> Result<Plan> {
        let valid = self.patched_plan(id, patch)?;
        if let Some(owner_id) = &valid.owner_id
            && let Some(reseller) = self.get_reseller(owner_id)?
        {
            let usage = self.reseller_usage(owner_id)?;
            assert_reseller_totals(&reseller, &usage, &self.plan_growth(owner_id, &valid)?)?;
        }
        let existing = self.list_plans(None)?;
        if existing.iter().any(|p| {
            p.id != valid.id
                && p.owner_id == valid.owner_id
                && p.name.eq_ignore_ascii_case(&valid.name)
        }) {
            return Err(
                already_exists(format!("plan \"{}\" already exists", valid.name)).on_field("name"),
            );
        }
        let rel = self.owner_rel(valid.owner_id.as_deref(), |s| paths::plan(s, &valid.id))?;
        let (res, _) = self.run_locked_mutation("update-plan", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "update-plan",
                &rel,
                &valid,
                0o600,
            )?;
            Ok(valid.clone())
        })?;
        Ok(res)
    }

    pub fn delete_plan(&self, id: &str, opts: &MutationOptions) -> Result<()> {
        let valid_id = assert_id(id, "id")?;
        let missing = || not_found("plan not found");
        let plan = self.get_plan(&valid_id)?.ok_or_else(missing)?;
        let accounts = self.list_stored_accounts(Some(&AccountFilter {
            plan_id: Some(valid_id.clone()),
            ..Default::default()
        }))?;
        let plan = plan.name;
        match Holders::of(&accounts) {
            None => {}
            Some(Holders::Live(names)) => {
                return Err(conflict(format!(
                    "plan \"{plan}\" is still assigned to these accounts: {names}"
                )));
            }
            Some(Holders::Trashed(names)) => {
                return Err(conflict(format!(
                    "plan \"{plan}\" is still assigned to these accounts in the Trash: {names}; restore them or delete them permanently from Account trash first"
                )));
            }
        }
        let rel = self
            .existing_rel(self.catalog_rels(|s| paths::plan(s, &valid_id))?)?
            .ok_or_else(missing)?;
        self.run_locked_mutation_value("delete-plan", opts, |lease| {
            Self::remove_entity_locked(lease, &self.config.root, "delete-plan", &rel)
        })?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Resellers & Reseller ACL Lists
    // -----------------------------------------------------------------------

    pub(crate) fn list_stored_resellers(&self) -> Result<Vec<StoredReseller>> {
        let mut out = Vec::new();
        for username in self.reseller_folders()? {
            if let Some(item) =
                self.read_json::<StoredReseller>(&paths::reseller_file(&username))?
            {
                out.push(validate_stored_reseller(&item)?);
            }
        }
        out.sort_by(|a, b| a.username.cmp(&b.username));
        Ok(out)
    }

    pub fn list_resellers(&self) -> Result<Vec<Reseller>> {
        Ok(self
            .list_stored_resellers()?
            .into_iter()
            .map(reseller_policy)
            .collect())
    }

    pub fn get_reseller(&self, id: &str) -> Result<Option<Reseller>> {
        let valid_id = assert_id(id, "id")?;
        Ok(self
            .list_stored_resellers()?
            .into_iter()
            .find(|r| r.id == valid_id)
            .map(reseller_policy))
    }

    pub fn get_reseller_by_username(&self, username: &str) -> Result<Option<Reseller>> {
        let clean = validate_username(username)?;
        Ok(self
            .list_resellers()?
            .into_iter()
            .find(|r| r.username == clean))
    }

    /// The reseller the login `login_id` of the account acts as on xWHM, when it acts as one.
    pub fn reseller_of_login(&self, login_id: &str, account_id: &str) -> Result<Option<Reseller>> {
        let Some(reseller) = self.get_reseller(login_id)? else {
            return Ok(None);
        };
        let resells = self.get_account_by_id(account_id)?.is_some_and(|a| {
            xpanel_core::authz::account_login_resells(
                login_id,
                reseller.suspended == Some(true),
                a.status,
                a.owner_id.as_deref(),
            )
        });
        Ok(resells.then_some(reseller))
    }

    pub fn create_reseller(&self, input: &NewReseller, opts: &MutationOptions) -> Result<Reseller> {
        let id = match &input.id {
            Some(i) => assert_id(i, "id")?,
            None => new_id(),
        };
        let stored = validate_stored_reseller(&StoredReseller {
            id,
            username: input.username.clone(),
            acl: input.acl.clone(),
            max_accounts: input.max_accounts,
            total_disk_mb: input.total_disk_mb,
            total_bandwidth_mb: input.total_bandwidth_mb,
            oversell: StoredResellerOversell::PerResource(input.oversell.clone()),
            nameservers: input.nameservers.clone(),
            delegated_ips: input.delegated_ips.clone(),
            package_limits: input.package_limits.clone(),
            shared_ip: input.shared_ip.clone(),
            contact_email: input.contact_email.clone(),
            suspended: input.suspended,
        })?;
        let existing = self.list_stored_resellers()?;
        if existing
            .iter()
            .any(|r| r.id == stored.id || r.username == stored.username)
        {
            return Err(
                already_exists(format!("reseller \"{}\" already exists", stored.username))
                    .on_field("username"),
            );
        }
        let rel = paths::reseller_file(&stored.username);
        let policy = reseller_policy(stored.clone());
        self.run_locked_mutation_value("create-reseller", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "create-reseller",
                &rel,
                &stored,
                0o600,
            )
        })?;
        Ok(policy)
    }

    pub fn update_reseller(
        &self,
        id: &str,
        patch: &ResellerPatch,
        opts: &MutationOptions,
    ) -> Result<Reseller> {
        let valid_id = assert_id(id, "id")?;
        let raw = self
            .list_stored_resellers()?
            .into_iter()
            .find(|r| r.id == valid_id)
            .ok_or_else(|| not_found("reseller not found"))?;
        let mut current = reseller_policy(raw);
        if let Some(acl) = &patch.acl {
            current.acl = acl.clone();
        }
        if let Some(v) = patch.max_accounts {
            current.max_accounts = v;
        }
        if let Some(v) = patch.total_disk_mb {
            current.total_disk_mb = v;
        }
        if let Some(v) = patch.total_bandwidth_mb {
            current.total_bandwidth_mb = v;
        }
        if let Some(v) = &patch.oversell {
            current.oversell = v.clone();
        }
        if let Some(v) = &patch.nameservers {
            current.nameservers = v.clone();
        }
        if let Some(v) = &patch.delegated_ips {
            current.delegated_ips = v.clone();
        }
        if let Some(v) = &patch.package_limits {
            current.package_limits = v.clone();
        }
        if let Some(v) = &patch.shared_ip {
            current.shared_ip = v.clone();
        }
        if let Some(v) = &patch.contact_email {
            current.contact_email = v.clone();
        }
        if let Some(v) = patch.suspended {
            current.suspended = if v { Some(true) } else { None };
        }
        let stored = validate_stored_reseller(&StoredReseller {
            id: current.id.clone(),
            username: current.username.clone(),
            acl: current.acl.clone(),
            max_accounts: current.max_accounts,
            total_disk_mb: current.total_disk_mb,
            total_bandwidth_mb: current.total_bandwidth_mb,
            oversell: StoredResellerOversell::PerResource(current.oversell.clone()),
            nameservers: current.nameservers.clone(),
            delegated_ips: current.delegated_ips.clone(),
            package_limits: current.package_limits.clone(),
            shared_ip: current.shared_ip.clone(),
            contact_email: current.contact_email.clone(),
            suspended: current.suspended,
        })?;
        let rel = paths::reseller_file(&stored.username);
        let policy = reseller_policy(stored.clone());
        self.run_locked_mutation_value("update-reseller", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "update-reseller",
                &rel,
                &stored,
                0o600,
            )
        })?;
        Ok(policy)
    }

    pub fn delete_reseller(&self, id: &str, opts: &MutationOptions) -> Result<()> {
        let valid_id = assert_id(id, "id")?;
        let accounts = self.list_stored_accounts(Some(&AccountFilter {
            owner_id: Some(Some(valid_id.clone())),
            ..Default::default()
        }))?;
        let reseller = self
            .list_stored_resellers()?
            .into_iter()
            .find(|r| r.id == valid_id)
            .ok_or_else(|| not_found("reseller not found"))?;
        // Its own account stays and goes to root; no other one may be left without an owner.
        let (own, others): (Vec<_>, Vec<_>) = accounts
            .into_iter()
            .partition(|a| a.username == reseller.username);
        match Holders::of(&others) {
            None => {}
            Some(Holders::Live(names)) => {
                return Err(conflict(format!(
                    "the reseller still owns these hosting accounts: {names}"
                )));
            }
            Some(Holders::Trashed(names)) => {
                return Err(conflict(format!(
                    "the reseller still owns these accounts in the Trash: {names}; restore them or delete them permanently from Account trash first"
                )));
            }
        }
        let plans = self.list_plans(None)?;
        if plans
            .iter()
            .any(|p| p.owner_id.as_deref() == Some(valid_id.as_str()))
        {
            return Err(conflict("reseller still owns hosting plans"));
        }
        let own_lists: BTreeSet<Id> = self
            .list_feature_lists(Some(Some(valid_id.as_str())))?
            .into_iter()
            .map(|f| f.id)
            .collect();
        if plans.iter().any(|p| own_lists.contains(&p.feature_list_id)) {
            return Err(conflict(
                "a hosting plan uses one of the reseller's feature lists",
            ));
        }
        // The reseller's folder goes whole: its record, feature lists and preferences.
        let dir = self.path_for(&paths::reseller_dir(&reseller.username))?;
        let mut backup = Vec::new();
        collect_rel_files_in_dir(&self.config.root, &dir, &mut backup)?;
        let own = own.into_iter().next().map(|mut account| {
            account.owner_id = None;
            (paths::account_file(&account.username), account)
        });
        backup.extend(own.iter().map(|(rel, _)| rel.clone()));
        self.run_locked_mutation_value("delete-reseller", opts, |lease| {
            let backup_refs: Vec<&str> = backup.iter().map(String::as_str).collect();
            lease.record_intent("delete-reseller", Vec::new(), &backup_refs)?;
            let done = own
                .iter()
                .try_for_each(|(rel, account)| {
                    lease.write_state_json(&self.path_for(rel)?, account, 0o600)
                })
                .and_then(|()| lease.remove_state_path(&dir));
            if let Err(err) = done {
                let _ = lease.rollback_intent();
                return Err(err);
            }
            Ok(())
        })?;
        Ok(())
    }

    /// Whether the reseller may own one more account of `plan`: not suspended, the plan its own or
    /// the server's, and its account, disk and bandwidth caps not passed. Account creation and its
    /// preflight both ask here; the usage before the new account is returned.
    pub fn reseller_room(&self, owner_id: &str, plan: &Plan) -> Result<ResellerUsage> {
        let reseller = self
            .get_reseller(owner_id)?
            .ok_or_else(|| not_found("referenced reseller not found"))?;
        if reseller.suspended == Some(true) {
            return Err(XpanelError::new(
                ErrorCode::Forbidden,
                "suspended reseller cannot create accounts",
            ));
        }
        if let Some(plan_owner) = &plan.owner_id
            && plan_owner != owner_id
        {
            return Err(XpanelError::new(
                ErrorCode::Forbidden,
                "reseller cannot assign another reseller's plan",
            ));
        }
        let usage = self.reseller_usage(owner_id)?;
        assert_reseller_totals(&reseller, &usage, &ResellerUsage::of_new_account(plan))?;
        Ok(usage)
    }

    pub fn reseller_usage(&self, reseller_id: &str) -> Result<ResellerUsage> {
        self.reseller_usage_with(reseller_id, None)
    }

    /// What the reseller has allocated, with `plan` in place of the saved one it changes.
    fn reseller_usage_with(&self, reseller_id: &str, plan: Option<&Plan>) -> Result<ResellerUsage> {
        let valid_id = assert_id(reseller_id, "resellerId")?;
        let accounts = self.list_stored_accounts(Some(&AccountFilter {
            owner_id: Some(Some(valid_id)),
            ..Default::default()
        }))?;
        let plans_by_id: BTreeMap<Id, Plan> = self
            .list_plans(None)?
            .into_iter()
            .chain(plan.cloned())
            .map(|p| (p.id.clone(), p))
            .collect();
        let mut disk_limits = Vec::with_capacity(accounts.len());
        let mut bw_limits = Vec::with_capacity(accounts.len());
        for acc in &accounts {
            if let Some(plan) = plans_by_id.get(&acc.plan_id) {
                let eff = effective_plan(plan, acc);
                disk_limits.push(eff.resources.disk_mb);
                bw_limits.push(eff.resources.bandwidth_mb_month);
            }
        }
        Ok(ResellerUsage {
            accounts: accounts.len(),
            disk_mb: sum_limits(&disk_limits),
            bandwidth_mb: sum_limits(&bw_limits),
        })
    }

    pub fn list_reseller_acl_lists(&self) -> Result<Vec<ResellerAclList>> {
        let dir = self.path_for(&paths::acl_lists_dir())?;
        let files = list_json_files(&dir)?;
        let mut out = Vec::with_capacity(files.len());
        for path in files {
            let Some(item) = read_json_if_exists::<ResellerAclList>(&path)? else {
                continue;
            };
            let valid = validate_reseller_acl_list(&item)?;
            let expected_name = format!("{}.json", valid.name);
            if path.file_name().and_then(|s| s.to_str()) != Some(expected_name.as_str()) {
                return Err(validation(format!(
                    "ACL list file must be named {expected_name}"
                )));
            }
            out.push(valid);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    pub fn get_reseller_acl_list(&self, name: &str) -> Result<Option<ResellerAclList>> {
        let seg = safe_rel_segment(name, "ACL list name")?;
        let Some(raw) = self.read_json::<ResellerAclList>(&paths::acl_list(&seg))? else {
            return Ok(None);
        };
        Ok(Some(validate_reseller_acl_list(&raw)?))
    }

    pub fn upsert_reseller_acl_list(
        &self,
        list: &ResellerAclList,
        opts: &MutationOptions,
    ) -> Result<ResellerAclList> {
        let valid = validate_reseller_acl_list(list)?;
        let rel = paths::acl_list(&valid.name);
        let (res, _) = self.run_locked_mutation("upsert-reseller-acl-list", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "upsert-reseller-acl-list",
                &rel,
                &valid,
                0o600,
            )?;
            Ok(valid.clone())
        })?;
        Ok(res)
    }

    pub fn delete_reseller_acl_list(&self, name: &str, opts: &MutationOptions) -> Result<()> {
        let seg = safe_rel_segment(name, "ACL list name")?;
        let rel = paths::acl_list(&seg);
        self.run_locked_mutation_value("delete-reseller-acl-list", opts, |lease| {
            Self::remove_entity_locked(lease, &self.config.root, "delete-reseller-acl-list", &rel)
        })?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // UID Allocator & Accounts
    // -----------------------------------------------------------------------

    pub fn get_uid_allocator(&self) -> Result<UidAllocatorState> {
        let Some(raw) = self.read_json::<UidAllocatorState>(crate::paths::UID_ALLOCATOR_FILE)?
        else {
            return Ok(UidAllocatorState::default());
        };
        validate_uid_allocator(&raw)
    }

    pub(crate) fn allocate_uid_in_state(
        mut state: UidAllocatorState,
        username: &str,
    ) -> Result<(u32, UidAllocatorState)> {
        let used: BTreeSet<u32> = state.allocated.iter().map(|a| a.uid).collect();
        let mut candidate = state.next_uid.max(MIN_ACCOUNT_UID);
        while candidate <= MAX_ACCOUNT_UID {
            if used.contains(&candidate) {
                candidate += 1;
                continue;
            }
            if let Ok(Some(_)) = User::from_uid(Uid::from_raw(candidate)) {
                candidate += 1;
                continue;
            }
            state.allocated.push(UidAllocation {
                uid: candidate,
                username: username.to_owned(),
                allocated_at: now_iso_utc(),
            });
            state.next_uid = candidate + 1;
            return Ok((candidate, state));
        }
        Err(XpanelError::new(
            ErrorCode::LimitExceeded,
            "UID allocator exhausted 20000..=60000",
        ))
    }

    /// Records `uid` as `username`'s. `holder` is the name the system's user database gives
    /// `uid`, if any. Refused outside the account range, when another account holds the number in
    /// the allocator, or when another system user holds it.
    pub(crate) fn record_uid_in_state(
        mut state: UidAllocatorState,
        uid: u32,
        username: &str,
        holder: Option<&str>,
    ) -> Result<UidAllocatorState> {
        if !(MIN_ACCOUNT_UID..=MAX_ACCOUNT_UID).contains(&uid) {
            return Err(validation(format!(
                "uid {uid} is outside {MIN_ACCOUNT_UID}..={MAX_ACCOUNT_UID}"
            )));
        }
        if let Some(name) = holder.filter(|name| *name != username) {
            return Err(already_exists(format!(
                "uid {uid} belongs to the system user {name}"
            )));
        }
        match state.allocated.iter().find(|a| a.uid == uid) {
            Some(a) if a.username != username => {
                return Err(already_exists(format!(
                    "uid {uid} is allocated to the account {}",
                    a.username
                )));
            }
            Some(_) => {}
            None => state.allocated.push(UidAllocation {
                uid,
                username: username.to_owned(),
                allocated_at: now_iso_utc(),
            }),
        }
        state.next_uid = state.next_uid.max(uid + 1);
        Ok(state)
    }

    pub fn list_stored_accounts(
        &self,
        filter: Option<&AccountFilter>,
    ) -> Result<Vec<StoredAccount>> {
        let accounts_dir = self.path_for(crate::paths::ACCOUNTS_DIR)?;
        let subdirs = list_subdirs(&accounts_dir)?;
        let mut out = Vec::new();
        for dir_name in subdirs {
            let rel = crate::paths::account_file(&dir_name);
            let Some(item) = self.read_json::<StoredAccount>(&rel)? else {
                continue;
            };
            let valid = validate_account_file(&item)?;
            if valid.username != dir_name {
                return Err(validation(format!(
                    "account directory \"{dir_name}\" does not match account.username \"{}\"",
                    valid.username
                )));
            }
            if self.live && valid.trash.is_some() {
                continue;
            }
            if let Some(f) = filter {
                if let Some(owner_filter) = &f.owner_id
                    && valid.owner_id != *owner_filter
                {
                    continue;
                }
                if let Some(status) = f.status
                    && valid.status != status
                {
                    continue;
                }
                if let Some(plan_id) = &f.plan_id
                    && valid.plan_id != *plan_id
                {
                    continue;
                }
            }
            out.push(valid);
        }
        out.sort_by(|a, b| a.username.cmp(&b.username));
        Ok(out)
    }

    pub fn get_account(&self, username: &str) -> Result<Option<StoredAccount>> {
        let clean = validate_username(username)?;
        let rel = crate::paths::account_file(&clean);
        let Some(raw) = self.read_json::<StoredAccount>(&rel)? else {
            return Ok(None);
        };
        let valid = validate_account_file(&raw)?;
        if valid.username != clean {
            return Err(validation(format!(
                "account directory \"{clean}\" does not match account.username \"{}\"",
                valid.username
            )));
        }
        Ok(Some(valid).filter(|a| !self.live || a.trash.is_none()))
    }

    pub fn get_account_by_id(&self, id: &str) -> Result<Option<StoredAccount>> {
        let valid_id = assert_id(id, "id")?;
        Ok(self
            .list_stored_accounts(None)?
            .into_iter()
            .find(|a| a.id == valid_id))
    }

    pub fn create_account(
        &self,
        input: &NewAccount,
        opts: &MutationOptions,
    ) -> Result<(StoredAccount, Domain)> {
        self.create_account_as(input, None, opts)
    }

    /// Creates the account with `uid` as its uid and gid: the number an in-place adoption
    /// already gave the account's system user, so its files keep their owner.
    pub fn create_account_with_uid(
        &self,
        input: &NewAccount,
        uid: u32,
        opts: &MutationOptions,
    ) -> Result<(StoredAccount, Domain)> {
        self.create_account_as(input, Some(uid), opts)
    }

    /// The IPv4 address a new account gets when none is asked for.
    fn first_shared_ipv4(pool: &[ServerIpEntry]) -> Result<String> {
        let v4 = || pool.iter().filter(|e| e.version == 4);
        v4().find(|e| e.is_primary)
            .or_else(|| v4().find(|e| e.role == IpRole::Shared))
            .map(|e| e.address.clone())
            .ok_or_else(|| {
                XpanelError::new(
                    ErrorCode::PreconditionFailed,
                    "the server has no shared IPv4 address: save the server settings or add \
                     one under IP Addresses",
                )
            })
    }

    /// The saved server settings. The host creates no account's system user, home or sites
    /// before they exist, so an account saved without them would only look created.
    fn settings_for_accounts(&self) -> Result<StoredServerSettings> {
        self.get_server_settings()?.ok_or_else(|| {
            XpanelError::new(
                ErrorCode::PreconditionFailed,
                "the server settings are not saved yet: finish the server setup before creating \
                 accounts",
            )
        })
    }

    /// Refuses, before anything is copied, what would refuse every account at its creation.
    pub fn assert_accounts_can_be_created(&self) -> Result<()> {
        self.settings_for_accounts()?;
        Self::first_shared_ipv4(&self.get_ip_pool()?).map(drop)
    }

    fn create_account_as(
        &self,
        input: &NewAccount,
        given_uid: Option<u32>,
        opts: &MutationOptions,
    ) -> Result<(StoredAccount, Domain)> {
        self.settings_for_accounts()?;
        let username = validate_username(&input.username)?;
        let primary_domain = validate_domain_name(&input.primary_domain)?;
        let contact_email = assert_email(&input.contact_email, "contactEmail")?;
        let plan = self
            .get_plan(&input.plan_id)?
            .ok_or_else(|| not_found("referenced plan not found"))?;

        let accounts = self.list_stored_accounts(None)?;
        self.assert_username_free(&username, None, given_uid.is_none())?;
        let domains = self.list_domains(None)?;
        if let Some(taken) = domains.iter().find(|d| d.name == primary_domain) {
            return Err(domain_taken(&taken.name, &taken.account_id, &accounts));
        }
        self.assert_names_free(&domains, None, &[&primary_domain], opts)?;
        if let Some(owner_id) = &input.owner_id {
            self.reseller_room(owner_id, &plan)?;
        }

        let ip_pool = self.get_ip_pool()?;
        let default_ipv4 = match &input.ipv4 {
            Some(ip) => ip.clone(),
            None => Self::first_shared_ipv4(&ip_pool)?,
        };

        let home_base = input.home_base.as_deref().unwrap_or("/home");
        let home = format!("{home_base}/{username}");
        let doc_root = format!("{home}/public_html");
        let now = now_iso_utc();
        let account_id = new_id();
        let domain_id = new_id();

        let uid_state = self.get_uid_allocator()?;
        let (uid, next_uid_state) = match given_uid {
            None => Self::allocate_uid_in_state(uid_state, &username)?,
            Some(uid) => {
                let holder = User::from_uid(Uid::from_raw(uid))
                    .map_err(|e| {
                        XpanelError::new(
                            ErrorCode::ServiceUnavailable,
                            format!("read the system user of uid {uid}: {e}"),
                        )
                    })?
                    .map(|u| u.name);
                let state =
                    Self::record_uid_in_state(uid_state, uid, &username, holder.as_deref())?;
                (uid, state)
            }
        };

        let account = validate_account_file(&StoredAccount {
            id: account_id.clone(),
            username: username.clone(),
            uid,
            gid: uid,
            home,
            primary_domain: primary_domain.clone(),
            plan_id: plan.id.clone(),
            owner_id: input.owner_id.clone(),
            status: AccountStatus::Active,
            suspend_reason: None,
            suspended_at: None,
            contact_email,
            ipv4: default_ipv4,
            ipv6: input.ipv6.clone().unwrap_or(None),
            extra_ips: input.extra_ips.clone(),
            database_remote_access: None,
            shell: input.shell,
            created_at: now,
            bandwidth_limited_month: None,
            limits: None,
            bandwidth_relief_date: None,
            logs: None,
            trash: None,
            suspend_locked: None,
            home_move: None,
            held_username: None,
        })?;

        let domain = validate_domain_file(
            &Domain {
                id: domain_id.clone(),
                account_id: account.id.clone(),
                name: primary_domain,
                kind: DomainKind::Primary,
                parent_id: None,
                doc_root,
                site_type: xpanel_core::SiteType::Php,
                upstream: None,
                redirect: None,
                php: input.php.clone(),
                wildcard: false,
                wildcard_doc_root: None,
                certificate_id: None,
                suspended: false,
                expires_at: None,
                path_quota_mb: Limit::Unlimited,
                index_files: None,
                ipv4: None,
                ipv6: None,
                proxy: None,
                force_https: None,
                site: None,
            },
            &account,
        )?;
        assert_domain_change(None, &domain, &plan, &self.reserved_loopback_ports()?)?;

        let uid_existed = self.path_for(crate::paths::UID_ALLOCATOR_FILE)?.exists();
        let acc_dir_rel = crate::paths::account_dir(&account.username);
        let acc_rel = crate::paths::account_file(&account.username);
        let dom_rel = crate::paths::account_domain(&account.username, &domain.name);

        self.run_locked_mutation_value("create-account", opts, |lease| {
            let mut created = vec![acc_dir_rel.clone()];
            let mut backup = Vec::new();
            if uid_existed {
                backup.push(crate::paths::UID_ALLOCATOR_FILE.to_owned());
            } else {
                created.push(crate::paths::UID_ALLOCATOR_FILE.to_owned());
            }
            let routes = self.mail_routes_after(&[(&domain.name, &domain.name)])?;
            if routes.is_some() {
                backup.push(MAIL_ROUTES_FILE.to_owned());
            }
            let backup_refs: Vec<&str> = backup.iter().map(String::as_str).collect();
            lease.record_intent("create-account", created, &backup_refs)?;

            let uid_path = self.path_for(crate::paths::UID_ALLOCATOR_FILE)?;
            let acc_path = self.path_for(&acc_rel)?;
            let dom_path = self.path_for(&dom_rel)?;
            if let Err(err) = lease
                .write_state_json(&uid_path, &next_uid_state, 0o600)
                .and_then(|()| lease.write_state_json(&dom_path, &domain, 0o600))
                .and_then(|()| lease.write_state_json(&acc_path, &account, 0o600))
                .and_then(|()| self.write_mail_routes(lease, routes.as_ref()))
            {
                let _ = lease.rollback_intent();
                return Err(err);
            }
            Ok(())
        })?;

        Ok((account, domain))
    }

    pub fn assert_reseller_account_quota_for_change(
        &self,
        account: &StoredAccount,
        new_owner_id: Option<&str>,
        new_plan_id: &str,
        new_limits: Option<&AccountLimits>,
    ) -> Result<()> {
        let new_plan = self
            .get_plan(new_plan_id)?
            .ok_or_else(|| not_found("referenced plan not found"))?;
        let Some(owner_id) = new_owner_id else {
            return Ok(());
        };
        let reseller = self
            .get_reseller(owner_id)?
            .ok_or_else(|| not_found("referenced reseller not found"))?;
        if let Some(plan_owner) = &new_plan.owner_id
            && plan_owner != owner_id
        {
            return Err(XpanelError::new(
                ErrorCode::Forbidden,
                "reseller cannot assign another reseller's plan",
            ));
        }

        if account.owner_id.as_deref() != Some(owner_id) {
            if reseller.suspended == Some(true) {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "suspended reseller cannot receive accounts",
                ));
            }
            // Its new owner could set its password and sign in with its reseller privileges.
            if self
                .get_reseller_by_username(&account.username)?
                .is_some_and(|r| r.id != owner_id)
            {
                return Err(conflict(
                    "the account has reseller access, so another reseller cannot own it",
                ));
            }
        }
        let usage = self.reseller_usage(owner_id)?;
        let taken = self.account_growth(account, Some(owner_id), &new_plan, new_limits)?;
        assert_reseller_totals(&reseller, &usage, &taken)
    }

    /// What a change of the account's owner, plan or own limits takes more of its owner's totals.
    pub fn account_growth(
        &self,
        account: &StoredAccount,
        new_owner_id: Option<&str>,
        new_plan: &Plan,
        new_limits: Option<&AccountLimits>,
    ) -> Result<ResellerUsage> {
        let mut changed = account.clone();
        if let Some(l) = new_limits {
            changed.limits = Some(l.clone());
        }
        let after = ResellerUsage::of_new_account(&effective_plan(new_plan, &changed));
        if account.owner_id.as_deref() != new_owner_id {
            return Ok(after);
        }
        let plan = self
            .get_plan(&account.plan_id)?
            .ok_or_else(|| not_found("referenced plan not found"))?;
        Ok(
            after.more_than(&ResellerUsage::of_new_account(&effective_plan(
                &plan, account,
            ))),
        )
    }

    /// What a change of a reseller's own plan takes more of the reseller's totals, through its
    /// accounts on that plan.
    pub fn plan_growth(&self, owner_id: &str, plan: &Plan) -> Result<ResellerUsage> {
        Ok(self
            .reseller_usage_with(owner_id, Some(plan))?
            .more_than(&self.reseller_usage(owner_id)?))
    }

    pub fn update_account(
        &self,
        id: &str,
        patch: &AccountPatch,
        opts: &MutationOptions,
    ) -> Result<StoredAccount> {
        let mut current = self
            .get_account_by_id(id)?
            .ok_or_else(|| not_found("account not found"))?;
        if let Some(email) = &patch.contact_email {
            current.contact_email = email.clone();
        }
        if let Some(shell) = patch.shell {
            current.shell = shell;
        }
        let valid = validate_account_file(&current)?;
        let rel = crate::paths::account_file(&valid.username);
        self.run_locked_mutation_value("update-account", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "update-account",
                &rel,
                &valid,
                0o600,
            )
        })?;
        Ok(valid)
    }

    /// Replaces the hosts allowed to reach the account's MariaDB users from outside.
    pub fn set_database_remote_access(
        &self,
        id: &str,
        entries: Vec<crate::DatabaseRemoteAccessEntry>,
        opts: &MutationOptions,
    ) -> Result<StoredAccount> {
        let mut current = self
            .get_account_by_id(id)?
            .ok_or_else(|| not_found("account not found"))?;
        current.database_remote_access = (!entries.is_empty()).then_some(entries);
        let valid = validate_account_file(&current)?;
        let rel = crate::paths::account_file(&valid.username);
        self.run_locked_mutation_value("set-database-remote-access", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "set-database-remote-access",
                &rel,
                &valid,
                0o600,
            )
        })?;
        Ok(valid)
    }

    /// Reserve the same identity and all its data. A suspended account retains its
    /// original lock, reason and timestamp. Restoration never unlocks a prior suspension.
    pub fn set_account_trash(
        &self,
        id: &str,
        restore: bool,
        opts: &MutationOptions,
    ) -> Result<StoredAccount> {
        if opts.expected_revision.is_none() {
            return Err(validation("expectedRevision is required for account trash"));
        }
        let op = if restore {
            "restore-account"
        } else {
            "trash-account"
        };
        self.run_locked_mutation(op, opts, |lease| {
            let mut account = self
                .get_account_by_id(id)?
                .ok_or_else(|| not_found("account not found"))?;
            if account.home_move.is_some() || account.status == AccountStatus::Terminating {
                return Err(conflict("another account operation is in progress"));
            }
            if restore {
                let prior = account
                    .trash
                    .as_mut()
                    .ok_or_else(|| conflict("account is not in the trash"))?;
                prior.restoring_revision = opts.expected_revision;
            } else {
                if account.trash.is_some() {
                    return Err(conflict("account is already in the trash"));
                }
                let moved_at = now_iso_utc();
                account.trash = Some(crate::AccountTrash {
                    moved_at: moved_at.clone(),
                    restoring_revision: None,
                    was_suspended: account.status == AccountStatus::Suspended,
                });
                account.status = AccountStatus::Suspended;
                account.suspended_at.get_or_insert(moved_at);
            }
            let valid = validate_account_file(&account)?;
            let rel = crate::paths::account_file(&valid.username);
            Self::write_entity_locked(lease, &self.config.root, op, &rel, &valid, 0o600)?;
            Ok(valid)
        })
        .map(|(account, _)| account)
    }

    pub fn finish_account_restore(
        &self,
        id: &str,
        revision: u64,
        applied: bool,
    ) -> Result<StoredAccount> {
        self.run_locked_mutation("restore-account", &MutationOptions::default(), |lease| {
            let mut account = self
                .get_account_by_id(id)?
                .ok_or_else(|| not_found("account not found"))?;
            let mut trash = account
                .trash
                .take()
                .filter(|t| t.restoring_revision == Some(revision))
                .ok_or_else(|| conflict("a newer account decision superseded this restore"))?;
            if !applied {
                trash.restoring_revision = None;
                account.trash = Some(trash);
            } else if !trash.was_suspended {
                account.status = AccountStatus::Active;
                account.suspended_at = None;
            }
            let valid = validate_account_file(&account)?;
            let rel = crate::paths::account_file(&valid.username);
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "restore-account",
                &rel,
                &valid,
                0o600,
            )?;
            Ok(valid)
        })
        .map(|(account, _)| account)
    }

    pub fn suspend_account(
        &self,
        id: &str,
        reason: &str,
        opts: &MutationOptions,
    ) -> Result<StoredAccount> {
        let mut current = self
            .get_account_by_id(id)?
            .ok_or_else(|| not_found("account not found"))?;
        assert_suspension_open(&current, opts)?;
        current.status = AccountStatus::Suspended;
        current.suspend_reason = Some(assert_line(reason, 512, "suspendReason", false)?);
        current.suspended_at = Some(now_iso_utc());
        let valid = validate_account_file(&current)?;
        let rel = crate::paths::account_file(&valid.username);
        self.run_locked_mutation_value("suspend-account", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "suspend-account",
                &rel,
                &valid,
                0o600,
            )
        })?;
        Ok(valid)
    }

    pub fn unsuspend_account(&self, id: &str, opts: &MutationOptions) -> Result<StoredAccount> {
        let mut current = self
            .get_account_by_id(id)?
            .ok_or_else(|| not_found("account not found"))?;
        if current.home_move.is_some() {
            return Err(conflict("another account operation is in progress"));
        }
        assert_suspension_open(&current, opts)?;
        current.status = AccountStatus::Active;
        current.suspend_reason = None;
        current.suspended_at = None;
        current.suspend_locked = None;
        let valid = validate_account_file(&current)?;
        let rel = crate::paths::account_file(&valid.username);
        self.run_locked_mutation_value("unsuspend-account", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "unsuspend-account",
                &rel,
                &valid,
                0o600,
            )
        })?;
        Ok(valid)
    }

    /// The saved mail routes with the rows of renamed sites under their new names, or `None` when
    /// nothing changes. A name's old row goes first: a site that comes to a name starts with its
    /// mail here, whatever an earlier site of that name had. `moves` are (from, to); a new site is
    /// (name, name).
    fn mail_routes_after(&self, moves: &[(&str, &str)]) -> Result<Option<serde_json::Value>> {
        let Some(mut saved) = self.read_json_value(MAIL_ROUTES_FILE)? else {
            return Ok(None);
        };
        let Some(rows) = saved
            .pointer_mut("/policy/domains")
            .and_then(serde_json::Value::as_array_mut)
        else {
            return Ok(None);
        };
        let before = rows.clone();
        rows.retain(|row| !moves.iter().any(|(_, to)| row["domain"] == **to));
        for row in rows.iter_mut() {
            if let Some((_, to)) = moves.iter().find(|(from, _)| row["domain"] == **from) {
                row["domain"] = serde_json::Value::from(*to);
            }
        }
        Ok((*rows != before).then_some(saved))
    }

    pub fn delete_account(&self, id: &str, opts: &MutationOptions) -> Result<()> {
        self.remove_account("delete-account", id, opts)
    }

    /// Deletes an account in the Trash for good. The writer lease refuses any other account, and
    /// one whose restoration is not finished.
    pub fn purge_account(&self, id: &str, opts: &MutationOptions) -> Result<()> {
        self.remove_account(crate::lock::PURGE_ACCOUNT, id, opts)
    }

    fn remove_account(&self, op: &str, id: &str, opts: &MutationOptions) -> Result<()> {
        let valid_id = assert_id(id, "id")?;
        let acc = self
            .get_account_by_id(&valid_id)?
            .ok_or_else(|| not_found("account not found"))?;

        let acc_dir_rel = crate::paths::account_dir(&acc.username);
        let acc_dir = self.path_for(&acc_dir_rel)?;
        let mut backup = Vec::new();
        collect_rel_files_in_dir(&self.config.root, &acc_dir, &mut backup)?;

        // The account folder holds everything the account owns: its zones, certificates,
        // settings and the preferences of its sign-ins go with it. The generations that still
        // hold the account go by its id once a generation without it is live.
        backup.push(crate::paths::REMOVED_ACCOUNTS_FILE.to_owned());
        self.run_locked_mutation_value(op, opts, |lease| {
            let mut removed = removed_accounts(&self.config.root)?;
            removed.insert(acc.id.clone());
            let backup_refs: Vec<&str> = backup.iter().map(String::as_str).collect();
            lease.record_intent(op, Vec::new(), &backup_refs)?;
            let done = self
                .path_for(crate::paths::REMOVED_ACCOUNTS_FILE)
                .and_then(|path| lease.write_state_json(&path, &removed, 0o600))
                .and_then(|()| lease.remove_state_path(&acc_dir));
            if let Err(err) = done {
                let _ = lease.rollback_intent();
                return Err(err);
            }
            Ok(())
        })?;
        Ok(())
    }

    /// Drops deleted accounts no stored generation holds any more from the record of them.
    pub fn forget_removed_accounts(&self, settled: &BTreeSet<Id>) -> Result<()> {
        let mut lease = self.lock.acquire()?;
        let mut removed = removed_accounts(&self.config.root)?;
        removed.retain(|id| !settled.contains(id));
        crate::lock::write_setting_under(
            &mut lease,
            crate::paths::REMOVED_ACCOUNTS_FILE,
            &removed,
            0o600,
        )?;
        lease.release()
    }

    // -----------------------------------------------------------------------
    // Domains & Domain Custom Config (userdata)
    // -----------------------------------------------------------------------

    pub fn list_domains(&self, account_id: Option<&str>) -> Result<Vec<Domain>> {
        let accounts = self.list_stored_accounts(None)?;
        let mut out = Vec::new();
        for acc in &accounts {
            if let Some(aid) = account_id
                && acc.id != aid
            {
                continue;
            }
            let raw: Vec<Domain> =
                self.read_collection(&crate::paths::account_domains_dir(&acc.username))?;
            for d in raw {
                out.push(validate_domain_file(&d, acc)?);
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    pub fn get_domain(&self, name: &str) -> Result<Option<Domain>> {
        let canonical = validate_domain_name(name)?;
        Ok(self
            .list_domains(None)?
            .into_iter()
            .find(|d| d.name == canonical))
    }

    pub fn get_domain_by_id(&self, id: &str) -> Result<Option<Domain>> {
        let valid_id = assert_id(id, "id")?;
        Ok(self
            .list_domains(None)?
            .into_iter()
            .find(|d| d.id == valid_id))
    }

    /// Who holds each name of this server: the sites of each account, the server itself (its host
    /// name, the panel's addresses and the domain forwards), and the DNS zones and proxy projects
    /// of each account.
    pub fn name_owners(&self, sites: &[Domain]) -> Result<NameOwners> {
        let mut owners = NameOwners::default();
        for d in sites {
            owners.add(&d.name, Some(&d.account_id));
        }
        if let Some(s) = self.get_server_settings()? {
            owners.add(&s.settings.hostname, None);
        }
        for key in [
            "XPANEL_PANEL_PUBLIC_ORIGIN",
            "XPANEL_WHM_PUBLIC_ORIGIN",
            "XPANEL_MAIL_PUBLIC_ORIGIN",
        ] {
            let origin = std::env::var(key).unwrap_or_default();
            if let Some(host) = origin
                .split_once("://")
                .and_then(|(_, rest)| rest.split(['/', ':']).next())
            {
                for name in xpanel_os::web::panel_names(host) {
                    owners.add(&name, None);
                }
            }
        }
        let forwards = self.read_json_value(&format!("server/{DOMAIN_FORWARDS_FILE}"))?;
        for f in parse_forwards(forwards.as_ref())? {
            owners.add(&f.domain, None);
        }
        for z in self.list_zones(None)? {
            owners.add(&z.name, z.account_id.as_deref());
        }
        for (account, saved) in self.account_settings(AccountSetting::EdgeProxyProjects)? {
            let projects = saved["projects"].as_array().into_iter().flatten();
            for name in projects.flat_map(|p| p["domains"].as_array().into_iter().flatten()) {
                owners.add(name.as_str().unwrap_or_default(), Some(&account));
            }
        }
        Ok(owners)
    }

    /// Refuses a name that another account's site answers for, and, unless the administrator asks
    /// for it, one on, above or below a name of another account or of the server. `account_id` is
    /// `None` for an account that is still to be made.
    pub fn assert_names_free(
        &self,
        sites: &[Domain],
        account_id: Option<&str>,
        names: &[&str],
        opts: &MutationOptions,
    ) -> Result<()> {
        let shares_www = |name: &str| {
            sites.iter().any(|d| {
                Some(d.account_id.as_str()) != account_id
                    && name_clash(name, &d.name) == Some(NameClash::Www)
            })
        };
        if let Some(name) = names.iter().find(|n| shares_www(n)) {
            return Err(already_exists(format!(
                "domain \"{name}\" shares its www name with a domain of another account"
            )));
        }
        if opts.by_administrator {
            return Ok(());
        }
        let owners = self.name_owners(sites)?;
        for name in names {
            match owners.clashes(name, account_id).next() {
                None => {}
                Some((_, Some(_))) => {
                    return Err(already_exists(format!(
                        "domain \"{name}\" is on, above or below a name of another account; only the server administrator can add it"
                    )));
                }
                Some((_, None)) => {
                    return Err(already_exists(format!(
                        "domain \"{name}\" is on, above or below a name of this server; only the server administrator can add it"
                    )));
                }
            }
        }
        Ok(())
    }

    pub fn create_domain(&self, input: &NewDomain, opts: &MutationOptions) -> Result<Domain> {
        let acc = self
            .get_account_by_id(&input.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let plan = self
            .get_plan(&acc.plan_id)?
            .ok_or_else(|| not_found("account plan not found"))?;
        let eff = effective_plan(&plan, &acc);

        let all_domains = self.list_domains(None)?;
        let candidate_name = validate_domain_name(&input.name)?;
        if let Some(taken) = all_domains.iter().find(|d| d.name == candidate_name) {
            let accounts = self.list_stored_accounts(None)?;
            return Err(domain_taken(&taken.name, &taken.account_id, &accounts));
        }
        self.assert_names_free(&all_domains, Some(&acc.id), &[&candidate_name], opts)?;

        let acc_domains: Vec<&Domain> = all_domains
            .iter()
            .filter(|d| d.account_id == acc.id)
            .collect();
        match input.kind {
            DomainKind::Primary => {
                if acc_domains.iter().any(|d| d.kind == DomainKind::Primary) {
                    return Err(conflict("account already has a primary domain"));
                }
            }
            DomainKind::Addon => {
                let used = acc_domains
                    .iter()
                    .filter(|d| d.kind == DomainKind::Addon)
                    .count() as u64;
                assert_cap_available(eff.caps.addon_domains, used, 1, "addonDomains")?;
            }
            DomainKind::Alias => {
                let used = acc_domains
                    .iter()
                    .filter(|d| d.kind == DomainKind::Alias)
                    .count() as u64;
                assert_cap_available(eff.caps.alias_domains, used, 1, "aliasDomains")?;
            }
            DomainKind::Subdomain => {
                let used = acc_domains
                    .iter()
                    .filter(|d| d.kind == DomainKind::Subdomain)
                    .count() as u64;
                assert_cap_available(eff.caps.subdomains, used, 1, "subdomains")?;
            }
        }

        if let Some(pid) = &input.parent_id
            && !acc_domains.iter().any(|d| d.id == *pid)
        {
            return Err(not_found("parent domain not found on account"));
        }

        let valid = validate_domain_file(
            &Domain {
                id: new_id(),
                account_id: acc.id.clone(),
                name: candidate_name,
                kind: input.kind,
                parent_id: input.parent_id.clone(),
                doc_root: input.doc_root.clone(),
                site_type: input.site_type,
                upstream: input.upstream.clone(),
                redirect: input.redirect.clone(),
                php: input.php.clone(),
                wildcard: input.wildcard,
                wildcard_doc_root: input.wildcard_doc_root.clone(),
                certificate_id: input.certificate_id.clone(),
                suspended: input.suspended,
                expires_at: input.expires_at.clone(),
                path_quota_mb: input.path_quota_mb,
                index_files: input.index_files.clone(),
                ipv4: input.ipv4.clone(),
                ipv6: input.ipv6.clone(),
                proxy: input.proxy.clone(),
                force_https: input.force_https,
                site: input.site.clone(),
            },
            &acc,
        )?;
        assert_domain_change(None, &valid, &eff, &self.reserved_loopback_ports()?)?;
        let rel = crate::paths::account_domain(&acc.username, &valid.name);
        self.run_locked_mutation_value("create-domain", opts, |lease| {
            let routes = self.mail_routes_after(&[(&valid.name, &valid.name)])?;
            let backup = routes.as_ref().map(|_| MAIL_ROUTES_FILE);
            lease.record_intent("create-domain", vec![rel.clone()], backup.as_slice())?;
            let written = self
                .path_for(&rel)
                .and_then(|path| lease.write_state_json(&path, &valid, 0o600))
                .and_then(|()| self.write_mail_routes(lease, routes.as_ref()));
            if let Err(err) = written {
                let _ = lease.rollback_intent();
                return Err(err);
            }
            Ok(())
        })?;
        Ok(valid)
    }

    pub fn update_domain(
        &self,
        id: &str,
        patch: &DomainPatch,
        opts: &MutationOptions,
    ) -> Result<Domain> {
        let mut current = self
            .get_domain_by_id(id)?
            .ok_or_else(|| not_found("domain not found"))?;
        let acc = self
            .get_account_by_id(&current.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let plan = self
            .get_plan(&acc.plan_id)?
            .ok_or_else(|| not_found("plan not found"))?;
        let eff = effective_plan(&plan, &acc);
        let before = current.clone();

        if let Some(v) = &patch.doc_root {
            current.doc_root = v.clone();
        }
        if let Some(v) = patch.site_type {
            current.site_type = v;
        }
        if let Some(v) = &patch.upstream {
            current.upstream = v.clone();
        }
        if let Some(v) = &patch.redirect {
            current.redirect = v.clone();
        }
        if let Some(v) = &patch.php {
            current.php = v.clone();
        }
        if let Some(v) = patch.wildcard {
            if v && !current.wildcard && !opts.by_administrator {
                let owners = self.name_owners(&self.list_domains(None)?)?;
                if owners
                    .clashes(&current.name, Some(&acc.id))
                    .next()
                    .is_some()
                {
                    return Err(conflict(format!(
                        "\"*.{}\" also answers for a name of another account or of this server; only the server administrator can turn the wildcard on",
                        current.name
                    )));
                }
            }
            current.wildcard = v;
            if !v {
                current.wildcard_doc_root = None;
            }
        }
        if let Some(v) = &patch.wildcard_doc_root {
            current.wildcard_doc_root = v.clone();
        }
        if let Some(v) = &patch.certificate_id {
            current.certificate_id = v.clone();
        }
        if let Some(v) = patch.suspended {
            current.suspended = v;
        }
        if let Some(v) = &patch.expires_at {
            current.expires_at = v.clone();
        }
        if let Some(v) = patch.path_quota_mb {
            current.path_quota_mb = v;
        }
        if let Some(v) = &patch.index_files {
            current.index_files = v.clone();
        }
        if let Some(v) = patch.force_https {
            current.force_https = v;
        }
        if let Some(v) = &patch.proxy {
            current.proxy = v.clone();
        }
        if let Some(v) = &patch.site {
            current.site = v.clone();
        }
        if let Some(v) = &patch.ipv4 {
            current.ipv4 = v.clone();
        }
        if let Some(v) = &patch.ipv6 {
            current.ipv6 = v.clone();
        }

        let valid = validate_domain_file(&current, &acc)?;
        let reserved = self.reserved_loopback_ports()?;
        assert_domain_change(Some(&before), &valid, &eff, &reserved)?;
        let rel = crate::paths::account_domain(&acc.username, &valid.name);
        self.run_locked_mutation_value("update-domain", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "update-domain",
                &rel,
                &valid,
                0o600,
            )
        })?;
        Ok(valid)
    }

    pub fn delete_domain(&self, id: &str, opts: &MutationOptions) -> Result<()> {
        let valid_id = assert_id(id, "id")?;
        let dom = self
            .get_domain_by_id(&valid_id)?
            .ok_or_else(|| not_found("domain not found"))?;
        if dom.kind == DomainKind::Primary {
            return Err(conflict("cannot delete an account's primary domain"));
        }
        let acc = self
            .get_account_by_id(&dom.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let all_domains = self.list_domains(Some(&dom.account_id))?;
        if all_domains
            .iter()
            .any(|d| d.parent_id.as_deref() == Some(dom.id.as_str()))
        {
            return Err(conflict("delete child aliases/subdomains first"));
        }
        let rel = crate::paths::account_domain(&acc.username, &dom.name);
        let cfg_rel = crate::paths::account_userdata(&acc.username, &dom.id);
        let has_cfg = self.path_for(&cfg_rel)?.exists();
        self.run_locked_mutation_value("delete-domain", opts, |lease| {
            let mut backup = vec![rel.clone()];
            if has_cfg {
                backup.push(cfg_rel.clone());
            }
            let backup_refs: Vec<&str> = backup.iter().map(String::as_str).collect();
            lease.record_intent("delete-domain", Vec::new(), &backup_refs)?;
            for p in &backup {
                let target = self.path_for(p)?;
                if let Err(err) = lease.remove_state_path(&target) {
                    let _ = lease.rollback_intent();
                    return Err(err);
                }
            }
            Ok(())
        })?;
        Ok(())
    }

    /// Whether the account's primary domain may become `new_name`, and what moves with it.
    pub fn plan_primary_rename(&self, account_id: &str, new_name: &str) -> Result<PrimaryRename> {
        let acc = self
            .get_account_by_id(account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        if acc.status != AccountStatus::Active {
            return Err(XpanelError::new(
                ErrorCode::PreconditionFailed,
                format!("cannot rename: account is {:?}", acc.status).to_ascii_lowercase(),
            ));
        }
        let name = validate_domain_name(new_name)?;
        let old = acc.primary_domain.clone();
        if name == old {
            return Err(conflict("new name equals the current primary domain"));
        }
        let all = self.list_domains(None)?;
        let primary = all
            .iter()
            .find(|d| d.account_id == acc.id && d.kind == DomainKind::Primary)
            .ok_or_else(|| not_found("primary domain record not found"))?;
        let suffix = format!(".{old}");
        let mut moves = vec![DomainMove {
            id: primary.id.clone(),
            from: old.clone(),
            to: name.clone(),
        }];
        for d in &all {
            if d.account_id == acc.id
                && d.kind == DomainKind::Subdomain
                && let Some(prefix) = d.name.strip_suffix(&suffix)
            {
                moves.push(DomainMove {
                    id: d.id.clone(),
                    from: d.name.clone(),
                    to: validate_domain_name(&format!("{prefix}.{name}"))?,
                });
            }
        }
        let moving: BTreeSet<&str> = moves.iter().map(|m| m.id.as_str()).collect();
        let taken: BTreeMap<&str, &str> = all
            .iter()
            .filter(|d| !moving.contains(d.id.as_str()))
            .map(|d| (d.name.as_str(), d.account_id.as_str()))
            .collect();
        let mut files = vec![crate::paths::account_file(&acc.username)];
        for m in &moves {
            if let Some(holder) = taken.get(m.to.as_str()) {
                let accounts = self.list_stored_accounts(None)?;
                return Err(domain_taken(&m.to, holder, &accounts));
            }
            files.push(crate::paths::account_domain(&acc.username, &m.from));
            files.push(crate::paths::account_domain(&acc.username, &m.to));
            if let Some(z) = self.get_zone(&m.from)?
                && z.account_id.as_deref() == Some(acc.id.as_str())
            {
                if self.get_zone(&m.to)?.is_some() {
                    return Err(conflict(format!(
                        "cannot rename: a DNS zone for {} already exists",
                        m.to
                    )));
                }
                files.push(paths::zone(Scope::Account(&acc.username), &m.from));
                files.push(paths::zone(Scope::Account(&acc.username), &m.to));
            }
        }
        let users = self.list_stored_service_users(Some(&acc.id))?;
        let moves_address = |address: &str| {
            let moved = users.iter().find(|u| u.login == address);
            moved.is_some_and(|u| moving.contains(u.domain_id.as_str()))
        };
        for u in &users {
            let shares = &u.mail_access.shares;
            if moving.contains(u.domain_id.as_str())
                || shares.iter().any(|s| moves_address(&s.with))
            {
                files.push(crate::paths::account_user(&acc.username, &u.id));
            }
        }
        Ok(PrimaryRename {
            account_id: acc.id,
            previous: old,
            name,
            moves,
            files,
        })
    }

    /// Renames the primary domain as `plan` says, in one journaled mutation: domain files, the
    /// account's primary domain, service user logins and DNS zones. A certificate that does not
    /// cover a new name is unbound so the site never serves a certificate for another name.
    pub fn rename_primary_domain(
        &self,
        plan: &PrimaryRename,
        opts: &MutationOptions,
    ) -> Result<()> {
        if &self.plan_primary_rename(&plan.account_id, &plan.name)? != plan {
            return Err(conflict(
                "the account's domains changed; review the rename again",
            ));
        }
        let names: Vec<&str> = plan.moves.iter().map(|m| m.to.as_str()).collect();
        self.assert_names_free(
            &self.list_domains(None)?,
            Some(&plan.account_id),
            &names,
            opts,
        )?;
        let mut acc = self
            .get_account_by_id(&plan.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let certs = self.list_certificates(Some(&acc.id))?;
        let covers = |cert_id: &str, host: &str| {
            certs.iter().any(|c| {
                c.id == cert_id
                    && c.names.iter().any(|n| {
                        n == host
                            || n.strip_prefix("*.").is_some_and(|w| {
                                host.split_once('.').is_some_and(|(_, rest)| rest == w)
                            })
                    })
            })
        };
        let to_of = |id: &str| plan.moves.iter().find(|m| m.id == id).map(|m| m.to.clone());
        let mut writes: Vec<(String, serde_json::Value, u32)> = Vec::new();
        let mut removes: Vec<String> = Vec::new();
        for mut d in self.list_domains(Some(&acc.id))? {
            let Some(to) = to_of(&d.id) else { continue };
            removes.push(crate::paths::account_domain(&acc.username, &d.name));
            d.name = to;
            if d.certificate_id
                .as_deref()
                .is_some_and(|c| !covers(c, &d.name))
            {
                d.certificate_id = None;
            }
            let d = validate_domain_file(&d, &acc)?;
            writes.push((
                crate::paths::account_domain(&acc.username, &d.name),
                serde_json::to_value(&d).map_err(|e| conflict(e.to_string()))?,
                0o600,
            ));
        }
        for m in &plan.moves {
            let Some(mut z) = self.get_zone(&m.from)? else {
                continue;
            };
            if z.account_id.as_deref() != Some(acc.id.as_str()) {
                continue;
            }
            let (old_fqdn, new_fqdn) = (format!("{}.", m.from), format!("{}.", m.to));
            z.name = m.to.clone();
            for r in &mut z.records {
                r.zone = m.to.clone();
                if r.content == m.from || r.content == old_fqdn {
                    r.content = r.content.replacen(&m.from, &m.to, 1);
                } else if let Some(head) = r.content.strip_suffix(&format!(".{old_fqdn}")) {
                    r.content = format!("{head}.{new_fqdn}");
                } else if let Some(head) = r.content.strip_suffix(&format!(".{}", m.from)) {
                    r.content = format!("{head}.{}", m.to);
                }
            }
            let z = validate_dns_zone_file(&z)?;
            removes.push(paths::zone(Scope::Account(&acc.username), &m.from));
            writes.push((
                paths::zone(Scope::Account(&acc.username), &z.name),
                serde_json::to_value(&z).map_err(|e| conflict(e.to_string()))?,
                0o600,
            ));
        }
        let users = self.list_stored_service_users(Some(&acc.id))?;
        let logins: BTreeMap<String, String> = users
            .iter()
            .filter_map(|u| {
                Some((
                    u.login.clone(),
                    format!("{}@{}", u.local_part, to_of(&u.domain_id)?),
                ))
            })
            .collect();
        for mut u in users {
            let before = u.clone();
            for login in std::iter::once(&mut u.login)
                .chain(u.mail_access.shares.iter_mut().map(|s| &mut s.with))
            {
                if let Some(next) = logins.get(login) {
                    login.clone_from(next);
                }
            }
            if u == before {
                continue;
            }
            writes.push((
                crate::paths::account_user(&acc.username, &u.id),
                serde_json::to_value(&u).map_err(|e| conflict(e.to_string()))?,
                0o640,
            ));
        }
        acc.primary_domain = plan.name.clone();
        let acc = validate_account_file(&acc)?;
        writes.push((
            crate::paths::account_file(&acc.username),
            serde_json::to_value(&acc).map_err(|e| conflict(e.to_string()))?,
            0o600,
        ));
        let written: BTreeSet<&str> = writes.iter().map(|(r, _, _)| r.as_str()).collect();
        removes.retain(|r| !written.contains(r.as_str()));
        let mut created = Vec::new();
        let mut backups = Vec::new();
        for rel in plan.files.iter() {
            if self.path_for(rel)?.exists() {
                backups.push(rel.as_str());
            } else {
                created.push(rel.clone());
            }
        }
        let renamed: Vec<(&str, &str)> = (plan.moves.iter())
            .map(|m| (m.from.as_str(), m.to.as_str()))
            .collect();
        self.run_locked_mutation_value("rename-primary-domain", opts, |lease| {
            let routes = self.mail_routes_after(&renamed)?;
            backups.extend(routes.as_ref().map(|_| MAIL_ROUTES_FILE));
            lease.record_intent("rename-primary-domain", created, &backups)?;
            let result = writes
                .iter()
                .try_for_each(|(rel, v, mode)| {
                    self.path_for(rel)
                        .and_then(|p| lease.write_state_json(&p, v, *mode))
                })
                .and_then(|()| {
                    removes.iter().try_for_each(|rel| {
                        self.path_for(rel)
                            .and_then(|p| lease.remove_state_path(&p))
                            .map(|_| ())
                    })
                })
                .and_then(|()| self.write_mail_routes(lease, routes.as_ref()));
            if let Err(err) = result {
                let _ = lease.rollback_intent();
                return Err(err);
            }
            Ok(())
        })?;
        Ok(())
    }

    fn write_mail_routes(
        &self,
        lease: &mut FileWriterLease,
        routes: Option<&serde_json::Value>,
    ) -> Result<()> {
        let Some(routes) = routes else { return Ok(()) };
        lease.write_state_json(&self.path_for(MAIL_ROUTES_FILE)?, routes, 0o640)
    }

    pub fn list_domain_custom_configs(
        &self,
        account_id: Option<&str>,
    ) -> Result<Vec<DomainCustomConfig>> {
        let accounts = self.list_stored_accounts(None)?;
        let all_domains = self.list_domains(account_id)?;
        let mut out = Vec::new();
        for acc in &accounts {
            if let Some(aid) = account_id
                && acc.id != aid
            {
                continue;
            }
            let domains_by_id: BTreeMap<Id, Domain> = all_domains
                .iter()
                .filter(|d| d.account_id == acc.id)
                .map(|d| (d.id.clone(), d.clone()))
                .collect();
            let raw: Vec<DomainCustomConfig> =
                self.read_collection(&crate::paths::account_userdata_dir(&acc.username))?;
            for cfg in raw {
                out.push(validate_domain_custom_config(&cfg, acc, &domains_by_id)?);
            }
        }
        out.sort_by(|a, b| a.domain_id.cmp(&b.domain_id));
        Ok(out)
    }

    pub fn get_domain_custom_config(&self, domain_id: &str) -> Result<Option<DomainCustomConfig>> {
        let valid_id = assert_id(domain_id, "domainId")?;
        Ok(self
            .list_domain_custom_configs(None)?
            .into_iter()
            .find(|c| c.domain_id == valid_id))
    }

    pub fn upsert_domain_custom_config(
        &self,
        input: &NewDomainCustomConfig,
        opts: &MutationOptions,
    ) -> Result<DomainCustomConfig> {
        let dom = self
            .get_domain_by_id(&input.domain_id)?
            .ok_or_else(|| not_found("domain not found"))?;
        let acc = self
            .get_account_by_id(&dom.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let mut domains_by_id = BTreeMap::new();
        domains_by_id.insert(dom.id.clone(), dom.clone());

        // Checked where it is saved only: a value saved before a rule stays readable.
        xpanel_os::validate::assert_site_responses(&input.responses)?;
        let valid = validate_domain_custom_config(
            &DomainCustomConfig {
                domain_id: dom.id.clone(),
                account_id: acc.id.clone(),
                domain_name: dom.name.clone(),
                responses: input.responses.clone(),
                updated_at: input.updated_at.clone().unwrap_or_else(now_iso_utc),
                updated_by: input
                    .updated_by
                    .clone()
                    .unwrap_or_else(|| "user".to_owned()),
            },
            &acc,
            &domains_by_id,
        )?;
        let rel = crate::paths::account_userdata(&acc.username, &valid.domain_id);
        self.run_locked_mutation_value("upsert-domain-custom-config", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "upsert-domain-custom-config",
                &rel,
                &valid,
                0o600,
            )
        })?;
        Ok(valid)
    }

    pub fn delete_domain_custom_config(
        &self,
        domain_id: &str,
        opts: &MutationOptions,
    ) -> Result<()> {
        let valid_id = assert_id(domain_id, "domainId")?;
        let cfg = self
            .get_domain_custom_config(&valid_id)?
            .ok_or_else(|| not_found(format!("state entry not found: userdata/{valid_id}.json")))?;
        let acc = self
            .get_account_by_id(&cfg.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let rel = crate::paths::account_userdata(&acc.username, &valid_id);
        self.run_locked_mutation_value("delete-domain-custom-config", opts, |lease| {
            Self::remove_entity_locked(
                lease,
                &self.config.root,
                "delete-domain-custom-config",
                &rel,
            )
        })?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Service Users (Mailboxes / FTP / WebDisk) & Mail Domains
    // -----------------------------------------------------------------------

    pub fn list_stored_service_users(
        &self,
        account_id: Option<&str>,
    ) -> Result<Vec<StoredServiceUser>> {
        let accounts = self.list_stored_accounts(None)?;
        let all_domains = self.list_domains(account_id)?;

        let mut out = Vec::new();
        for acc in &accounts {
            if let Some(aid) = account_id
                && acc.id != aid
            {
                continue;
            }
            let domains_by_id: BTreeMap<Id, Domain> = all_domains
                .iter()
                .filter(|d| d.account_id == acc.id)
                .map(|d| (d.id.clone(), d.clone()))
                .collect();
            let raw: Vec<StoredServiceUser> =
                self.read_collection(&crate::paths::account_users_dir(&acc.username))?;
            for u in raw {
                out.push(validate_service_user_file(&u, acc, &domains_by_id)?);
            }
        }
        out.sort_by(|a, b| a.login.cmp(&b.login));
        Ok(out)
    }

    pub fn list_service_users(&self, account_id: Option<&str>) -> Result<Vec<ServiceUser>> {
        Ok(self
            .list_stored_service_users(account_id)?
            .iter()
            .map(ServiceUser::from)
            .collect())
    }

    pub fn get_service_user(&self, id: &str) -> Result<Option<StoredServiceUser>> {
        let valid_id = assert_id(id, "id")?;
        Ok(self
            .list_stored_service_users(None)?
            .into_iter()
            .find(|u| u.id == valid_id))
    }

    pub fn get_service_user_by_login(&self, login: &str) -> Result<Option<StoredServiceUser>> {
        let (local, dom) = parse_service_login(login)?;
        let canonical = format!("{local}@{dom}");
        Ok(self
            .list_stored_service_users(None)?
            .into_iter()
            .find(|u| u.login == canonical))
    }

    pub fn create_service_user(
        &self,
        input: &NewServiceUser,
        opts: &MutationOptions,
    ) -> Result<StoredServiceUser> {
        let acc = self
            .get_account_by_id(&input.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let plan = self
            .get_plan(&acc.plan_id)?
            .ok_or_else(|| not_found("plan not found"))?;
        let eff = effective_plan(&plan, &acc);
        let (local_part, dom_name) = parse_service_login(&input.login)?;

        let acc_domains = self.list_domains(Some(&acc.id))?;
        let domain = acc_domains
            .iter()
            .find(|d| d.name == dom_name)
            .ok_or_else(|| not_found("domain does not belong to account"))?;

        let existing_all = self.list_stored_service_users(None)?;
        let full_login = format!("{local_part}@{}", domain.name);
        if existing_all.iter().any(|u| u.login == full_login) {
            return Err(already_exists(format!(
                "service user \"{full_login}\" already exists"
            )));
        }

        let acc_users: Vec<&StoredServiceUser> = existing_all
            .iter()
            .filter(|u| u.account_id == acc.id)
            .collect();
        if input.services.email {
            let used = acc_users.iter().filter(|u| u.services.email).count() as u64;
            assert_cap_available(eff.caps.mailboxes, used, 1, "mailboxes")?;
        }
        let id = match &input.id {
            Some(i) => assert_id(i, "id")?,
            None => new_id(),
        };
        let valid = validate_service_user_file(
            &StoredServiceUser {
                id,
                account_id: acc.id.clone(),
                domain_id: domain.id.clone(),
                local_part,
                login: full_login,
                password_hash: input.password_hash.clone(),
                services: input.services,
                mailbox_quota_mb: input.mailbox_quota_mb,
                ftp_dir: input.ftp_dir.clone(),
                webdisk_read_only: input.webdisk_read_only,
                ftp_login: input.ftp_login.clone(),
                mail_access: crate::MailAccess::default(),
            },
            &acc,
            &BTreeMap::from([(domain.id.clone(), domain.clone())]),
        )?;
        if valid.is_limited_ftp(&acc.username) {
            let used = acc_users
                .iter()
                .filter(|u| u.is_limited_ftp(&acc.username))
                .count() as u64;
            assert_cap_available(eff.caps.ftp_accounts, used, 1, "ftpAccounts")?;
        }
        assert_service_user_in_plan(&valid, &eff)?;
        let rel = crate::paths::account_user(&acc.username, &valid.id);
        self.run_locked_mutation_value("create-service-user", opts, |lease| {
            if let Some(name) = &valid.ftp_login {
                self.assert_ftp_login_free(name, &acc.id)?;
            }
            // What was shared with an earlier mailbox of this address was for another person.
            let mut owners = Vec::new();
            for mut owner in self.list_stored_service_users(Some(&acc.id))? {
                let held = owner.mail_access.shares.len();
                owner.mail_access.shares.retain(|s| s.with != valid.login);
                if owner.mail_access.shares.len() != held {
                    owners.push((crate::paths::account_user(&acc.username, &owner.id), owner));
                }
            }
            let changed: Vec<&str> = owners.iter().map(|(rel, _)| rel.as_str()).collect();
            lease.record_intent("create-service-user", vec![rel.clone()], &changed)?;
            for (rel, user) in owners.iter().map(|(r, u)| (r, u)).chain([(&rel, &valid)]) {
                lease.write_state_json(&self.path_for(rel)?, user, 0o640)?;
            }
            Ok(())
        })?;
        Ok(valid)
    }

    /// A second FTP name signs in to one login of the server, whatever its capitals, and the name
    /// of an account only to a login of that account. Asked inside the locked mutation that saves
    /// it, so two writers cannot both pass.
    fn assert_ftp_login_free(&self, name: &str, account_id: &str) -> Result<()> {
        let taken = self
            .list_stored_service_users(None)?
            .iter()
            .filter_map(|u| u.ftp_login.as_deref())
            .any(|n| n.eq_ignore_ascii_case(name))
            || self
                .list_stored_accounts(None)?
                .iter()
                .any(|a| a.id != account_id && a.username.eq_ignore_ascii_case(name));
        if taken {
            return Err(already_exists(format!(
                "the FTP name \"{name}\" belongs to another login here"
            ))
            .on_field("ftpLogin"));
        }
        Ok(())
    }

    pub fn update_service_user(
        &self,
        id: &str,
        patch: &ServiceUserPatch,
        opts: &MutationOptions,
    ) -> Result<StoredServiceUser> {
        let mut current = self
            .get_service_user(id)?
            .ok_or_else(|| not_found("service user not found"))?;
        let acc = self
            .get_account_by_id(&current.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let plan = self
            .get_plan(&acc.plan_id)?
            .ok_or_else(|| not_found("plan not found"))?;
        let eff = effective_plan(&plan, &acc);
        let dom = self
            .get_domain_by_id(&current.domain_id)?
            .ok_or_else(|| not_found("domain not found"))?;
        let mut domains_by_id = BTreeMap::new();
        domains_by_id.insert(dom.id.clone(), dom);

        let saved_quota = current.mailbox_quota_mb;
        if let Some(services) = patch.services {
            current.services = services;
        }
        if let Some(q) = patch.mailbox_quota_mb {
            current.mailbox_quota_mb = q;
        }
        if let Some(dir) = &patch.ftp_dir {
            current.ftp_dir = dir.clone();
        }
        if let Some(ro) = patch.webdisk_read_only {
            current.webdisk_read_only = ro;
        }
        if patch.remove_ftp_login {
            current.ftp_login = None;
        }
        if let Some(pw) = &patch.password_hash {
            let next = assert_service_hash(pw)?;
            // A new password is the answer to a lost device: nothing older opens the mailbox.
            if next != current.password_hash {
                current.mail_access.app_passwords.clear();
                current.mail_access.app_passwords_only = false;
            }
            current.password_hash = next;
        }

        let valid = validate_service_user_file(&current, &acc, &domains_by_id)?;
        if patch.mailbox_quota_mb.is_some_and(|q| q != saved_quota) {
            assert_service_user_in_plan(&valid, &eff)?;
        }
        let rel = crate::paths::account_user(&acc.username, &valid.id);
        self.run_locked_mutation_value("update-service-user", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "update-service-user",
                &rel,
                &valid,
                0o640,
            )
        })?;
        Ok(valid)
    }

    /// Changes what opens a mailbox besides its password and who else sees it. `change` gets the
    /// saved record, read under the lock, so two changes at once both stay.
    pub fn change_mail_access(
        &self,
        id: &str,
        opts: &MutationOptions,
        change: impl FnOnce(&mut crate::MailAccess) -> Result<()>,
    ) -> Result<StoredServiceUser> {
        let (user, _) = self.run_locked_mutation("change-mail-access", opts, |lease| {
            let mut user = self
                .get_service_user(id)?
                .filter(|u| u.services.email)
                .ok_or_else(|| not_found("mailbox not found"))?;
            let before = user.mail_access.shares.clone();
            change(&mut user.mail_access)?;
            user.mail_access = user.mail_access.validated(&user.login)?;
            let mailboxes = self.list_stored_service_users(Some(&user.account_id))?;
            for share in &user.mail_access.shares {
                let known = mailboxes
                    .iter()
                    .any(|m| m.services.email && m.login == share.with);
                if !known && !before.contains(share) {
                    return Err(not_found(format!(
                        "{} is not a mailbox of this account",
                        share.with
                    ))
                    .on_field("shares"));
                }
            }
            let acc = self
                .get_account_by_id(&user.account_id)?
                .ok_or_else(|| not_found("account not found"))?;
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "change-mail-access",
                &crate::paths::account_user(&acc.username, &user.id),
                &user,
                0o640,
            )?;
            Ok(user)
        })?;
        Ok(user)
    }

    pub fn delete_service_user(&self, id: &str, opts: &MutationOptions) -> Result<()> {
        let valid_id = assert_id(id, "id")?;
        let user = self
            .get_service_user(&valid_id)?
            .ok_or_else(|| not_found("service user not found"))?;
        let acc = self
            .get_account_by_id(&user.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let rel = crate::paths::account_user(&acc.username, &valid_id);
        self.run_locked_mutation_value("delete-service-user", opts, |lease| {
            Self::remove_entity_locked(lease, &self.config.root, "delete-service-user", &rel)
        })?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Databases & Users (MariaDB + PostgreSQL)
    // -----------------------------------------------------------------------

    /// Database names are unique across MariaDB and PostgreSQL whatever their capitals, so one
    /// name means one database; a rename that changes only capitals is refused too. Asked inside
    /// the locked mutation that saves the name, so two writers cannot both pass.
    fn assert_database_name_free(&self, name: &str) -> Result<()> {
        let taken = self
            .list_databases(None)?
            .into_iter()
            .chain(self.list_postgresql_databases(None)?)
            .any(|d| d.name.eq_ignore_ascii_case(name));
        if taken {
            return Err(already_exists(format!(
                "database \"{name}\" already exists"
            )));
        }
        Ok(())
    }

    pub fn list_databases(&self, account_id: Option<&str>) -> Result<Vec<Database>> {
        let accounts = self.list_stored_accounts(None)?;
        let mut out = Vec::new();
        for acc in &accounts {
            if let Some(aid) = account_id
                && acc.id != aid
            {
                continue;
            }
            let raw: Vec<Database> = self.read_collection(&crate::paths::account_databases_dir(
                &acc.username,
                crate::paths::DatabaseEngine::Mariadb,
            ))?;
            for d in raw {
                out.push(validate_database_file(&d, acc)?);
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    pub fn get_database(&self, id: &str) -> Result<Option<Database>> {
        let valid_id = assert_id(id, "id")?;
        Ok(self
            .list_databases(None)?
            .into_iter()
            .find(|d| d.id == valid_id))
    }

    /// The first saved MariaDB name that is `username` or `<username>_...`, whatever its capitals,
    /// with its kind: a new account of that name would take it for its own. Those of the account
    /// `but` do not count.
    pub fn mariadb_name_under(
        &self,
        username: &str,
        but: Option<&str>,
    ) -> Result<Option<(&'static str, String)>> {
        let foreign = |account_id: &str| Some(account_id) != but;
        let databases = self.list_databases(None)?.into_iter();
        let users = self.list_stored_database_users(None)?.into_iter();
        Ok(databases
            .filter(|d| foreign(&d.account_id))
            .map(|d| ("database", d.name))
            .chain(
                users
                    .filter(|u| foreign(&u.account_id))
                    .map(|u| ("database-user", u.name)),
            )
            .find(|(_, n)| {
                n.split('_')
                    .next()
                    .is_some_and(|head| head.eq_ignore_ascii_case(username))
            }))
    }

    /// A name that came with an import, a transfer or a map of the server stays as it was
    /// written, outside the names this server reserves (`mariadb_name_keeps`) and the names of
    /// every other account: its username and `<username>_...`, whatever their capitals.
    pub fn kept_name(&self, acc: &StoredAccount, name: String) -> Result<String> {
        if !mariadb_name_keeps(&name) {
            let prefix = &acc.username;
            return Err(validation(format!(
                "{name} cannot be kept as it is: this server reserves that name; rename it to start with {prefix}_"
            )));
        }
        let head = name.split('_').next().unwrap_or_default();
        if !head.eq_ignore_ascii_case(&acc.username)
            && self
                .list_stored_accounts(None)?
                .iter()
                .any(|a| a.username.eq_ignore_ascii_case(head))
        {
            return Err(validation(format!(
                "{name} is among the names of account {head}"
            )));
        }
        Ok(name)
    }

    /// A database made in the panel: its name carries the account's prefix.
    pub fn create_database(
        &self,
        account_id: &str,
        name: &str,
        opts: &MutationOptions,
    ) -> Result<Database> {
        self.add_database(account_id, name, false, opts)
    }

    /// A database that came with an import, a transfer or a map of the server: its name is kept.
    pub fn keep_database(
        &self,
        account_id: &str,
        name: &str,
        opts: &MutationOptions,
    ) -> Result<Database> {
        self.add_database(account_id, name, true, opts)
    }

    fn add_database(
        &self,
        account_id: &str,
        name: &str,
        kept: bool,
        opts: &MutationOptions,
    ) -> Result<Database> {
        let acc = self
            .get_account_by_id(account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let plan = self
            .get_plan(&acc.plan_id)?
            .ok_or_else(|| not_found("plan not found"))?;
        let eff = effective_plan(&plan, &acc);
        let existing = self.list_databases(Some(&acc.id))?;
        assert_cap_available(eff.caps.databases, existing.len() as u64, 1, "databases")?;

        let db_name = if kept {
            self.kept_name(&acc, assert_mariadb_name(name)?)?
        } else {
            assert_db_name_owned(&acc.username, name)?
        };

        let db = validate_database_file(
            &Database {
                id: new_id(),
                account_id: acc.id.clone(),
                engine: DatabaseEngine::Mariadb,
                name: db_name,
                owner: None,
                trashed_at: None,
                snapshot_schedule: None,
            },
            &acc,
        )?;
        let rel = crate::paths::account_database(
            &acc.username,
            crate::paths::DatabaseEngine::Mariadb,
            &db.name,
        );
        self.run_locked_mutation_value("create-database", opts, |lease| {
            self.assert_database_name_free(&db.name)?;
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "create-database",
                &rel,
                &db,
                0o600,
            )
        })?;
        Ok(db)
    }

    /// Moves a database to the trash (`Some(at)`) or restores it (`None`). The data stays; the
    /// host loses every grant on a trashed database.
    pub fn set_database_trashed(
        &self,
        id: &str,
        trashed_at: Option<String>,
        opts: &MutationOptions,
    ) -> Result<Database> {
        let valid_id = assert_id(id, "id")?;
        let mut db = self
            .get_database(&valid_id)?
            .ok_or_else(|| not_found("database not found"))?;
        let acc = self
            .get_account_by_id(&db.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        db.trashed_at = trashed_at;
        let db = validate_database_file(&db, &acc)?;
        let rel = crate::paths::account_database(
            &acc.username,
            crate::paths::DatabaseEngine::Mariadb,
            &db.name,
        );
        self.run_locked_mutation_value("set-database-trashed", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "set-database-trashed",
                &rel,
                &db,
                0o600,
            )
        })?;
        Ok(db)
    }

    /// Saves when the server takes snapshots of a database of either engine; `None` ends them.
    pub fn set_snapshot_schedule(
        &self,
        id: &str,
        schedule: Option<SnapshotSchedule>,
        opts: &MutationOptions,
    ) -> Result<Database> {
        let valid_id = assert_id(id, "id")?;
        let mut db = match self.get_database(&valid_id)? {
            Some(db) => db,
            None => self
                .get_postgresql_database(&valid_id)?
                .ok_or_else(|| not_found("database not found"))?,
        };
        let acc = self
            .get_account_by_id(&db.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        db.snapshot_schedule = schedule;
        let (db, engine) = match db.engine {
            DatabaseEngine::Mariadb => (
                validate_database_file(&db, &acc)?,
                crate::paths::DatabaseEngine::Mariadb,
            ),
            DatabaseEngine::Postgresql => {
                let owners: BTreeSet<String> = self
                    .list_stored_postgresql_users(Some(&acc.id))?
                    .into_iter()
                    .map(|u| u.name)
                    .collect();
                (
                    validate_postgresql_database_file(&db, &acc, &owners)?,
                    crate::paths::DatabaseEngine::Postgresql,
                )
            }
        };
        let rel = crate::paths::account_database(&acc.username, engine, &db.name);
        self.run_locked_mutation_value("set-snapshot-schedule", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "set-snapshot-schedule",
                &rel,
                &db,
                0o600,
            )
        })?;
        Ok(db)
    }

    /// Gives a database a new name. Grants refer to the database id, so they follow it.
    pub fn rename_database(
        &self,
        id: &str,
        new_name: &str,
        opts: &MutationOptions,
    ) -> Result<Database> {
        let valid_id = assert_id(id, "id")?;
        let mut db = self
            .get_database(&valid_id)?
            .ok_or_else(|| not_found("database not found"))?;
        let acc = self
            .get_account_by_id(&db.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        if db.trashed_at.is_some() {
            return Err(conflict(
                "restore the database from the trash before renaming it",
            ));
        }
        let name = assert_db_name_owned(&acc.username, new_name)?;
        let old_rel = crate::paths::account_database(
            &acc.username,
            crate::paths::DatabaseEngine::Mariadb,
            &db.name,
        );
        db.name = name;
        let db = validate_database_file(&db, &acc)?;
        let new_rel = crate::paths::account_database(
            &acc.username,
            crate::paths::DatabaseEngine::Mariadb,
            &db.name,
        );
        self.run_locked_mutation_value("rename-database", opts, |lease| {
            self.assert_database_name_free(&db.name)?;
            lease.record_intent(
                "rename-database",
                Vec::new(),
                &[old_rel.as_str(), new_rel.as_str()],
            )?;
            let result = self
                .path_for(&new_rel)
                .and_then(|p| lease.write_state_json(&p, &db, 0o600))
                .and_then(|()| self.path_for(&old_rel))
                .and_then(|p| lease.remove_state_path(&p));
            if let Err(err) = result {
                let _ = lease.rollback_intent();
                return Err(err);
            }
            Ok(())
        })?;
        Ok(db)
    }

    pub fn delete_database(&self, id: &str, opts: &MutationOptions) -> Result<()> {
        let valid_id = assert_id(id, "id")?;
        let db = self
            .get_database(&valid_id)?
            .ok_or_else(|| not_found("database not found"))?;
        let acc = self
            .get_account_by_id(&db.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let mut users_to_update = self.list_stored_database_users(Some(&db.account_id))?;
        users_to_update.retain(|u| u.grants.iter().any(|g| g.database_id == db.id));
        for u in &mut users_to_update {
            u.grants.retain(|g| g.database_id != db.id);
        }

        let db_rel = crate::paths::account_database(
            &acc.username,
            crate::paths::DatabaseEngine::Mariadb,
            &db.name,
        );
        self.run_locked_mutation_value("delete-database", opts, |lease| {
            let mut backup = vec![db_rel.clone()];
            for u in &users_to_update {
                backup.push(crate::paths::account_database_user(
                    &acc.username,
                    crate::paths::DatabaseEngine::Mariadb,
                    &u.name,
                ));
            }
            let backup_refs: Vec<&str> = backup.iter().map(String::as_str).collect();
            lease.record_intent("delete-database", Vec::new(), &backup_refs)?;
            // The grants go first: a reader never meets one on a database that is gone.
            for u in &users_to_update {
                let u_path = self.path_for(&crate::paths::account_database_user(
                    &acc.username,
                    crate::paths::DatabaseEngine::Mariadb,
                    &u.name,
                ))?;
                if let Err(err) = lease.write_state_json(&u_path, u, 0o640) {
                    let _ = lease.rollback_intent();
                    return Err(err);
                }
            }
            let db_path = self.path_for(&db_rel)?;
            if let Err(err) = lease.remove_state_path(&db_path) {
                let _ = lease.rollback_intent();
                return Err(err);
            }
            Ok(())
        })?;
        Ok(())
    }

    /// The databases and their users are read one after the other. A change saved between the two
    /// reads looks like a grant on a foreign database, so they are read once more.
    pub fn list_stored_database_users(
        &self,
        account_id: Option<&str>,
    ) -> Result<Vec<StoredDatabaseUser>> {
        self.read_database_users(account_id)
            .or_else(|_| self.read_database_users(account_id))
    }

    fn read_database_users(&self, account_id: Option<&str>) -> Result<Vec<StoredDatabaseUser>> {
        let accounts = self.list_stored_accounts(None)?;
        let all_dbs = self.list_databases(account_id)?;
        let mut out = Vec::new();
        for acc in &accounts {
            if let Some(aid) = account_id
                && acc.id != aid
            {
                continue;
            }
            let dbs_by_id: BTreeMap<Id, Database> = all_dbs
                .iter()
                .filter(|d| d.account_id == acc.id)
                .map(|d| (d.id.clone(), d.clone()))
                .collect();
            let raw: Vec<StoredDatabaseUser> =
                self.read_collection(&crate::paths::account_database_users_dir(
                    &acc.username,
                    crate::paths::DatabaseEngine::Mariadb,
                ))?;
            for u in raw {
                out.push(validate_database_user_file(&u, acc, &dbs_by_id)?);
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    pub fn list_database_users(&self, account_id: Option<&str>) -> Result<Vec<DatabaseUser>> {
        Ok(self
            .list_stored_database_users(account_id)?
            .iter()
            .map(DatabaseUser::from)
            .collect())
    }

    pub fn get_database_user(&self, id: &str) -> Result<Option<StoredDatabaseUser>> {
        let valid_id = assert_id(id, "id")?;
        Ok(self
            .list_stored_database_users(None)?
            .into_iter()
            .find(|u| u.id == valid_id))
    }

    /// A database user made in the panel: its name carries the account's prefix.
    pub fn create_database_user(
        &self,
        input: &NewDatabaseUser,
        opts: &MutationOptions,
    ) -> Result<StoredDatabaseUser> {
        self.add_database_user(input, false, opts)
    }

    /// A database user that came with an import, a transfer or a map of the server: its name
    /// is kept.
    pub fn keep_database_user(
        &self,
        input: &NewDatabaseUser,
        opts: &MutationOptions,
    ) -> Result<StoredDatabaseUser> {
        self.add_database_user(input, true, opts)
    }

    fn add_database_user(
        &self,
        input: &NewDatabaseUser,
        kept: bool,
        opts: &MutationOptions,
    ) -> Result<StoredDatabaseUser> {
        let acc = self
            .get_account_by_id(&input.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let name = if kept {
            self.kept_name(&acc, assert_mariadb_user_name(&input.name)?)?
        } else {
            let suffix = input
                .name
                .strip_prefix(&format!("{}_", acc.username))
                .unwrap_or(&input.name);
            db_user_name(&acc.username, suffix)?
        };
        if name.eq_ignore_ascii_case(MARIADB_EVENT_SCHEDULER) {
            return Err(validation(format!(
                "{name} is an account of MariaDB itself"
            )));
        }
        let (auth_plugin, auth_string) =
            assert_db_auth(input.auth_plugin.as_deref(), &input.auth_string)?;
        let dbs_by_id: BTreeMap<Id, Database> = self
            .list_databases(Some(&acc.id))?
            .into_iter()
            .map(|d| (d.id.clone(), d))
            .collect();
        let grants = match &input.initial_grant {
            Some(g) => vec![DatabaseGrant {
                database_id: assert_id(&g.database_id, "databaseId")?,
                privileges: assert_db_privileges(&g.privileges)?,
            }],
            None => Vec::new(),
        };
        let valid = validate_database_user_file(
            &StoredDatabaseUser {
                id: new_id(),
                account_id: acc.id.clone(),
                name,
                auth_plugin,
                auth_string,
                grants,
            },
            &acc,
            &dbs_by_id,
        )?;
        let rel = crate::paths::account_database_user(
            &acc.username,
            crate::paths::DatabaseEngine::Mariadb,
            &valid.name,
        );
        // Asked under the lock, so two writers cannot both save one name.
        self.run_locked_mutation_value("create-database-user", opts, |lease| {
            if self
                .list_stored_database_users(None)?
                .iter()
                .any(|u| u.name.eq_ignore_ascii_case(&valid.name))
            {
                return Err(already_exists(format!(
                    "database user \"{}\" already exists",
                    valid.name
                )));
            }
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "create-database-user",
                &rel,
                &valid,
                0o640,
            )
        })?;
        Ok(valid)
    }

    pub fn update_database_user_password(
        &self,
        id: &str,
        auth_string: &str,
        auth_plugin: Option<&str>,
        opts: &MutationOptions,
    ) -> Result<StoredDatabaseUser> {
        let mut current = self
            .get_database_user(id)?
            .ok_or_else(|| not_found("database user not found"))?;
        let acc = self
            .get_account_by_id(&current.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let (plugin, hash) =
            assert_db_auth(auth_plugin.or(Some(&current.auth_plugin)), auth_string)?;
        current.auth_plugin = plugin;
        current.auth_string = hash;
        let rel = crate::paths::account_database_user(
            &acc.username,
            crate::paths::DatabaseEngine::Mariadb,
            &current.name,
        );
        self.run_locked_mutation_value("update-database-user-password", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "update-database-user-password",
                &rel,
                &current,
                0o640,
            )
        })?;
        Ok(current)
    }

    pub fn set_database_user_grants(
        &self,
        id: &str,
        grants: Vec<DatabaseGrant>,
        opts: &MutationOptions,
    ) -> Result<StoredDatabaseUser> {
        let mut current = self
            .get_database_user(id)?
            .ok_or_else(|| not_found("database user not found"))?;
        let acc = self
            .get_account_by_id(&current.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let dbs_by_id: BTreeMap<Id, Database> = self
            .list_databases(Some(&acc.id))?
            .into_iter()
            .map(|d| (d.id.clone(), d))
            .collect();
        current.grants = grants;
        let valid = validate_database_user_file(&current, &acc, &dbs_by_id)?;
        let rel = crate::paths::account_database_user(
            &acc.username,
            crate::paths::DatabaseEngine::Mariadb,
            &valid.name,
        );
        self.run_locked_mutation_value("set-database-user-grants", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "set-database-user-grants",
                &rel,
                &valid,
                0o640,
            )
        })?;
        Ok(valid)
    }

    pub fn delete_database_user(&self, id: &str, opts: &MutationOptions) -> Result<()> {
        let valid_id = assert_id(id, "id")?;
        let user = self
            .get_database_user(&valid_id)?
            .ok_or_else(|| not_found("database user not found"))?;
        let acc = self
            .get_account_by_id(&user.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let rel = crate::paths::account_database_user(
            &acc.username,
            crate::paths::DatabaseEngine::Mariadb,
            &user.name,
        );
        self.run_locked_mutation_value("delete-database-user", opts, |lease| {
            Self::remove_entity_locked(lease, &self.config.root, "delete-database-user", &rel)
        })?;
        Ok(())
    }

    // PostgreSQL

    pub fn list_stored_postgresql_users(
        &self,
        account_id: Option<&str>,
    ) -> Result<Vec<StoredPostgresqlUser>> {
        let accounts = self.list_stored_accounts(None)?;
        let mut out = Vec::new();
        for acc in &accounts {
            if let Some(aid) = account_id
                && acc.id != aid
            {
                continue;
            }
            let raw: Vec<StoredPostgresqlUser> =
                self.read_collection(&crate::paths::account_database_users_dir(
                    &acc.username,
                    crate::paths::DatabaseEngine::Postgresql,
                ))?;
            for u in raw {
                out.push(validate_postgresql_user_file(&u, acc)?);
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// Accounts that are not being removed and have no PostgreSQL role yet.
    pub fn accounts_without_postgresql_role(&self) -> Result<Vec<StoredAccount>> {
        let with_role: BTreeSet<Id> = self
            .list_stored_postgresql_users(None)?
            .into_iter()
            .map(|u| u.account_id)
            .collect();
        Ok(self
            .list_stored_accounts(None)?
            .into_iter()
            .filter(|a| a.status != AccountStatus::Terminating && !with_role.contains(&a.id))
            .collect())
    }

    pub fn list_postgresql_users(&self, account_id: Option<&str>) -> Result<Vec<PostgresqlUser>> {
        Ok(self
            .list_stored_postgresql_users(account_id)?
            .iter()
            .map(PostgresqlUser::from)
            .collect())
    }

    pub fn get_postgresql_user(&self, id: &str) -> Result<Option<StoredPostgresqlUser>> {
        let valid_id = assert_id(id, "id")?;
        Ok(self
            .list_stored_postgresql_users(None)?
            .into_iter()
            .find(|u| u.id == valid_id))
    }

    pub fn create_postgresql_user(
        &self,
        account_id: &str,
        name: &str,
        auth_string: &str,
        opts: &MutationOptions,
    ) -> Result<StoredPostgresqlUser> {
        let acc = self
            .get_account_by_id(account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let role = assert_postgresql_role_name(&acc.username, name)?;
        if self
            .list_stored_postgresql_users(None)?
            .iter()
            .any(|u| u.name == role)
        {
            return Err(already_exists(format!(
                "PostgreSQL user \"{role}\" already exists"
            )));
        }
        let valid = validate_postgresql_user_file(
            &StoredPostgresqlUser {
                id: new_id(),
                account_id: acc.id.clone(),
                name: role,
                auth_plugin: "scram-sha-256".to_owned(),
                auth_string: assert_postgresql_verifier(auth_string)?,
            },
            &acc,
        )?;
        let rel = crate::paths::account_database_user(
            &acc.username,
            crate::paths::DatabaseEngine::Postgresql,
            &valid.name,
        );
        self.run_locked_mutation_value("create-postgresql-user", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "create-postgresql-user",
                &rel,
                &valid,
                0o640,
            )
        })?;
        Ok(valid)
    }

    pub fn update_postgresql_user_password(
        &self,
        id: &str,
        auth_string: &str,
        opts: &MutationOptions,
    ) -> Result<StoredPostgresqlUser> {
        let mut current = self
            .get_postgresql_user(id)?
            .ok_or_else(|| not_found("PostgreSQL user not found"))?;
        let acc = self
            .get_account_by_id(&current.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        current.auth_string = assert_postgresql_verifier(auth_string)?;
        let rel = crate::paths::account_database_user(
            &acc.username,
            crate::paths::DatabaseEngine::Postgresql,
            &current.name,
        );
        self.run_locked_mutation_value("update-postgresql-user-password", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "update-postgresql-user-password",
                &rel,
                &current,
                0o640,
            )
        })?;
        Ok(current)
    }

    pub fn delete_postgresql_user(&self, id: &str, opts: &MutationOptions) -> Result<()> {
        let valid_id = assert_id(id, "id")?;
        let user = self
            .get_postgresql_user(&valid_id)?
            .ok_or_else(|| not_found("PostgreSQL user not found"))?;
        let acc = self
            .get_account_by_id(&user.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        if self
            .list_postgresql_databases(Some(&user.account_id))?
            .iter()
            .any(|d| d.owner.as_deref() == Some(user.name.as_str()))
        {
            return Err(conflict("PostgreSQL user owns one or more databases"));
        }
        let rel = crate::paths::account_database_user(
            &acc.username,
            crate::paths::DatabaseEngine::Postgresql,
            &user.name,
        );
        self.run_locked_mutation_value("delete-postgresql-user", opts, |lease| {
            Self::remove_entity_locked(lease, &self.config.root, "delete-postgresql-user", &rel)
        })?;
        Ok(())
    }

    pub fn list_postgresql_databases(&self, account_id: Option<&str>) -> Result<Vec<Database>> {
        let accounts = self.list_stored_accounts(None)?;
        let users = self.list_stored_postgresql_users(account_id)?;
        let mut owners_by_acc: BTreeMap<Id, BTreeSet<String>> = BTreeMap::new();
        for u in users {
            owners_by_acc
                .entry(u.account_id)
                .or_default()
                .insert(u.name);
        }
        let mut out = Vec::new();
        for acc in &accounts {
            if let Some(aid) = account_id
                && acc.id != aid
            {
                continue;
            }
            let owners = owners_by_acc.get(&acc.id).cloned().unwrap_or_default();
            let raw: Vec<Database> = self.read_collection(&crate::paths::account_databases_dir(
                &acc.username,
                crate::paths::DatabaseEngine::Postgresql,
            ))?;
            for d in raw {
                out.push(validate_postgresql_database_file(&d, acc, &owners)?);
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    pub fn get_postgresql_database(&self, id: &str) -> Result<Option<Database>> {
        let valid_id = assert_id(id, "id")?;
        Ok(self
            .list_postgresql_databases(None)?
            .into_iter()
            .find(|d| d.id == valid_id))
    }

    pub fn create_postgresql_database(
        &self,
        account_id: &str,
        name: &str,
        owner: Option<&str>,
        opts: &MutationOptions,
    ) -> Result<Database> {
        let acc = self
            .get_account_by_id(account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let plan = self
            .get_plan(&acc.plan_id)?
            .ok_or_else(|| not_found("plan not found"))?;
        let eff = effective_plan(&plan, &acc);
        let existing_total = self.list_databases(Some(&acc.id))?.len()
            + self.list_postgresql_databases(Some(&acc.id))?.len();
        assert_cap_available(eff.caps.databases, existing_total as u64, 1, "databases")?;

        let pg_users = self.list_stored_postgresql_users(Some(&acc.id))?;
        let owners: BTreeSet<String> = pg_users.iter().map(|u| u.name.clone()).collect();
        let chosen_owner = owner
            .map(|o| o.to_owned())
            .or_else(|| pg_users.first().map(|u| u.name.clone()))
            .ok_or_else(|| validation("create a PostgreSQL user before creating a database"))?;
        let db_name = assert_db_name_owned(&acc.username, name)?;

        let valid = validate_postgresql_database_file(
            &Database {
                id: new_id(),
                account_id: acc.id.clone(),
                engine: DatabaseEngine::Postgresql,
                name: db_name,
                owner: Some(chosen_owner),
                trashed_at: None,
                snapshot_schedule: None,
            },
            &acc,
            &owners,
        )?;
        let rel = crate::paths::account_database(
            &acc.username,
            crate::paths::DatabaseEngine::Postgresql,
            &valid.name,
        );
        self.run_locked_mutation_value("create-postgresql-database", opts, |lease| {
            self.assert_database_name_free(&valid.name)?;
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "create-postgresql-database",
                &rel,
                &valid,
                0o600,
            )
        })?;
        Ok(valid)
    }

    /// Moves a PostgreSQL database to the trash (`Some(at)`) or restores it (`None`).
    pub fn set_postgresql_database_trashed(
        &self,
        id: &str,
        trashed_at: Option<String>,
        opts: &MutationOptions,
    ) -> Result<Database> {
        let valid_id = assert_id(id, "id")?;
        let mut db = self
            .get_postgresql_database(&valid_id)?
            .ok_or_else(|| not_found("PostgreSQL database not found"))?;
        let acc = self
            .get_account_by_id(&db.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let owners: BTreeSet<String> = self
            .list_stored_postgresql_users(Some(&acc.id))?
            .into_iter()
            .map(|u| u.name)
            .collect();
        db.trashed_at = trashed_at;
        let db = validate_postgresql_database_file(&db, &acc, &owners)?;
        let rel = crate::paths::account_database(
            &acc.username,
            crate::paths::DatabaseEngine::Postgresql,
            &db.name,
        );
        self.run_locked_mutation_value("set-postgresql-database-trashed", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "set-postgresql-database-trashed",
                &rel,
                &db,
                0o600,
            )
        })?;
        Ok(db)
    }

    pub fn delete_postgresql_database(&self, id: &str, opts: &MutationOptions) -> Result<()> {
        let valid_id = assert_id(id, "id")?;
        let db = self
            .get_postgresql_database(&valid_id)?
            .ok_or_else(|| not_found("PostgreSQL database not found"))?;
        let acc = self
            .get_account_by_id(&db.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let rel = crate::paths::account_database(
            &acc.username,
            crate::paths::DatabaseEngine::Postgresql,
            &db.name,
        );
        self.run_locked_mutation_value("delete-postgresql-database", opts, |lease| {
            Self::remove_entity_locked(lease, &self.config.root, "delete-postgresql-database", &rel)
        })?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // SSL Certificates, DNS Zones & Cron Jobs
    // -----------------------------------------------------------------------

    pub fn list_certificates(&self, account_id: Option<&str>) -> Result<Vec<StoredCertificate>> {
        let raw: Vec<StoredCertificate> =
            self.read_collections(self.holding_rels(paths::certificates_dir)?)?;
        let mut out = Vec::new();
        for c in raw {
            if let Some(aid) = account_id
                && c.account_id.as_deref() != Some(aid)
            {
                continue;
            }
            out.push(validate_certificate_file(&c)?);
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    pub fn get_certificate(&self, id: &str) -> Result<Option<StoredCertificate>> {
        let valid_id = assert_id(id, "id")?;
        let Some(rel) =
            self.existing_rel(self.holding_rels(|s| paths::certificate(s, &valid_id))?)?
        else {
            return Ok(None);
        };
        let Some(raw) = self.read_json::<StoredCertificate>(&rel)? else {
            return Ok(None);
        };
        Ok(Some(validate_certificate_file(&raw)?))
    }

    pub fn upsert_certificate(
        &self,
        input: &NewCertificate,
        opts: &MutationOptions,
    ) -> Result<StoredCertificate> {
        let id = match &input.id {
            Some(i) => assert_id(i, "id")?,
            None => new_id(),
        };
        let valid = validate_certificate_file(&StoredCertificate {
            id,
            account_id: input.account_id.clone(),
            names: input.names.clone(),
            source: input.source,
            challenge: input.challenge,
            not_before: input.not_before.clone(),
            not_after: input.not_after.clone(),
            auto_renew: input.auto_renew,
            cert_path: input.cert_path.clone(),
            key_path: input.key_path.clone(),
            chain_path: input.chain_path.clone(),
            fingerprint_sha256: input.fingerprint_sha256.clone(),
            last_error: None,
            renewed_at: Some(now_iso_utc()),
        })?;
        let rel = self.holder_rel(valid.account_id.as_deref(), |s| {
            paths::certificate(s, &valid.id)
        })?;
        let previous =
            self.existing_rel(self.holding_rels(|s| paths::certificate(s, &valid.id))?)?;
        self.write_moved_entity(
            "upsert-certificate",
            &rel,
            previous.as_deref(),
            &valid,
            opts,
        )?;
        Ok(valid)
    }

    pub fn delete_certificate(&self, id: &str, opts: &MutationOptions) -> Result<()> {
        let valid_id = assert_id(id, "id")?;
        let rel = self.certificate_file(&valid_id)?;
        self.run_locked_mutation_value("delete-certificate", opts, |lease| {
            Self::remove_entity_locked(lease, &self.config.root, "delete-certificate", &rel)
        })?;
        Ok(())
    }

    pub fn list_zones(&self, account_id: Option<&str>) -> Result<Vec<DnsZoneState>> {
        let raw: Vec<DnsZoneState> = self.read_collections(self.holding_rels(paths::zones_dir)?)?;
        let mut out = Vec::new();
        for z in raw {
            if let Some(aid) = account_id
                && z.account_id.as_deref() != Some(aid)
            {
                continue;
            }
            out.push(validate_dns_zone_file(&z)?);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    pub fn get_zone(&self, name: &str) -> Result<Option<DnsZoneState>> {
        let zone_name = validate_domain_name(name)?;
        let Some(rel) = self.existing_rel(self.holding_rels(|s| paths::zone(s, &zone_name))?)?
        else {
            return Ok(None);
        };
        let Some(raw) = self.read_json::<DnsZoneState>(&rel)? else {
            return Ok(None);
        };
        Ok(Some(validate_dns_zone_file(&raw)?))
    }

    pub fn upsert_zone(&self, zone: &DnsZoneState, opts: &MutationOptions) -> Result<DnsZoneState> {
        let valid = validate_dns_zone_file(zone)?;
        let rel = self.holder_rel(valid.account_id.as_deref(), |s| paths::zone(s, &valid.name))?;
        let previous = self.existing_rel(self.holding_rels(|s| paths::zone(s, &valid.name))?)?;
        self.write_moved_entity("upsert-zone", &rel, previous.as_deref(), &valid, opts)?;
        Ok(valid)
    }

    pub fn delete_zone(&self, name: &str, opts: &MutationOptions) -> Result<()> {
        let zone_name = validate_domain_name(name)?;
        let rel = self.zone_file(&zone_name)?;
        self.run_locked_mutation_value("delete-zone", opts, |lease| {
            Self::remove_entity_locked(lease, &self.config.root, "delete-zone", &rel)
        })?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_dns_record(
        &self,
        zone_name: &str,
        name: &str,
        rtype: DnsRecordType,
        ttl: u32,
        content: &str,
        priority: Option<u16>,
        opts: &MutationOptions,
    ) -> Result<DnsZoneState> {
        let mut zone = self
            .get_zone(zone_name)?
            .ok_or_else(|| not_found(format!("DNS zone \"{zone_name}\" not found")))?;
        zone.records.push(DnsRecord {
            id: new_id(),
            zone: zone.name.clone(),
            name: name.to_owned(),
            r#type: rtype,
            ttl,
            content: content.to_owned(),
            priority,
        });
        zone.serial = zone.serial.saturating_add(1);
        self.upsert_zone(&zone, opts)
    }

    pub fn delete_dns_record(
        &self,
        zone_name: &str,
        record_id: &str,
        opts: &MutationOptions,
    ) -> Result<DnsZoneState> {
        let valid_id = assert_id(record_id, "recordId")?;
        let mut zone = self
            .get_zone(zone_name)?
            .ok_or_else(|| not_found(format!("DNS zone \"{zone_name}\" not found")))?;
        let before = zone.records.len();
        zone.records.retain(|r| r.id != valid_id);
        if zone.records.len() == before {
            return Err(not_found("DNS record not found"));
        }
        zone.serial = zone.serial.saturating_add(1);
        self.upsert_zone(&zone, opts)
    }

    pub fn list_cron_jobs(&self, account_id: Option<&str>) -> Result<Vec<CronJobState>> {
        let accounts = self.list_stored_accounts(None)?;
        let mut out = Vec::new();
        for acc in &accounts {
            if let Some(aid) = account_id
                && acc.id != aid
            {
                continue;
            }
            let rel = crate::paths::account_cron(&acc.username);
            let Some(jobs) = self.read_json::<Vec<CronJobState>>(&rel)? else {
                continue;
            };
            for c in jobs {
                let valid = validate_cron_job(&c, &acc.id)?;
                if valid.account_id != acc.id {
                    return Err(conflict(format!(
                        "cron job {} accountId does not match owning account {}",
                        valid.id, acc.id
                    )));
                }
                out.push(valid);
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    pub fn get_cron_job(&self, id: &str) -> Result<Option<CronJobState>> {
        let valid_id = assert_id(id, "id")?;
        Ok(self
            .list_cron_jobs(None)?
            .into_iter()
            .find(|c| c.id == valid_id))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_cron_job(
        &self,
        account_id: &str,
        schedule: &str,
        command: &str,
        comment: &str,
        enabled: bool,
        max_runtime_sec: Option<u32>,
        opts: &MutationOptions,
    ) -> Result<CronJobState> {
        let acc = self
            .get_account_by_id(account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let valid = validate_cron_job(
            &CronJobState {
                id: new_id(),
                account_id: acc.id.clone(),
                schedule: schedule.to_owned(),
                command: command.to_owned(),
                comment: comment.to_owned(),
                enabled,
                max_runtime_sec,
            },
            &acc.id,
        )?;
        cron_to_on_calendar(&valid.schedule)?;
        let rel = crate::paths::account_cron(&acc.username);
        let (res, _) = self.run_locked_mutation("create-cron-job", opts, |lease| {
            let mut jobs: Vec<CronJobState> = self
                .read_json::<Vec<CronJobState>>(&rel)?
                .unwrap_or_default()
                .into_iter()
                .map(|c| validate_cron_job(&c, &acc.id))
                .collect::<Result<Vec<_>>>()?;
            jobs.push(valid.clone());
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "create-cron-job",
                &rel,
                &jobs,
                0o600,
            )?;
            Ok(valid.clone())
        })?;
        self.release_tasks(&acc.username)?;
        Ok(res)
    }

    /// Lets the scheduled tasks of an account run that waited for its files: they are back, or its
    /// owner set a task. Answers whether they waited.
    pub fn release_tasks(&self, username: &str) -> Result<bool> {
        let rel =
            crate::paths::account_setting(username, crate::paths::AccountSetting::AwaitsFiles);
        let waited = self.path_for(&rel)?.exists();
        if waited {
            self.remove_setting(&rel)?;
        }
        Ok(waited)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_cron_job(
        &self,
        id: &str,
        schedule: Option<String>,
        command: Option<String>,
        comment: Option<String>,
        enabled: Option<bool>,
        max_runtime_sec: Option<Option<u32>>,
        opts: &MutationOptions,
    ) -> Result<CronJobState> {
        let valid_id = assert_id(id, "id")?;
        let current = self
            .get_cron_job(&valid_id)?
            .ok_or_else(|| not_found("cron job not found"))?;
        let acc = self
            .get_account_by_id(&current.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let rel = crate::paths::account_cron(&acc.username);
        let (res, _) = self.run_locked_mutation("update-cron-job", opts, |lease| {
            let mut jobs: Vec<CronJobState> = self
                .read_json::<Vec<CronJobState>>(&rel)?
                .unwrap_or_default()
                .into_iter()
                .map(|c| validate_cron_job(&c, &acc.id))
                .collect::<Result<Vec<_>>>()?;
            let idx = jobs
                .iter()
                .position(|j| j.id == valid_id)
                .ok_or_else(|| not_found("cron job not found"))?;
            let mut updated = jobs[idx].clone();
            if let Some(s) = schedule {
                cron_to_on_calendar(&s)?;
                updated.schedule = s;
            }
            if let Some(c) = command {
                updated.command = c;
            }
            if let Some(c) = comment {
                updated.comment = c;
            }
            if let Some(e) = enabled {
                updated.enabled = e;
            }
            if let Some(rt) = max_runtime_sec {
                updated.max_runtime_sec = rt;
            }
            let valid = validate_cron_job(&updated, &acc.id)?;
            jobs[idx] = valid.clone();
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "update-cron-job",
                &rel,
                &jobs,
                0o600,
            )?;
            Ok(valid)
        })?;
        self.release_tasks(&acc.username)?;
        Ok(res)
    }

    pub fn delete_cron_job(&self, id: &str, opts: &MutationOptions) -> Result<()> {
        let valid_id = assert_id(id, "id")?;
        let current = self
            .get_cron_job(&valid_id)?
            .ok_or_else(|| not_found("cron job not found"))?;
        let acc = self
            .get_account_by_id(&current.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let rel = crate::paths::account_cron(&acc.username);
        self.run_locked_mutation_value("delete-cron-job", opts, |lease| {
            let mut jobs: Vec<CronJobState> = self
                .read_json::<Vec<CronJobState>>(&rel)?
                .unwrap_or_default()
                .into_iter()
                .map(|c| validate_cron_job(&c, &acc.id))
                .collect::<Result<Vec<_>>>()?;
            let before = jobs.len();
            jobs.retain(|j| j.id != valid_id);
            if jobs.len() == before {
                return Err(not_found("cron job not found"));
            }
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "delete-cron-job",
                &rel,
                &jobs,
                0o600,
            )
        })?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Firewall, IP Pool, IPv6 Ranges, Mail IP Config & Mail Routing
    // -----------------------------------------------------------------------

    pub fn get_firewall_state(&self) -> Result<StoredFirewallState> {
        let Some(raw) = self.read_json::<StoredFirewallState>(&crate::paths::server_record(
            crate::paths::ServerRecord::Firewall,
        ))?
        else {
            return Ok(StoredFirewallState::default());
        };
        validate_stored_firewall_state(&raw)
    }

    pub fn save_firewall_state(
        &self,
        state: &StoredFirewallState,
        opts: &MutationOptions,
    ) -> Result<StoredFirewallState> {
        let valid = validate_stored_firewall_state(state)?;
        self.run_locked_mutation_value("save-firewall", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "save-firewall",
                &crate::paths::server_record(crate::paths::ServerRecord::Firewall),
                &valid,
                0o600,
            )
        })?;
        Ok(valid)
    }

    pub fn get_ip_pool(&self) -> Result<Vec<ServerIpEntry>> {
        let Some(raw) = self.read_json::<Vec<ServerIpEntry>>(&crate::paths::server_record(
            crate::paths::ServerRecord::IpPool,
        ))?
        else {
            return Ok(Vec::new());
        };
        validate_ip_pool(&raw)
    }

    pub fn save_ip_pool(
        &self,
        entries: &[ServerIpEntry],
        opts: &MutationOptions,
    ) -> Result<Vec<ServerIpEntry>> {
        let valid = validate_ip_pool(entries)?;
        self.run_locked_mutation_value("save-ip-pool", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "save-ip-pool",
                &crate::paths::server_record(crate::paths::ServerRecord::IpPool),
                &valid,
                0o600,
            )
        })?;
        Ok(valid)
    }

    /// Clears release holds the agent verified (`releasable_holds`); a hold that changed since it
    /// was evaluated (another `since`) stays. Returns the addresses released.
    pub fn clear_ip_releasing(
        &self,
        holds: &[(String, String)],
        opts: &MutationOptions,
    ) -> Result<Vec<String>> {
        let clear = |pool: &mut Vec<ServerIpEntry>| {
            let mut cleared = Vec::new();
            for entry in pool.iter_mut() {
                if entry.releasing.as_ref().is_some_and(|h| {
                    holds
                        .iter()
                        .any(|(id, since)| *id == entry.id && *since == h.since)
                }) {
                    entry.releasing = None;
                    cleared.push(entry.address.clone());
                }
            }
            cleared
        };
        if clear(&mut self.get_ip_pool()?).is_empty() {
            return Ok(Vec::new());
        }
        let mut cleared = Vec::new();
        self.run_locked_mutation_value("clear-ip-releasing", opts, |lease| {
            let mut pool = self.get_ip_pool()?;
            cleared = clear(&mut pool);
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "clear-ip-releasing",
                &crate::paths::server_record(crate::paths::ServerRecord::IpPool),
                &validate_ip_pool(&pool)?,
                0o600,
            )
        })?;
        Ok(cleared)
    }

    pub fn get_ipv6_ranges(&self) -> Result<Vec<Ipv6Range>> {
        let Some(raw) = self.read_json::<Vec<Ipv6Range>>(&crate::paths::server_record(
            crate::paths::ServerRecord::Ipv6Ranges,
        ))?
        else {
            return Ok(Vec::new());
        };
        validate_ipv6_ranges(&raw)
    }

    pub fn save_ipv6_ranges(
        &self,
        ranges: &[Ipv6Range],
        opts: &MutationOptions,
    ) -> Result<Vec<Ipv6Range>> {
        let valid = validate_ipv6_ranges(ranges)?;
        self.run_locked_mutation_value("save-ipv6-ranges", opts, |lease| {
            if valid.is_empty() {
                if self
                    .path_for(&crate::paths::server_record(
                        crate::paths::ServerRecord::Ipv6Ranges,
                    ))?
                    .exists()
                {
                    Self::remove_entity_locked(
                        lease,
                        &self.config.root,
                        "save-ipv6-ranges",
                        &crate::paths::server_record(crate::paths::ServerRecord::Ipv6Ranges),
                    )?;
                }
                Ok(())
            } else {
                Self::write_entity_locked(
                    lease,
                    &self.config.root,
                    "save-ipv6-ranges",
                    &crate::paths::server_record(crate::paths::ServerRecord::Ipv6Ranges),
                    &valid,
                    0o600,
                )
            }
        })?;
        Ok(valid)
    }

    pub fn get_mail_ip_config(&self) -> Result<Option<MailIpConfig>> {
        let Some(raw) = self.read_json::<MailIpConfig>(&crate::paths::server_record(
            crate::paths::ServerRecord::MailIps,
        ))?
        else {
            return Ok(None);
        };
        Ok(Some(validate_mail_ip_config(&raw)?))
    }

    pub fn save_mail_ip_config(
        &self,
        cfg: &MailIpConfig,
        opts: &MutationOptions,
    ) -> Result<MailIpConfig> {
        let valid = validate_mail_ip_config(cfg)?;
        self.run_locked_mutation_value("save-mail-ip-config", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "save-mail-ip-config",
                &crate::paths::server_record(crate::paths::ServerRecord::MailIps),
                &valid,
                0o600,
            )
        })?;
        Ok(valid)
    }

    pub fn get_mail_routing(&self) -> Result<Option<MailRoutingState>> {
        crate::account_mail::read_of(&self.config.root, &self.account_folders()?)
    }

    /// Who owns each mail record: the current accounts and their domains.
    fn mail_owners(&self) -> Result<crate::account_mail::MailOwners> {
        let accounts = self.list_stored_accounts(None)?;
        let mut domains = Vec::new();
        for acc in &accounts {
            let raw: Vec<Domain> =
                self.read_collection(&crate::paths::account_domains_dir(&acc.username))?;
            domains.extend(raw.into_iter().map(|d| (d.name, acc.id.clone())));
        }
        Ok(crate::account_mail::MailOwners::new(
            accounts
                .iter()
                .map(|a| (a.id.as_str(), a.username.as_str())),
            domains.iter().map(|(d, a)| (d.as_str(), a.as_str())),
        ))
    }

    /// Reads the saved mail routing (forwarders, domain forwarders, default addresses, filters,
    /// autoresponders, mailing lists, spam policies, mailbox vacations), lets `f` change it, and
    /// writes back the account files that changed under one lock and one write intent, so
    /// concurrent edits never lose a record and a failed write leaves every file as it was.
    pub fn update_mail_routing<T>(
        &self,
        opts: &MutationOptions,
        f: impl FnOnce(&mut MailRoutingState) -> Result<T>,
    ) -> Result<T> {
        let mut out = None;
        self.run_locked_mutation_value("update-mail-routing", opts, |lease| {
            let before = self.get_mail_routing()?.unwrap_or_default();
            let mut routing = before.clone();
            out = Some(f(&mut routing)?);
            if routing == before {
                return Ok(());
            }
            let owners = self.mail_owners()?;
            let next = crate::account_mail::split(&routing, &owners)?;
            // A saved record whose account or domain is gone is dropped with it; a new record
            // must name an existing owner.
            let saved = [
                &before.forwarders,
                &before.domain_forwarders,
                &before.default_addresses,
                &before.filters,
                &before.vacations,
            ]
            .into_iter()
            .chain(before.autoresponders.as_ref())
            .chain(before.mailing_lists.as_ref())
            .chain(before.spam_policies.as_ref())
            .flatten()
            .collect::<Vec<_>>();
            if next.orphans.iter().any(|r| !saved.contains(&r)) {
                return Err(validation(
                    "a mail record belongs to no account; save it under an existing account",
                ));
            }
            let current = crate::account_mail::existing_files(&self.config.root)?;
            let mut writes = Vec::new();
            for (rel, value) in &next.files {
                let unchanged = current.contains(rel)
                    && read_json_value_if_exists(&self.path_for(rel)?)?.as_ref() == Some(value);
                if !unchanged {
                    writes.push((rel.as_str(), value));
                }
            }
            let removals: Vec<&str> = current
                .iter()
                .filter(|rel| !next.files.contains_key(*rel))
                .map(String::as_str)
                .collect();
            if writes.is_empty() && removals.is_empty() {
                return Ok(());
            }
            let (mut created, mut backup) = (Vec::new(), Vec::new());
            for rel in writes
                .iter()
                .map(|(r, _)| *r)
                .chain(removals.iter().copied())
            {
                if current.contains(rel) {
                    backup.push(rel);
                } else {
                    created.push(rel.to_owned());
                }
            }
            lease.record_intent("update-mail-routing", created, &backup)?;
            let applied = (|| {
                for (rel, value) in &writes {
                    lease.write_state_json(
                        &self.path_for(rel)?,
                        value,
                        crate::account_mail::MAIL_FILE_MODE,
                    )?;
                }
                for rel in &removals {
                    lease.remove_state_path(&self.path_for(rel)?)?;
                }
                Ok(())
            })();
            if let Err(err) = applied {
                let _ = lease.rollback_intent();
                return Err(err);
            }
            Ok(())
        })?;
        out.ok_or_else(|| validation("mail routing update did not run"))
    }

    // -----------------------------------------------------------------------
    // Panel Branding, Settings, Gate, Access, Sign-In Policy, External Auth,
    // Account Team & Security Policy Files
    // -----------------------------------------------------------------------

    pub fn get_panel_branding(&self) -> Result<PanelBrandingView> {
        let raw_val = self
            .server_settings
            .read_value_if_exists("panel/branding.json")?;
        let Some(val) = raw_val else {
            return Ok(PanelBrandingView {
                state: "default".to_owned(),
                branding: Some(crate::types::PanelBrandingValue::default()),
                updated_at: None,
                revision: panel_config_revision("branding", &serde_json::json!(null)),
            });
        };
        let parsed: PanelBrandingRecord = serde_json::from_value(val.clone()).map_err(|e| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("corrupt panel branding.json: {e}"),
            )
        })?;
        let valid = validate_panel_branding_record(&parsed)?;
        let rev_val = serde_json::to_value(&valid).unwrap_or(val);
        Ok(PanelBrandingView {
            state: "configured".to_owned(),
            branding: Some(crate::types::PanelBrandingValue {
                company_name: valid.company_name,
                product_name: valid.product_name,
                footer_text: valid.footer_text,
                support_url: valid.support_url,
                support_email: valid.support_email,
                default_theme: valid.default_theme,
                default_density: valid.default_density,
                logo: valid.logo,
                favicon: valid.favicon,
            }),
            updated_at: Some(valid.updated_at),
            revision: panel_config_revision("branding", &rev_val),
        })
    }

    pub fn save_panel_branding(
        &self,
        fields: &PanelBrandingFields,
        logo: Option<BrandingAsset>,
        favicon: Option<BrandingAsset>,
    ) -> Result<PanelBrandingView> {
        let valid = validate_panel_branding_fields(fields)?;
        let rec = validate_panel_branding_record(&PanelBrandingRecord {
            version: 1,
            company_name: valid.company_name,
            product_name: valid.product_name,
            footer_text: valid.footer_text,
            support_url: valid.support_url,
            support_email: valid.support_email,
            default_theme: valid.default_theme,
            default_density: valid.default_density,
            logo,
            favicon,
            updated_at: now_iso_utc(),
        })?;
        self.server_settings
            .write_json("panel/branding.json", &rec)?;
        self.get_panel_branding()
    }

    pub fn branding_asset_path(
        &self,
        kind: BrandingAssetKind,
        sha256: &str,
        ext: &str,
    ) -> Result<PathBuf> {
        let kind_str = match kind {
            BrandingAssetKind::Logo => "logo",
            BrandingAssetKind::Favicon => "favicon",
        };
        let hash = assert_sha256_hex(sha256, "asset.sha256")?;
        let clean_ext = safe_rel_segment(ext.trim_start_matches('.'), "asset extension")?;
        self.server_settings
            .resolve_rel(&format!("panel/branding/{kind_str}-{hash}.{clean_ext}"))
    }

    pub fn save_branding_asset(
        &self,
        kind: BrandingAssetKind,
        ext: &str,
        bytes: &[u8],
    ) -> Result<(String, PathBuf)> {
        let hash = sha256_hex(bytes);
        let path = self.branding_asset_path(kind, &hash, ext)?;
        if let Some(parent) = path.parent() {
            ensure_state_dir(parent, self.config.state_gid)?;
        }
        atomic_write_bytes(&path, bytes, 0o644, self.config.state_gid, None)?;
        Ok((hash, path))
    }

    pub fn read_branding_asset(
        &self,
        kind: BrandingAssetKind,
        sha256: &str,
        ext: &str,
    ) -> Result<Option<Vec<u8>>> {
        let path = self.branding_asset_path(kind, sha256, ext)?;
        match std::fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed to read branding asset {}: {err}", path.display()),
            )),
        }
    }

    pub fn remove_branding_asset(
        &self,
        kind: BrandingAssetKind,
        sha256: &str,
        ext: &str,
    ) -> Result<()> {
        let path = self.branding_asset_path(kind, sha256, ext)?;
        atomic_remove(&path).map(|_| ())
    }

    pub fn get_panel_settings(&self) -> Result<PanelSettingsView> {
        let Some(val) = self
            .server_settings
            .read_value_if_exists("panel/settings.json")?
        else {
            return Ok(PanelSettingsView {
                state: "default".to_owned(),
                settings: Some(PanelSettingsFields::default()),
                updated_at: None,
                revision: panel_config_revision("settings", &serde_json::json!(null)),
            });
        };
        let parsed: PanelSettingsRecord = serde_json::from_value(val.clone()).map_err(|e| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("corrupt panel settings.json: {e}"),
            )
        })?;
        let valid = validate_panel_settings_record(&parsed)?;
        let rev_val = serde_json::to_value(&valid).unwrap_or(val);
        Ok(PanelSettingsView {
            state: "configured".to_owned(),
            settings: Some(PanelSettingsFields {
                offline_mode: valid.offline_mode,
                offline_message: valid.offline_message,
                developer_mode: valid.developer_mode,
                reverse_proxy_allowed_hosts: valid.reverse_proxy_allowed_hosts,
            }),
            updated_at: Some(valid.updated_at),
            revision: panel_config_revision("settings", &rev_val),
        })
    }

    pub fn save_panel_settings(&self, fields: &PanelSettingsFields) -> Result<PanelSettingsView> {
        let valid = validate_panel_settings_fields(fields)?;
        let rec = validate_panel_settings_record(&PanelSettingsRecord {
            version: 1,
            offline_mode: valid.offline_mode,
            offline_message: valid.offline_message,
            developer_mode: valid.developer_mode,
            reverse_proxy_allowed_hosts: valid.reverse_proxy_allowed_hosts,
            updated_at: now_iso_utc(),
        })?;
        self.server_settings
            .write_json("panel/settings.json", &rec)?;
        self.get_panel_settings()
    }

    pub fn get_panel_gate(&self) -> Result<SecRecord<PanelGatePolicy>> {
        let Some(rec) = self
            .server_settings
            .read_if_exists::<SecRecord<PanelGatePolicy>>("sec-panel-gate.json")?
        else {
            return Ok(SecRecord {
                version: 1,
                policy: PanelGatePolicy::default(),
                updated_at: now_iso_utc(),
            });
        };
        validate_sec_record(&rec, validate_panel_gate_policy)
    }

    pub fn save_panel_gate(&self, policy: &PanelGatePolicy) -> Result<SecRecord<PanelGatePolicy>> {
        let rec = validate_sec_record(
            &SecRecord {
                version: 1,
                policy: policy.clone(),
                updated_at: now_iso_utc(),
            },
            validate_panel_gate_policy,
        )?;
        self.server_settings
            .write_json("sec-panel-gate.json", &rec)?;
        Ok(rec)
    }

    pub fn get_sec_panel_access(&self) -> Result<SecRecord<SecPanelAccessPolicy>> {
        let Some(rec) = self
            .server_settings
            .read_if_exists::<SecRecord<SecPanelAccessPolicy>>("sec-panel-access.json")?
        else {
            return Ok(SecRecord {
                version: 1,
                policy: SecPanelAccessPolicy::default(),
                updated_at: now_iso_utc(),
            });
        };
        validate_sec_record(&rec, validate_sec_panel_access_policy)
    }

    pub fn save_sec_panel_access(
        &self,
        policy: &SecPanelAccessPolicy,
    ) -> Result<SecRecord<SecPanelAccessPolicy>> {
        let rec = validate_sec_record(
            &SecRecord {
                version: 1,
                policy: policy.clone(),
                updated_at: now_iso_utc(),
            },
            validate_sec_panel_access_policy,
        )?;
        self.server_settings
            .write_json("sec-panel-access.json", &rec)?;
        Ok(rec)
    }

    pub fn get_panel_temporary_logins(&self) -> Result<PanelTemporaryLogins> {
        let Some(raw) = self
            .server_settings
            .read_if_exists::<PanelTemporaryLogins>("sec-panel-temporary-logins.json")?
        else {
            return Ok(PanelTemporaryLogins::default());
        };
        validate_panel_temporary_logins(&raw)
    }

    /// Reads, changes and writes the temporary links as one step under the writer lease. `None`
    /// from the change leaves them as they are.
    pub fn change_panel_temporary_logins<T>(
        &self,
        change: impl FnOnce(&mut PanelTemporaryLogins) -> Option<T>,
    ) -> Result<Option<T>> {
        let mut lease = self.acquire_writer_lease()?;
        let mut logins = self.get_panel_temporary_logins()?;
        let Some(out) = change(&mut logins) else {
            return Ok(None);
        };
        self.server_settings.write_json_under(
            &mut lease,
            "sec-panel-temporary-logins.json",
            &validate_panel_temporary_logins(&logins)?,
        )?;
        Ok(Some(out))
    }

    pub fn get_sign_in_policy(&self) -> Result<SignInPolicyView> {
        let Some(val) = self
            .server_settings
            .read_value_if_exists("panel/sign-in-policy.json")?
        else {
            return Ok(SignInPolicyView {
                state: "default".to_owned(),
                policy: None,
                updated_at: None,
                revision: panel_config_revision("sign-in-policy", &serde_json::json!(null)),
            });
        };
        let rec: SignInPolicyRecord = serde_json::from_value(val.clone()).map_err(|e| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("corrupt panel sign-in-policy.json: {e}"),
            )
        })?;
        let policy = validate_sign_in_policy(&SignInPolicy {
            lockout: rec.lockout,
            password_strength: rec.password_strength,
            session: rec.session,
        })?;
        let normalized_rec = SignInPolicyRecord {
            version: 1,
            lockout: policy.lockout.clone(),
            password_strength: policy.password_strength.clone(),
            session: policy.session.clone(),
            updated_at: parse_iso_utc(&rec.updated_at, "updatedAt")?,
        };
        let rev_val = serde_json::to_value(&normalized_rec).unwrap_or(val);
        Ok(SignInPolicyView {
            state: "configured".to_owned(),
            policy: Some(policy),
            updated_at: Some(normalized_rec.updated_at),
            revision: panel_config_revision("sign-in-policy", &rev_val),
        })
    }

    pub fn save_sign_in_policy(&self, policy: &SignInPolicy) -> Result<SignInPolicyView> {
        let valid = validate_sign_in_policy(policy)?;
        let rec = SignInPolicyRecord {
            version: 1,
            lockout: valid.lockout,
            password_strength: valid.password_strength,
            session: valid.session,
            updated_at: now_iso_utc(),
        };
        self.server_settings
            .write_json("panel/sign-in-policy.json", &rec)?;
        self.get_sign_in_policy()
    }

    pub fn get_external_auth(&self) -> Result<ExternalAuthFile> {
        self.server_settings
            .read_or_default("panel/external-auth.json", ExternalAuthFile::default())
    }

    pub fn save_external_auth(&self, auth: &ExternalAuthFile) -> Result<ExternalAuthFile> {
        let mut normalized = auth.clone();
        normalized.version = 1;
        let mut ids = std::collections::BTreeSet::new();
        for p in &normalized.providers {
            let named = (1..=32).contains(&p.id.len())
                && p.id
                    .bytes()
                    .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'));
            if !named || !ids.insert(p.id.as_str()) {
                return Err(validation(
                    "each provider needs its own id of 1 to 32 lowercase letters, digits or hyphens",
                ));
            }
            assert_line(&p.label, 80, "provider.label", false)?;
            assert_line(&p.issuer, 256, "provider.issuer", false)?;
            if crate::monitoring_alerts::https_target(&p.issuer).is_none() || p.issuer.contains('?')
            {
                return Err(validation("the provider issuer must be an HTTPS address"));
            }
            assert_line(&p.client_id, 256, "provider.clientId", false)?;
            assert_line(&p.client_secret, 1024, "provider.clientSecret", false)?;
        }
        self.server_settings
            .write_json("panel/external-auth.json", &normalized)?;
        Ok(normalized)
    }

    pub fn get_account_team(&self, account_id: &str) -> Result<TeamFile> {
        let valid_id = assert_id(account_id, "accountId")?;
        Ok(self
            .read_account_setting(&valid_id, crate::paths::AccountSetting::Team)?
            .unwrap_or_default())
    }

    pub fn save_account_team(&self, account_id: &str, team: &TeamFile) -> Result<TeamFile> {
        let valid_id = assert_id(account_id, "accountId")?;
        let mut normalized = team.clone();
        normalized.version = 1;
        self.write_account_setting(&valid_id, crate::paths::AccountSetting::Team, &normalized)?;
        Ok(normalized)
    }

    pub fn get_web_extras(&self, account_id: &str) -> Result<WebExtrasConfig> {
        Ok(self
            .read_account_setting(account_id, crate::paths::AccountSetting::WebExtras)?
            .unwrap_or_else(|| WebExtrasConfig {
                account_id: account_id.to_owned(),
                ip_blocker: Vec::new(),
                updated_at: now_iso_utc(),
            }))
    }

    pub fn save_web_extras(&self, cfg: &WebExtrasConfig) -> Result<()> {
        self.write_account_setting(
            &cfg.account_id,
            crate::paths::AccountSetting::WebExtras,
            cfg,
        )
    }

    pub fn get_sec_waf(&self) -> Result<Option<SecRecord<SecWafPolicy>>> {
        let Some(rec) = self
            .server_settings
            .read_if_exists::<SecRecord<SecWafPolicy>>("sec-waf.json")?
        else {
            return Ok(None);
        };
        Ok(Some(validate_sec_record(&rec, validate_sec_waf_policy)?))
    }

    pub fn save_sec_waf(&self, policy: &SecWafPolicy) -> Result<SecRecord<SecWafPolicy>> {
        let rec = validate_sec_record(
            &SecRecord {
                version: 1,
                policy: policy.clone(),
                updated_at: now_iso_utc(),
            },
            validate_sec_waf_policy,
        )?;
        self.server_settings.write_json("sec-waf.json", &rec)?;
        Ok(rec)
    }

    pub fn get_sec_waf_sites(&self) -> Result<Option<SecRecord<SecWafSites>>> {
        let Some(rec) = self
            .server_settings
            .read_if_exists::<SecRecord<SecWafSites>>("sec-waf-sites.json")?
        else {
            return Ok(None);
        };
        Ok(Some(validate_sec_record(&rec, validate_sec_waf_sites)?))
    }

    pub fn save_sec_waf_sites(&self, sites: &SecWafSites) -> Result<SecRecord<SecWafSites>> {
        let rec = validate_sec_record(
            &SecRecord {
                version: 1,
                policy: sites.clone(),
                updated_at: now_iso_utc(),
            },
            validate_sec_waf_sites,
        )?;
        self.server_settings
            .write_json("sec-waf-sites.json", &rec)?;
        Ok(rec)
    }

    pub fn get_sec_flood(&self) -> Result<Option<SecRecord<SecFloodPolicy>>> {
        let Some(rec) = self
            .server_settings
            .read_if_exists::<SecRecord<SecFloodPolicy>>("sec-flood.json")?
        else {
            return Ok(None);
        };
        Ok(Some(validate_sec_record(
            &rec,
            validate_stored_flood_policy,
        )?))
    }

    pub fn save_sec_flood(&self, policy: &SecFloodPolicy) -> Result<SecRecord<SecFloodPolicy>> {
        let rec = validate_sec_record(
            &SecRecord {
                version: 1,
                policy: policy.clone(),
                updated_at: now_iso_utc(),
            },
            validate_stored_flood_policy,
        )?;
        self.server_settings.write_json("sec-flood.json", &rec)?;
        Ok(rec)
    }

    /// The attack mode as it was last switched on; it may have ended since.
    pub fn get_attack_mode(&self) -> Result<Option<AttackMode>> {
        self.server_settings
            .read_if_exists::<AttackMode>(ATTACK_MODE_FILE)?
            .map(|mode| validate_attack_mode(&mode))
            .transpose()
    }

    pub fn save_attack_mode(&self, mode: &AttackMode) -> Result<AttackMode> {
        let valid = validate_attack_mode(mode)?;
        self.server_settings
            .write_json_with_mode(ATTACK_MODE_FILE, &valid, 0o600)?;
        Ok(valid)
    }

    pub fn end_attack_mode(&self) -> Result<()> {
        self.server_settings.remove(ATTACK_MODE_FILE).map(|_| ())
    }

    pub fn get_sec_compiler_access(&self) -> Result<Option<SecRecord<SecCompilerAccessPolicy>>> {
        let Some(rec) = self
            .server_settings
            .read_if_exists::<SecRecord<SecCompilerAccessPolicy>>("compiler-access.json")?
        else {
            return Ok(None);
        };
        Ok(Some(validate_sec_record(
            &rec,
            validate_sec_compiler_access_policy,
        )?))
    }
}

impl DesiredStateStore for StateStore {
    fn root(&self) -> &Path {
        &self.config.root
    }

    fn read_authority_metadata(&self) -> Result<StateAuthorityMetadata> {
        self.lock.read_authority()
    }

    fn list_accounts(&self) -> Result<Vec<Account>> {
        Ok(self
            .list_stored_accounts(None)?
            .iter()
            .map(Account::from)
            .collect())
    }

    fn read_account(&self, username: &str) -> Result<Option<Account>> {
        Ok(self.get_account(username)?.map(Account::from))
    }

    fn snapshot_generation(&self, generation_id: &str) -> Result<()> {
        let id = parse_generation_id(generation_id)?;
        let _ = self.snapshot_generation_u64(id)?;
        Ok(())
    }

    fn rollback_generation(&self, generation_id: &str, opts: &MutationOptions) -> Result<()> {
        let id = parse_generation_id(generation_id)?;
        let _ = self.rollback_generation_u64(id, opts)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_that_refuses_a_write_holds_up_no_other_change() {
        use std::os::unix::fs::PermissionsExt;
        // Root writes into any folder.
        if Uid::current().is_root() {
            return;
        }
        let root = std::env::temp_dir().join(format!("xpanel-locked-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let store = StateStore::new(StateStoreConfig {
            root: root.clone(),
            state_gid: None,
        });
        let opts = MutationOptions::default();
        let write =
            |rel: &str, n: u64| store.write_json(rel, &serde_json::json!({ "n": n }), 0o640, &opts);
        write("server/one/a.json", 1).unwrap();
        write("server/two/a.json", 1).unwrap();
        let locked = root.join("server/one");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o550)).unwrap();
        let refused = write("server/one/a.json", 2);
        let other = write("server/two/a.json", 2);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o750)).unwrap();
        assert!(refused.is_err());
        other.unwrap();
        let n = |rel: &str| -> serde_json::Value {
            serde_json::from_slice(&std::fs::read(root.join(rel)).unwrap()).unwrap()
        };
        assert_eq!(n("server/one/a.json")["n"], 1);
        assert_eq!(n("server/two/a.json")["n"], 2);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_new_account_takes_no_name_the_system_has() {
        let own = User::from_uid(Uid::current()).unwrap().unwrap().name;
        assert_eq!(
            assert_no_system_user(&own).unwrap_err().code,
            ErrorCode::Conflict
        );
        assert!(assert_no_system_user("nobodyhasthis").is_ok());
    }

    #[test]
    fn a_given_uid_is_recorded_once_and_moves_the_next_number_past_it() {
        let state = StateStore::record_uid_in_state(
            UidAllocatorState::default(),
            20_005,
            "bob",
            Some("bob"),
        )
        .unwrap();
        assert_eq!(state.next_uid, 20_006);
        assert_eq!(
            state
                .allocated
                .iter()
                .map(|a| (a.uid, a.username.as_str()))
                .collect::<Vec<_>>(),
            [(20_005, "bob")]
        );
        validate_uid_allocator(&state).unwrap();
        // Recorded again for the same account, it stays one allocation.
        let again = StateStore::record_uid_in_state(state, 20_005, "bob", Some("bob")).unwrap();
        assert_eq!(again.allocated.len(), 1);
        // A lower number keeps the next one where it is.
        let lower = StateStore::record_uid_in_state(again, 20_001, "carol", None).unwrap();
        assert_eq!(lower.next_uid, 20_006);
        validate_uid_allocator(&lower).unwrap();
        // The next allocation skips both.
        let (next, _) = StateStore::allocate_uid_in_state(lower, "dave").unwrap();
        assert!(next >= 20_006);
    }

    #[test]
    fn a_given_uid_is_refused_outside_the_range_to_another_account_or_system_user() {
        for uid in [MIN_ACCOUNT_UID - 1, MAX_ACCOUNT_UID + 1, 0] {
            let err =
                StateStore::record_uid_in_state(UidAllocatorState::default(), uid, "bob", None)
                    .unwrap_err();
            assert_eq!(err.code, ErrorCode::Validation, "{uid}");
        }
        let held =
            StateStore::record_uid_in_state(UidAllocatorState::default(), 20_000, "carol", None)
                .unwrap();
        let err = StateStore::record_uid_in_state(held, 20_000, "bob", Some("bob")).unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        assert!(err.message.contains("carol"), "{}", err.message);
        let err = StateStore::record_uid_in_state(
            UidAllocatorState::default(),
            20_000,
            "bob",
            Some("www-data"),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        assert!(err.message.contains("www-data"), "{}", err.message);
    }
}
