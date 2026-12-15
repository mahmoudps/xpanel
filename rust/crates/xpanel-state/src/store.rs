//! Complete desired-state JSON store implementing `DesiredStateStore` and
//! repository APIs for accounts, domains, plans, resellers, mail, databases,
//! DNS, SSL certificates, server settings, firewall, IP pool, panel branding,
//! access gate, sign-in policy, external auth, team files, and generations.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use nix::unistd::{Uid, User};
use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;
use xpanel_core::{Account, AccountStatus, DomainKind, ErrorCode, Id, Limit, Result, XpanelError};

use crate::atomic::{
    atomic_remove, atomic_write_bytes, confined_state_path, ensure_state_dir, list_json_files,
    list_subdirs, now_iso_utc, parse_iso_utc, read_json_if_exists, read_json_value_if_exists,
    sha256_hex,
};
use crate::extended::ExtendedFeaturesStore;
use crate::generation::{
    compute_generation_desired_state, detect_config_drift, encode_uri_component,
    list_generation_ids, parse_generation_id, read_applied_generation, read_drift_report,
    read_generation_manifest, read_generation_snapshot, read_validated_generation_snapshot,
    record_applied_generation, restore_snapshot_with_lock, save_drift_report,
    save_generation_manifest, save_generation_snapshot,
};
use crate::lock::{FileWriterLease, WriterLock, WriterLockOptions};
use crate::types::{
    AccountFilter, AccountLimits, AccountPatch, AppliedGenerationState, BrandingAsset,
    BrandingAssetKind, ConfigDriftReport, CronJobState, Database, DatabaseEngine, DatabaseGrant,
    DatabaseUser, DnsRecord, DnsRecordType, DnsZoneState, Domain, DomainCustomConfig, DomainPatch,
    ExternalAuthFile, FeatureList, FeatureListPatch, FirewallRule, GenerationDesiredState,
    GenerationManifest, IpOwnerKind, IpReleasingHold, IpRole, Ipv6Range, MailDomainSummary,
    MailIpConfig, MailRoutingState, NewAccount, NewCertificate, NewDatabaseUser, NewDomain,
    NewDomainCustomConfig, NewFeatureList, NewPlan, NewReseller, NewServiceUser,
    PanelBrandingFields, PanelBrandingRecord, PanelBrandingView, PanelGatePolicy,
    PanelSettingsFields, PanelSettingsRecord, PanelSettingsView, PanelTemporaryLogins, Plan,
    PlanPatch, PostgresqlUser, PrefixList, Reseller, ResellerAclList, ResellerPatch, ResellerUsage,
    SecCompilerAccessPolicy, SecDnsClusterConfig, SecFloodPolicy, SecPanelAccessPolicy, SecRecord,
    SecWafPolicy, SecWafSites, ServerIpEntry, ServerSettings, ServiceUser, ServiceUserPatch,
    SignInPolicy, SignInPolicyRecord, SignInPolicyView, StateSnapshot, StoredAccount,
    StoredCertificate, StoredDatabaseUser, StoredFirewallState, StoredPostgresqlUser,
    StoredReseller, StoredResellerOversell, StoredServerSettings, StoredServiceUser, TeamFile,
    UidAllocation, UidAllocatorState,
};
use crate::validate::{
    MAX_ACCOUNT_UID, MIN_ACCOUNT_UID, assert_abs_path, assert_cap_available, assert_db_auth,
    assert_db_name_owned, assert_db_privileges, assert_email, assert_id, assert_line, assert_name,
    assert_postgresql_role_name, assert_postgresql_verifier, assert_service_hash,
    assert_sha256_hex, checksum_state_tree, db_user_name, effective_plan, format_short_reference,
    panel_config_revision, parse_service_login, reseller_policy, sum_limits, validate_account_file,
    validate_certificate_file, validate_cron_job, validate_database_file,
    validate_database_user_file, validate_dns_zone_file, validate_domain_custom_config,
    validate_domain_file, validate_domain_name, validate_feature_keys, validate_feature_list,
    validate_firewall_rule, validate_ip_pool, validate_ipv6_ranges, validate_mail_ip_config,
    validate_new_plan, validate_panel_branding_fields, validate_panel_branding_record,
    validate_panel_gate_policy, validate_panel_settings_fields, validate_panel_settings_record,
    validate_panel_temporary_logins, validate_plan, validate_postgresql_database_file,
    validate_postgresql_user_file, validate_prefix_list, validate_reseller_acl_list,
    validate_sec_compiler_access_policy, validate_sec_dns_cluster_config,
    validate_sec_flood_policy, validate_sec_panel_access_policy, validate_sec_record,
    validate_sec_waf_policy, validate_sec_waf_sites, validate_server_settings,
    validate_service_user_file, validate_sign_in_policy, validate_stored_firewall_state,
    validate_stored_reseller, validate_stored_server, validate_uid_allocator, validate_username,
};
use crate::{
    DesiredStateStore, MutationOptions, StateAuthorityMetadata, StateStoreConfig, WriterLease,
};

fn validation(msg: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, msg)
}

fn not_found(msg: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::NotFound, msg)
}

fn conflict(msg: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::Conflict, msg)
}

fn already_exists(msg: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::Conflict, msg)
}

fn new_id() -> Id {
    Uuid::new_v4().to_string()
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

fn collect_rel_files_in_dir(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<()> {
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
    extended: ExtendedFeaturesStore,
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
        let extended = ExtendedFeaturesStore::new(&config.root, config.state_gid);
        Self {
            config,
            lock,
            extended,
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

    pub fn writer_lock(&self) -> &WriterLock {
        &self.lock
    }

    pub fn acquire_writer_lease(&self) -> Result<FileWriterLease> {
        self.lock.acquire()
    }

    pub fn extended(&self) -> &ExtendedFeaturesStore {
        &self.extended
    }

    pub fn authority(&self) -> Result<StateAuthorityMetadata> {
        self.lock.read_authority()
    }

    pub fn authority_at_barrier(&self) -> Result<StateAuthorityMetadata> {
        self.lock.read_authority_at_barrier()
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

    pub fn ensure_layout(&self) -> Result<()> {
        ensure_state_dir(&self.config.root, self.config.state_gid)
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

    pub fn read_extended_json<T: DeserializeOwned>(&self, rel_path: &str) -> Result<Option<T>> {
        self.extended.read_if_exists(rel_path)
    }

    pub fn read_extended_or_default<T: DeserializeOwned>(
        &self,
        rel_path: &str,
        default: T,
    ) -> Result<T> {
        self.extended.read_or_default(rel_path, default)
    }

    pub fn write_extended_json<T: Serialize>(&self, rel_path: &str, value: &T) -> Result<()> {
        self.extended.write_json(rel_path, value)
    }

    pub fn remove_extended_path(&self, rel_path: &str) -> Result<()> {
        self.extended.remove(rel_path)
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

    fn run_locked_mutation_value<F>(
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

    fn reserved_loopback_ports_from_server(srv: Option<&StoredServerSettings>) -> BTreeSet<u16> {
        let mut set = BTreeSet::from([80u16, 443u16, 2083u16, 2087u16, 2096u16]);
        if let Some(s) = srv {
            set.insert(s.settings.panel_port);
            set.insert(s.settings.ssh_port);
            set.insert(s.settings.backend_port);
            set.insert(s.settings.backend_tls_port);
        }
        set
    }

    fn path_for(&self, rel: &str) -> Result<PathBuf> {
        confined_state_path(&self.config.root, rel)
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
        let Some(snapshot) = read_validated_generation_snapshot(&self.config.root, generation_id)?
        else {
            return Err(not_found(format!(
                "generation snapshot {generation_id} not found"
            )));
        };
        restore_snapshot_with_lock(&self.lock, &self.config.root, &snapshot, opts)
    }

    pub fn read_generation_snapshot(&self, generation_id: u64) -> Result<Option<StateSnapshot>> {
        read_generation_snapshot(&self.config.root, generation_id)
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

    pub fn generation_desired_state(&self) -> Result<GenerationDesiredState> {
        let auth = self.authority()?;
        let snapshot = self.read_snapshot()?;
        let applied = self.read_applied_generation()?;
        Ok(compute_generation_desired_state(
            auth.revision,
            &snapshot.checksum,
            applied.as_ref(),
        ))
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

    pub fn with_reconciliation_lease<T, F: FnOnce() -> Result<T>>(&self, op: F) -> Result<T> {
        self.lock.with_generation_reconciliation_lease(op)
    }

    // -----------------------------------------------------------------------
    // Server Settings
    // -----------------------------------------------------------------------

    pub fn get_server_settings(&self) -> Result<Option<StoredServerSettings>> {
        let Some(raw) = self.read_json::<StoredServerSettings>("server.json")? else {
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
                "server.json",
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
                "server.json",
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

    pub fn list_feature_lists(&self, owner_id: Option<Option<&str>>) -> Result<Vec<FeatureList>> {
        let raw: Vec<FeatureList> = self.read_collection("feature-lists")?;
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
        let Some(raw) = self.read_json::<FeatureList>(&format!("feature-lists/{valid_id}.json"))?
        else {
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
        let rel = format!("feature-lists/{}.json", fl.id);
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
            .ok_or_else(|| not_found(format!("feature list {id} not found")))?;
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
        let rel = format!("feature-lists/{}.json", valid.id);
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
        if plans.iter().any(|p| p.feature_list_id == valid_id) {
            return Err(conflict(format!(
                "feature list {valid_id} is referenced by one or more plans"
            )));
        }
        let rel = format!("feature-lists/{valid_id}.json");
        self.run_locked_mutation_value("delete-feature-list", opts, |lease| {
            Self::remove_entity_locked(lease, &self.config.root, "delete-feature-list", &rel)
        })?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Plans
    // -----------------------------------------------------------------------

    pub fn list_plans(&self, owner_id: Option<Option<&str>>) -> Result<Vec<Plan>> {
        let raw: Vec<Plan> = self.read_collection("plans")?;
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
        let Some(raw) = self.read_json::<Plan>(&format!("plans/{valid_id}.json"))? else {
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
            return Err(already_exists(format!(
                "plan \"{}\" already exists",
                valid.name
            )));
        }
        let rel = format!("plans/{}.json", valid.id);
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

    pub fn update_plan(&self, id: &str, patch: &PlanPatch, opts: &MutationOptions) -> Result<Plan> {
        let mut current = self
            .get_plan(id)?
            .ok_or_else(|| not_found(format!("plan {id} not found")))?;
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

        let valid = if patch.name.is_some() {
            validate_new_plan(&current)?
        } else {
            validate_plan(&current)?
        };
        let existing = self.list_plans(None)?;
        if existing.iter().any(|p| {
            p.id != valid.id
                && p.owner_id == valid.owner_id
                && p.name.eq_ignore_ascii_case(&valid.name)
        }) {
            return Err(already_exists(format!(
                "plan \"{}\" already exists",
                valid.name
            )));
        }
        let rel = format!("plans/{}.json", valid.id);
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
        let accounts = self.list_stored_accounts(None)?;
        if accounts.iter().any(|a| a.plan_id == valid_id) {
            return Err(conflict(format!(
                "plan {valid_id} is assigned to existing accounts"
            )));
        }
        let rel = format!("plans/{valid_id}.json");
        self.run_locked_mutation_value("delete-plan", opts, |lease| {
            Self::remove_entity_locked(lease, &self.config.root, "delete-plan", &rel)
        })?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Resellers & Reseller ACL Lists
    // -----------------------------------------------------------------------

    fn list_stored_resellers(&self) -> Result<Vec<StoredReseller>> {
        let raw: Vec<StoredReseller> = self.read_collection("resellers")?;
        let mut out = Vec::with_capacity(raw.len());
        for item in raw {
            out.push(validate_stored_reseller(&item)?);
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
        let Some(raw) = self.read_json::<StoredReseller>(&format!("resellers/{valid_id}.json"))?
        else {
            return Ok(None);
        };
        Ok(Some(reseller_policy(validate_stored_reseller(&raw)?)))
    }

    pub fn get_reseller_by_username(&self, username: &str) -> Result<Option<Reseller>> {
        let clean = validate_username(username)?;
        Ok(self
            .list_resellers()?
            .into_iter()
            .find(|r| r.username == clean))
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
            return Err(already_exists(format!(
                "reseller \"{}\" already exists",
                stored.username
            )));
        }
        let rel = format!("resellers/{}.json", stored.id);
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
            .read_json::<StoredReseller>(&format!("resellers/{valid_id}.json"))?
            .ok_or_else(|| not_found(format!("reseller {valid_id} not found")))?;
        let mut current = reseller_policy(validate_stored_reseller(&raw)?);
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
        let rel = format!("resellers/{}.json", stored.id);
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
        let accounts = self.list_stored_accounts(None)?;
        if accounts
            .iter()
            .any(|a| a.owner_id.as_deref() == Some(valid_id.as_str()))
        {
            return Err(conflict("reseller still owns hosting accounts"));
        }
        let plans = self.list_plans(None)?;
        if plans
            .iter()
            .any(|p| p.owner_id.as_deref() == Some(valid_id.as_str()))
        {
            return Err(conflict("reseller still owns hosting plans"));
        }
        let rel = format!("resellers/{valid_id}.json");
        self.run_locked_mutation_value("delete-reseller", opts, |lease| {
            Self::remove_entity_locked(lease, &self.config.root, "delete-reseller", &rel)
        })?;
        Ok(())
    }

    pub fn reseller_usage(&self, reseller_id: &str) -> Result<ResellerUsage> {
        let valid_id = assert_id(reseller_id, "resellerId")?;
        let accounts = self.list_stored_accounts(Some(&AccountFilter {
            owner_id: Some(Some(valid_id)),
            ..Default::default()
        }))?;
        let plans_by_id: BTreeMap<Id, Plan> = self
            .list_plans(None)?
            .into_iter()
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
        let dir = self.path_for("acl-lists")?;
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
        let Some(raw) = self.read_json::<ResellerAclList>(&format!("acl-lists/{seg}.json"))? else {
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
        let rel = format!("acl-lists/{}.json", valid.name);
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
        let rel = format!("acl-lists/{seg}.json");
        self.run_locked_mutation_value("delete-reseller-acl-list", opts, |lease| {
            Self::remove_entity_locked(lease, &self.config.root, "delete-reseller-acl-list", &rel)
        })?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // UID Allocator & Accounts
    // -----------------------------------------------------------------------

    pub fn get_uid_allocator(&self) -> Result<UidAllocatorState> {
        let Some(raw) = self.read_json::<UidAllocatorState>("uid-allocator.json")? else {
            return Ok(UidAllocatorState::default());
        };
        validate_uid_allocator(&raw)
    }

    fn allocate_uid_in_state(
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
            "UID allocator exhausted 20000..=59999",
        ))
    }

    pub fn list_stored_accounts(
        &self,
        filter: Option<&AccountFilter>,
    ) -> Result<Vec<StoredAccount>> {
        let accounts_dir = self.path_for("accounts")?;
        let subdirs = list_subdirs(&accounts_dir)?;
        let mut out = Vec::new();
        for dir_name in subdirs {
            let rel = format!("accounts/{dir_name}/account.json");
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
        let rel = format!("accounts/{clean}/account.json");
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
        Ok(Some(valid))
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
        let username = validate_username(&input.username)?;
        let primary_domain = validate_domain_name(&input.primary_domain)?;
        let contact_email = assert_email(&input.contact_email, "contactEmail")?;
        let plan = self
            .get_plan(&input.plan_id)?
            .ok_or_else(|| not_found("referenced plan not found"))?;

        let accounts = self.list_stored_accounts(None)?;
        if accounts.iter().any(|a| a.username == username) {
            return Err(already_exists(format!(
                "account \"{username}\" already exists"
            )));
        }
        let domains = self.list_domains(None)?;
        if domains.iter().any(|d| d.name == primary_domain) {
            return Err(already_exists(format!(
                "domain \"{primary_domain}\" already exists"
            )));
        }

        if let Some(owner_id) = &input.owner_id {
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
            assert_cap_available(
                reseller.max_accounts,
                usage.accounts as u64,
                1,
                "reseller accounts",
            )?;
            if !reseller.oversell.disk {
                let needed_disk = match plan.resources.disk_mb {
                    Limit::Unlimited => 1,
                    Limit::Bounded(v) => v,
                };
                assert_cap_available(
                    reseller.total_disk_mb,
                    match usage.disk_mb {
                        Limit::Unlimited => u64::MAX,
                        Limit::Bounded(v) => v,
                    },
                    needed_disk,
                    "reseller disk",
                )?;
            }
            if !reseller.oversell.bandwidth {
                let needed_bw = match plan.resources.bandwidth_mb_month {
                    Limit::Unlimited => 1,
                    Limit::Bounded(v) => v,
                };
                assert_cap_available(
                    reseller.total_bandwidth_mb,
                    match usage.bandwidth_mb {
                        Limit::Unlimited => u64::MAX,
                        Limit::Bounded(v) => v,
                    },
                    needed_bw,
                    "reseller bandwidth",
                )?;
            }
        }

        let server = self.get_server_settings()?;
        let reserved = Self::reserved_loopback_ports_from_server(server.as_ref());
        let ip_pool = self.get_ip_pool()?;
        let default_ipv4 = match &input.ipv4 {
            Some(ip) => ip.clone(),
            None => ip_pool
                .iter()
                .find(|e| e.version == 4 && e.is_primary)
                .or_else(|| {
                    ip_pool
                        .iter()
                        .find(|e| e.version == 4 && e.role == IpRole::Shared)
                })
                .map(|e| e.address.clone())
                .unwrap_or_else(|| "127.0.0.1".to_owned()),
        };

        let home_base = input.home_base.as_deref().unwrap_or("/home");
        let home = format!("{home_base}/{username}");
        let doc_root = format!("{home}/public_html");
        let now = now_iso_utc();
        let account_id = new_id();
        let domain_id = new_id();

        let uid_state = self.get_uid_allocator()?;
        let (uid, next_uid_state) = Self::allocate_uid_in_state(uid_state, &username)?;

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
            suspend_locked: None,
            home_move: None,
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
            &plan,
            &reserved,
        )?;

        let uid_existed = self.path_for("uid-allocator.json")?.exists();
        let acc_dir_rel = format!("accounts/{}", account.username);
        let acc_rel = format!("accounts/{}/account.json", account.username);
        let dom_rel = format!("accounts/{}/domains/{}.json", account.username, domain.name);

        self.run_locked_mutation_value("create-account", opts, |lease| {
            let mut created = vec![acc_dir_rel.clone()];
            let mut backup = Vec::new();
            if uid_existed {
                backup.push("uid-allocator.json".to_owned());
            } else {
                created.push("uid-allocator.json".to_owned());
            }
            let backup_refs: Vec<&str> = backup.iter().map(String::as_str).collect();
            lease.record_intent("create-account", created, &backup_refs)?;

            let uid_path = self.path_for("uid-allocator.json")?;
            let acc_path = self.path_for(&acc_rel)?;
            let dom_path = self.path_for(&dom_rel)?;
            if let Err(err) = lease
                .write_state_json(&uid_path, &next_uid_state, 0o600)
                .and_then(|()| lease.write_state_json(&dom_path, &domain, 0o600))
                .and_then(|()| lease.write_state_json(&acc_path, &account, 0o600))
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

        let owned_accounts = self.list_stored_accounts(Some(&AccountFilter {
            owner_id: Some(Some(owner_id.to_owned())),
            ..Default::default()
        }))?;
        let other_accounts: Vec<&StoredAccount> = owned_accounts
            .iter()
            .filter(|a| a.id != account.id)
            .collect();

        if account.owner_id.as_deref() != Some(owner_id) {
            if reseller.suspended == Some(true) {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "suspended reseller cannot receive accounts",
                ));
            }
            assert_cap_available(
                reseller.max_accounts,
                other_accounts.len() as u64,
                1,
                "reseller accounts",
            )?;
        }

        let plans_by_id: BTreeMap<Id, Plan> = self
            .list_plans(None)?
            .into_iter()
            .map(|p| (p.id.clone(), p))
            .collect();
        let mut other_disks = Vec::with_capacity(other_accounts.len());
        let mut other_bws = Vec::with_capacity(other_accounts.len());
        for other in &other_accounts {
            if let Some(p) = plans_by_id.get(&other.plan_id) {
                let eff = effective_plan(p, other);
                other_disks.push(eff.resources.disk_mb);
                other_bws.push(eff.resources.bandwidth_mb_month);
            }
        }
        let other_disk_used = sum_limits(&other_disks);
        let other_bw_used = sum_limits(&other_bws);

        let mut candidate = account.clone();
        candidate.plan_id = new_plan_id.to_owned();
        if let Some(l) = new_limits {
            candidate.limits = Some(l.clone());
        }
        let new_eff = effective_plan(&new_plan, &candidate);

        if !reseller.oversell.disk {
            let needed_disk = match new_eff.resources.disk_mb {
                Limit::Unlimited => 1,
                Limit::Bounded(v) => v,
            };
            assert_cap_available(
                reseller.total_disk_mb,
                match other_disk_used {
                    Limit::Unlimited => u64::MAX,
                    Limit::Bounded(v) => v,
                },
                needed_disk,
                "reseller disk",
            )?;
        }
        if !reseller.oversell.bandwidth {
            let needed_bw = match new_eff.resources.bandwidth_mb_month {
                Limit::Unlimited => 1,
                Limit::Bounded(v) => v,
            };
            assert_cap_available(
                reseller.total_bandwidth_mb,
                match other_bw_used {
                    Limit::Unlimited => u64::MAX,
                    Limit::Bounded(v) => v,
                },
                needed_bw,
                "reseller bandwidth",
            )?;
        }
        Ok(())
    }

    pub fn update_account(
        &self,
        id: &str,
        patch: &AccountPatch,
        opts: &MutationOptions,
    ) -> Result<StoredAccount> {
        let mut current = self
            .get_account_by_id(id)?
            .ok_or_else(|| not_found(format!("account {id} not found")))?;
        if let Some(email) = &patch.contact_email {
            current.contact_email = email.clone();
        }
        if let Some(shell) = patch.shell {
            current.shell = shell;
        }
        let valid = validate_account_file(&current)?;
        let rel = format!("accounts/{}/account.json", valid.username);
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

    pub fn suspend_account(
        &self,
        id: &str,
        reason: &str,
        opts: &MutationOptions,
    ) -> Result<StoredAccount> {
        let mut current = self
            .get_account_by_id(id)?
            .ok_or_else(|| not_found(format!("account {id} not found")))?;
        if current.suspend_locked == Some(true) {
            return Err(conflict("account suspension state is locked"));
        }
        current.status = AccountStatus::Suspended;
        current.suspend_reason = Some(assert_line(reason, 512, "suspendReason", false)?);
        current.suspended_at = Some(now_iso_utc());
        let valid = validate_account_file(&current)?;
        let rel = format!("accounts/{}/account.json", valid.username);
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
            .ok_or_else(|| not_found(format!("account {id} not found")))?;
        current.status = AccountStatus::Active;
        current.suspend_reason = None;
        current.suspended_at = None;
        let valid = validate_account_file(&current)?;
        let rel = format!("accounts/{}/account.json", valid.username);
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

    pub fn delete_account(&self, id: &str, opts: &MutationOptions) -> Result<()> {
        let valid_id = assert_id(id, "id")?;
        let acc = self
            .get_account_by_id(&valid_id)?
            .ok_or_else(|| not_found(format!("account {valid_id} not found")))?;

        let acc_dir_rel = format!("accounts/{}", acc.username);
        let acc_dir = self.path_for(&acc_dir_rel)?;
        let mut backup = Vec::new();
        collect_rel_files_in_dir(&self.config.root, &acc_dir, &mut backup)?;

        let mut external_removals = Vec::new();
        for cert in self.list_certificates(Some(&acc.id))? {
            let rel = format!("certificates/{}.json", cert.id);
            backup.push(rel.clone());
            external_removals.push(rel);
        }
        for z in self.list_zones(Some(&acc.id))? {
            let rel = format!("zones/{}.json", z.name);
            backup.push(rel.clone());
            external_removals.push(rel);
        }

        self.run_locked_mutation_value("delete-account", opts, |lease| {
            let backup_refs: Vec<&str> = backup.iter().map(String::as_str).collect();
            lease.record_intent("delete-account", Vec::new(), &backup_refs)?;
            for rel in &external_removals {
                let target = self.path_for(rel)?;
                if target.exists()
                    && let Err(err) = lease.remove_state_path(&target)
                {
                    let _ = lease.rollback_intent();
                    return Err(err);
                }
            }
            if acc_dir.exists()
                && let Err(err) = lease.remove_state_path(&acc_dir)
            {
                let _ = lease.rollback_intent();
                return Err(err);
            }
            Ok(())
        })?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Domains & Domain Custom Config (userdata)
    // -----------------------------------------------------------------------

    pub fn list_domains(&self, account_id: Option<&str>) -> Result<Vec<Domain>> {
        let accounts = self.list_stored_accounts(None)?;
        let plans_by_id: BTreeMap<Id, Plan> = self
            .list_plans(None)?
            .into_iter()
            .map(|p| (p.id.clone(), p))
            .collect();
        let server = self.get_server_settings()?;
        let reserved = Self::reserved_loopback_ports_from_server(server.as_ref());

        let mut out = Vec::new();
        for acc in &accounts {
            if let Some(aid) = account_id
                && acc.id != aid
            {
                continue;
            }
            let plan = plans_by_id
                .get(&acc.plan_id)
                .ok_or_else(|| conflict(format!("account {} references missing plan", acc.id)))?;
            let eff = effective_plan(plan, acc);
            let raw: Vec<Domain> =
                self.read_collection(&format!("accounts/{}/domains", acc.username))?;
            for d in raw {
                out.push(validate_domain_file(&d, acc, &eff, &reserved)?);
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

    pub fn create_domain(&self, input: &NewDomain, opts: &MutationOptions) -> Result<Domain> {
        let acc = self
            .get_account_by_id(&input.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let plan = self
            .get_plan(&acc.plan_id)?
            .ok_or_else(|| not_found("account plan not found"))?;
        let eff = effective_plan(&plan, &acc);
        let server = self.get_server_settings()?;
        let reserved = Self::reserved_loopback_ports_from_server(server.as_ref());

        let all_domains = self.list_domains(None)?;
        let candidate_name = validate_domain_name(&input.name)?;
        if all_domains.iter().any(|d| d.name == candidate_name) {
            return Err(already_exists(format!(
                "domain \"{candidate_name}\" already exists"
            )));
        }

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
            &eff,
            &reserved,
        )?;
        let rel = format!("accounts/{}/domains/{}.json", acc.username, valid.name);
        self.run_locked_mutation_value("create-domain", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "create-domain",
                &rel,
                &valid,
                0o600,
            )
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
            .ok_or_else(|| not_found(format!("domain {id} not found")))?;
        let acc = self
            .get_account_by_id(&current.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let plan = self
            .get_plan(&acc.plan_id)?
            .ok_or_else(|| not_found("plan not found"))?;
        let eff = effective_plan(&plan, &acc);
        let server = self.get_server_settings()?;
        let reserved = Self::reserved_loopback_ports_from_server(server.as_ref());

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
            current.wildcard = v;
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

        let valid = validate_domain_file(&current, &acc, &eff, &reserved)?;
        let rel = format!("accounts/{}/domains/{}.json", acc.username, valid.name);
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
            .ok_or_else(|| not_found(format!("domain {valid_id} not found")))?;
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
        let rel = format!("accounts/{}/domains/{}.json", acc.username, dom.name);
        let cfg_rel = format!("accounts/{}/userdata/{}.json", acc.username, dom.id);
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
                self.read_collection(&format!("accounts/{}/userdata", acc.username))?;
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

        let valid = validate_domain_custom_config(
            &DomainCustomConfig {
                domain_id: dom.id.clone(),
                account_id: acc.id.clone(),
                domain_name: dom.name.clone(),
                nginx_include: input.nginx_include.clone(),
                apache_include: input.apache_include.clone(),
                user_ini: input.user_ini.clone(),
                custom_headers: input.custom_headers.clone(),
                cache_bypass_paths: input.cache_bypass_paths.clone(),
                updated_at: input.updated_at.clone().unwrap_or_else(now_iso_utc),
                updated_by: input
                    .updated_by
                    .clone()
                    .unwrap_or_else(|| "user".to_owned()),
            },
            &acc,
            &domains_by_id,
        )?;
        let rel = format!(
            "accounts/{}/userdata/{}.json",
            acc.username, valid.domain_id
        );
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
        let rel = format!("accounts/{}/userdata/{valid_id}.json", acc.username);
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
        let plans_by_id: BTreeMap<Id, Plan> = self
            .list_plans(None)?
            .into_iter()
            .map(|p| (p.id.clone(), p))
            .collect();
        let all_domains = self.list_domains(account_id)?;

        let mut out = Vec::new();
        for acc in &accounts {
            if let Some(aid) = account_id
                && acc.id != aid
            {
                continue;
            }
            let plan = plans_by_id
                .get(&acc.plan_id)
                .ok_or_else(|| conflict("missing plan"))?;
            let eff = effective_plan(plan, acc);
            let domains_by_id: BTreeMap<Id, Domain> = all_domains
                .iter()
                .filter(|d| d.account_id == acc.id)
                .map(|d| (d.id.clone(), d.clone()))
                .collect();
            let raw: Vec<StoredServiceUser> =
                self.read_collection(&format!("accounts/{}/users", acc.username))?;
            for u in raw {
                out.push(validate_service_user_file(&u, acc, &eff, &domains_by_id)?);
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
        if input.services.ftp {
            let used = acc_users.iter().filter(|u| u.services.ftp).count() as u64;
            assert_cap_available(eff.caps.ftp_accounts, used, 1, "ftpAccounts")?;
        }

        let mut domains_by_id = BTreeMap::new();
        domains_by_id.insert(domain.id.clone(), domain.clone());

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
            },
            &acc,
            &eff,
            &domains_by_id,
        )?;
        let rel = format!("accounts/{}/users/{}.json", acc.username, valid.id);
        self.run_locked_mutation_value("create-service-user", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "create-service-user",
                &rel,
                &valid,
                0o640,
            )
        })?;
        Ok(valid)
    }

    pub fn update_service_user(
        &self,
        id: &str,
        patch: &ServiceUserPatch,
        opts: &MutationOptions,
    ) -> Result<StoredServiceUser> {
        let mut current = self
            .get_service_user(id)?
            .ok_or_else(|| not_found(format!("service user {id} not found")))?;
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
        if let Some(pw) = &patch.password_hash {
            current.password_hash = assert_service_hash(pw)?;
        }

        let valid = validate_service_user_file(&current, &acc, &eff, &domains_by_id)?;
        let rel = format!("accounts/{}/users/{}.json", acc.username, valid.id);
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

    pub fn delete_service_user(&self, id: &str, opts: &MutationOptions) -> Result<()> {
        let valid_id = assert_id(id, "id")?;
        let user = self
            .get_service_user(&valid_id)?
            .ok_or_else(|| not_found(format!("service user {valid_id} not found")))?;
        let acc = self
            .get_account_by_id(&user.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let rel = format!("accounts/{}/users/{valid_id}.json", acc.username);
        self.run_locked_mutation_value("delete-service-user", opts, |lease| {
            Self::remove_entity_locked(lease, &self.config.root, "delete-service-user", &rel)
        })?;
        Ok(())
    }

    pub fn list_mail_domains(&self, account_id: Option<&str>) -> Result<Vec<MailDomainSummary>> {
        let domains = self.list_domains(account_id)?;
        let service_users = self.list_stored_service_users(account_id)?;
        let email_fwds = self.extended.list_email_forwarders(account_id)?;
        let domain_fwds = self.extended.list_domain_forwarders(account_id)?;

        let mut out = Vec::with_capacity(domains.len());
        for d in domains {
            let mailbox_count = service_users
                .iter()
                .filter(|u| u.domain_id == d.id && u.services.email)
                .count();
            let suffix = format!("@{}", d.name);
            let forwarder_count = email_fwds
                .iter()
                .filter(|f| f.source.ends_with(&suffix))
                .count();
            let domain_forwarder_count = domain_fwds
                .iter()
                .filter(|f| f.from_domain == d.name)
                .count();
            out.push(MailDomainSummary {
                domain: d.name,
                domain_id: d.id,
                account_id: d.account_id,
                mailbox_count,
                forwarder_count,
                domain_forwarder_count,
            });
        }
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // Databases & Users (MariaDB + PostgreSQL)
    // -----------------------------------------------------------------------

    pub fn list_databases(&self, account_id: Option<&str>) -> Result<Vec<Database>> {
        let accounts = self.list_stored_accounts(None)?;
        let mut out = Vec::new();
        for acc in &accounts {
            if let Some(aid) = account_id
                && acc.id != aid
            {
                continue;
            }
            let raw: Vec<Database> =
                self.read_collection(&format!("accounts/{}/databases", acc.username))?;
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

    pub fn create_database(
        &self,
        account_id: &str,
        name: &str,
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

        let db_name = assert_db_name_owned(&acc.username, name)?;
        if self.list_databases(None)?.iter().any(|d| d.name == db_name) {
            return Err(already_exists(format!(
                "database \"{db_name}\" already exists"
            )));
        }

        let db = validate_database_file(
            &Database {
                id: new_id(),
                account_id: acc.id.clone(),
                engine: DatabaseEngine::Mariadb,
                name: db_name,
                owner: None,
                trashed_at: None,
            },
            &acc,
        )?;
        let rel = format!("accounts/{}/databases/{}.json", acc.username, db.name);
        self.run_locked_mutation_value("create-database", opts, |lease| {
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

    pub fn delete_database(&self, id: &str, opts: &MutationOptions) -> Result<()> {
        let valid_id = assert_id(id, "id")?;
        let db = self
            .get_database(&valid_id)?
            .ok_or_else(|| not_found(format!("database {valid_id} not found")))?;
        let acc = self
            .get_account_by_id(&db.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let mut users_to_update = self.list_stored_database_users(Some(&db.account_id))?;
        users_to_update.retain(|u| u.grants.iter().any(|g| g.database_id == db.id));
        for u in &mut users_to_update {
            u.grants.retain(|g| g.database_id != db.id);
        }

        let db_rel = format!("accounts/{}/databases/{}.json", acc.username, db.name);
        self.run_locked_mutation_value("delete-database", opts, |lease| {
            let mut backup = vec![db_rel.clone()];
            for u in &users_to_update {
                backup.push(format!(
                    "accounts/{}/db-users/{}.json",
                    acc.username, u.name
                ));
            }
            let backup_refs: Vec<&str> = backup.iter().map(String::as_str).collect();
            lease.record_intent("delete-database", Vec::new(), &backup_refs)?;
            let db_path = self.path_for(&db_rel)?;
            if let Err(err) = lease.remove_state_path(&db_path) {
                let _ = lease.rollback_intent();
                return Err(err);
            }
            for u in &users_to_update {
                let u_path = self.path_for(&format!(
                    "accounts/{}/db-users/{}.json",
                    acc.username, u.name
                ))?;
                if let Err(err) = lease.write_state_json(&u_path, u, 0o640) {
                    let _ = lease.rollback_intent();
                    return Err(err);
                }
            }
            Ok(())
        })?;
        Ok(())
    }

    pub fn list_stored_database_users(
        &self,
        account_id: Option<&str>,
    ) -> Result<Vec<StoredDatabaseUser>> {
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
                self.read_collection(&format!("accounts/{}/db-users", acc.username))?;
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

    pub fn create_database_user(
        &self,
        input: &NewDatabaseUser,
        opts: &MutationOptions,
    ) -> Result<StoredDatabaseUser> {
        let acc = self
            .get_account_by_id(&input.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let suffix = input
            .name
            .strip_prefix(&format!("{}_", acc.username))
            .unwrap_or(&input.name);
        let name = db_user_name(&acc.username, suffix)?;
        if self
            .list_stored_database_users(None)?
            .iter()
            .any(|u| u.name == name)
        {
            return Err(already_exists(format!(
                "database user \"{name}\" already exists"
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
        let rel = format!("accounts/{}/db-users/{}.json", acc.username, valid.name);
        self.run_locked_mutation_value("create-database-user", opts, |lease| {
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
        let rel = format!("accounts/{}/db-users/{}.json", acc.username, current.name);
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
        let rel = format!("accounts/{}/db-users/{}.json", acc.username, valid.name);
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
            .ok_or_else(|| not_found(format!("database user {valid_id} not found")))?;
        let acc = self
            .get_account_by_id(&user.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let rel = format!("accounts/{}/db-users/{}.json", acc.username, user.name);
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
                self.read_collection(&format!("accounts/{}/postgresql/users", acc.username))?;
            for u in raw {
                out.push(validate_postgresql_user_file(&u, acc)?);
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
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
        let rel = format!(
            "accounts/{}/postgresql/users/{}.json",
            acc.username, valid.name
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
        let rel = format!(
            "accounts/{}/postgresql/users/{}.json",
            acc.username, current.name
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
        let rel = format!(
            "accounts/{}/postgresql/users/{}.json",
            acc.username, user.name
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
            let raw: Vec<Database> =
                self.read_collection(&format!("accounts/{}/postgresql/databases", acc.username))?;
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
        if self
            .list_postgresql_databases(None)?
            .iter()
            .any(|d| d.name == db_name)
        {
            return Err(already_exists(format!(
                "PostgreSQL database \"{db_name}\" already exists"
            )));
        }

        let valid = validate_postgresql_database_file(
            &Database {
                id: new_id(),
                account_id: acc.id.clone(),
                engine: DatabaseEngine::Postgresql,
                name: db_name,
                owner: Some(chosen_owner),
                trashed_at: None,
            },
            &acc,
            &owners,
        )?;
        let rel = format!(
            "accounts/{}/postgresql/databases/{}.json",
            acc.username, valid.name
        );
        self.run_locked_mutation_value("create-postgresql-database", opts, |lease| {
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

    pub fn delete_postgresql_database(&self, id: &str, opts: &MutationOptions) -> Result<()> {
        let valid_id = assert_id(id, "id")?;
        let db = self
            .get_postgresql_database(&valid_id)?
            .ok_or_else(|| not_found(format!("PostgreSQL database {valid_id} not found")))?;
        let acc = self
            .get_account_by_id(&db.account_id)?
            .ok_or_else(|| not_found("account not found"))?;
        let rel = format!(
            "accounts/{}/postgresql/databases/{}.json",
            acc.username, db.name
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
        let raw: Vec<StoredCertificate> = self.read_collection("certificates")?;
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
        let Some(raw) =
            self.read_json::<StoredCertificate>(&format!("certificates/{valid_id}.json"))?
        else {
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
        let rel = format!("certificates/{}.json", valid.id);
        self.run_locked_mutation_value("upsert-certificate", opts, |lease| {
            Self::write_entity_locked(
                lease,
                &self.config.root,
                "upsert-certificate",
                &rel,
                &valid,
                0o600,
            )
        })?;
        Ok(valid)
    }

    pub fn delete_certificate(&self, id: &str, opts: &MutationOptions) -> Result<()> {
        let valid_id = assert_id(id, "id")?;
        let rel = format!("certificates/{valid_id}.json");
        self.run_locked_mutation_value("delete-certificate", opts, |lease| {
            Self::remove_entity_locked(lease, &self.config.root, "delete-certificate", &rel)
        })?;
        Ok(())
    }

    pub fn list_zones(&self, account_id: Option<&str>) -> Result<Vec<DnsZoneState>> {
        let raw: Vec<DnsZoneState> = self.read_collection("zones")?;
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
        let Some(raw) = self.read_json::<DnsZoneState>(&format!("zones/{zone_name}.json"))? else {
            return Ok(None);
        };
        Ok(Some(validate_dns_zone_file(&raw)?))
    }

    pub fn upsert_zone(&self, zone: &DnsZoneState, opts: &MutationOptions) -> Result<DnsZoneState> {
        let valid = validate_dns_zone_file(zone)?;
        let rel = format!("zones/{}.json", valid.name);
        self.run_locked_mutation_value("upsert-zone", opts, |lease| {
            Self::write_entity_locked(lease, &self.config.root, "upsert-zone", &rel, &valid, 0o600)
        })?;
        Ok(valid)
    }

    pub fn delete_zone(&self, name: &str, opts: &MutationOptions) -> Result<()> {
        let zone_name = validate_domain_name(name)?;
        let rel = format!("zones/{zone_name}.json");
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
            return Err(not_found(format!("DNS record {valid_id} not found")));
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
            let rel = format!("accounts/{}/cron.json", acc.username);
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
        let rel = format!("accounts/{}/cron.json", acc.username);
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
        Ok(res)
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
        let rel = format!("accounts/{}/cron.json", acc.username);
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
        let rel = format!("accounts/{}/cron.json", acc.username);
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
        let Some(raw) = self.read_json::<StoredFirewallState>("firewall.json")? else {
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
                "firewall.json",
                &valid,
                0o600,
            )
        })?;
        Ok(valid)
    }

    pub fn add_firewall_rule(
        &self,
        rule: &FirewallRule,
        opts: &MutationOptions,
    ) -> Result<StoredFirewallState> {
        let mut fw = self.get_firewall_state()?;
        let valid_rule = validate_firewall_rule(rule)?;
        if fw.rules.iter().any(|r| r.id == valid_rule.id) {
            return Err(already_exists(format!(
                "firewall rule \"{}\" already exists",
                valid_rule.id
            )));
        }
        fw.rules.push(valid_rule);
        self.save_firewall_state(&fw, opts)
    }

    pub fn delete_firewall_rule(
        &self,
        rule_id: &str,
        opts: &MutationOptions,
    ) -> Result<StoredFirewallState> {
        let mut fw = self.get_firewall_state()?;
        let before = fw.rules.len();
        fw.rules.retain(|r| r.id != rule_id);
        if fw.rules.len() == before {
            return Err(not_found(format!("firewall rule \"{rule_id}\" not found")));
        }
        self.save_firewall_state(&fw, opts)
    }

    pub fn upsert_prefix_list(
        &self,
        name: &str,
        entries: &[String],
        opts: &MutationOptions,
    ) -> Result<StoredFirewallState> {
        let mut fw = self.get_firewall_state()?;
        let list: PrefixList = validate_prefix_list(name, entries)?;
        if let Some(pos) = fw.prefix_lists.iter().position(|l| l.name == list.name) {
            fw.prefix_lists[pos] = list;
        } else {
            fw.prefix_lists.push(list);
        }
        self.save_firewall_state(&fw, opts)
    }

    pub fn get_ip_pool(&self) -> Result<Vec<ServerIpEntry>> {
        let Some(raw) = self.read_json::<Vec<ServerIpEntry>>("ip-pool.json")? else {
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
                "ip-pool.json",
                &valid,
                0o600,
            )
        })?;
        Ok(valid)
    }

    pub fn mark_ip_releasing(
        &self,
        ip_id: &str,
        account_id: &str,
        opts: &MutationOptions,
    ) -> Result<Vec<ServerIpEntry>> {
        let mut pool = self.get_ip_pool()?;
        let Some(entry) = pool.iter_mut().find(|e| e.id == ip_id) else {
            return Err(not_found(format!("IP entry {ip_id} not found")));
        };
        entry.owner_kind = IpOwnerKind::Root;
        entry.owner_id = None;
        entry.releasing = Some(IpReleasingHold {
            account_id: assert_id(account_id, "accountId")?,
            since: now_iso_utc(),
        });
        self.save_ip_pool(&pool, opts)
    }

    pub fn get_ipv6_ranges(&self) -> Result<Vec<Ipv6Range>> {
        let Some(raw) = self.read_json::<Vec<Ipv6Range>>("ip-ranges.json")? else {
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
                if self.path_for("ip-ranges.json")?.exists() {
                    Self::remove_entity_locked(
                        lease,
                        &self.config.root,
                        "save-ipv6-ranges",
                        "ip-ranges.json",
                    )?;
                }
                Ok(())
            } else {
                Self::write_entity_locked(
                    lease,
                    &self.config.root,
                    "save-ipv6-ranges",
                    "ip-ranges.json",
                    &valid,
                    0o600,
                )
            }
        })?;
        Ok(valid)
    }

    pub fn get_mail_ip_config(&self) -> Result<Option<MailIpConfig>> {
        let Some(raw) = self.read_json::<MailIpConfig>("mail-ips.json")? else {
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
                "mail-ips.json",
                &valid,
                0o600,
            )
        })?;
        Ok(valid)
    }

    pub fn get_mail_routing(&self) -> Result<Option<MailRoutingState>> {
        let f = self
            .extended
            .read_if_exists::<Vec<serde_json::Value>>("mail/forwarders.json")?
            .unwrap_or_default();
        let df = self
            .extended
            .read_if_exists::<Vec<serde_json::Value>>("mail/domain-forwarders.json")?
            .unwrap_or_default();
        let da = self
            .extended
            .read_if_exists::<Vec<serde_json::Value>>("mail/default-addresses.json")?
            .unwrap_or_default();
        let flt = self
            .extended
            .read_if_exists::<Vec<serde_json::Value>>("mail/filters.json")?
            .unwrap_or_default();
        let vacation_dir = self.path_for("extended/webmail/vacation")?;
        let mut vacations = Vec::new();
        for vac_path in list_json_files(&vacation_dir)? {
            if let Some(val) = read_json_value_if_exists(&vac_path)? {
                vacations.push(val);
            }
        }
        let ar = self
            .extended
            .read_if_exists::<Vec<serde_json::Value>>("mail/autoresponders.json")?
            .filter(|v| !v.is_empty());

        if f.is_empty()
            && df.is_empty()
            && da.is_empty()
            && flt.is_empty()
            && vacations.is_empty()
            && ar.is_none()
        {
            return Ok(None);
        }

        Ok(Some(MailRoutingState {
            forwarders: f,
            domain_forwarders: df,
            default_addresses: da,
            filters: flt,
            vacations,
            autoresponders: ar,
        }))
    }

    pub fn save_mail_routing(
        &self,
        routing: &MailRoutingState,
        opts: &MutationOptions,
    ) -> Result<MailRoutingState> {
        let mut vacation_writes: Vec<(String, serde_json::Value)> =
            Vec::with_capacity(routing.vacations.len());
        let mut seen_vacation_paths = BTreeSet::new();
        for vacation in &routing.vacations {
            let mailbox = vacation
                .get("mailbox")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    validation("mailRouting vacation entry requires a non-empty mailbox")
                })?;
            let rel = format!(
                "extended/webmail/vacation/{}.json",
                encode_uri_component(mailbox)
            );
            if !seen_vacation_paths.insert(rel.clone()) {
                return Err(validation(format!(
                    "duplicate mailRouting vacation for mailbox \"{mailbox}\""
                )));
            }
            vacation_writes.push((rel, vacation.clone()));
        }

        self.run_locked_mutation_value("save-mail-routing", opts, |lease| {
            let mut created = Vec::new();
            let mut backup = Vec::new();
            let mut removes = Vec::new();
            let pairs: Vec<(&str, serde_json::Value)> = vec![
                (
                    "extended/mail/forwarders.json",
                    serde_json::to_value(&routing.forwarders).unwrap_or_default(),
                ),
                (
                    "extended/mail/domain-forwarders.json",
                    serde_json::to_value(&routing.domain_forwarders).unwrap_or_default(),
                ),
                (
                    "extended/mail/default-addresses.json",
                    serde_json::to_value(&routing.default_addresses).unwrap_or_default(),
                ),
                (
                    "extended/mail/filters.json",
                    serde_json::to_value(&routing.filters).unwrap_or_default(),
                ),
            ];
            for (rel, _) in &pairs {
                if self.path_for(rel)?.exists() {
                    backup.push((*rel).to_owned());
                } else {
                    created.push((*rel).to_owned());
                }
            }
            let ar_rel = "extended/mail/autoresponders.json";
            let ar_exists = self.path_for(ar_rel)?.exists();
            if routing.autoresponders.is_some() {
                if ar_exists {
                    backup.push(ar_rel.to_owned());
                } else {
                    created.push(ar_rel.to_owned());
                }
            } else if ar_exists {
                backup.push(ar_rel.to_owned());
                removes.push(ar_rel.to_owned());
            }

            let vacation_dir = self.path_for("extended/webmail/vacation")?;
            for existing_path in list_json_files(&vacation_dir)? {
                if let Ok(rel_path) = existing_path.strip_prefix(&self.config.root) {
                    let rel_str = rel_path.to_string_lossy().replace('\\', "/");
                    if !seen_vacation_paths.contains(&rel_str) {
                        backup.push(rel_str.clone());
                        removes.push(rel_str);
                    }
                }
            }
            for (rel, _) in &vacation_writes {
                if self.path_for(rel)?.exists() {
                    backup.push(rel.clone());
                } else {
                    created.push(rel.clone());
                }
            }

            let backup_refs: Vec<&str> = backup.iter().map(String::as_str).collect();
            lease.record_intent("save-mail-routing", created, &backup_refs)?;
            for (rel, val) in &pairs {
                let path = self.path_for(rel)?;
                if let Err(err) = lease.write_state_json(&path, val, 0o600) {
                    let _ = lease.rollback_intent();
                    return Err(err);
                }
            }
            if let Some(ar) = &routing.autoresponders {
                let path = self.path_for(ar_rel)?;
                if let Err(err) = lease.write_state_json(&path, ar, 0o600) {
                    let _ = lease.rollback_intent();
                    return Err(err);
                }
            }
            for (rel, val) in &vacation_writes {
                let path = self.path_for(rel)?;
                if let Err(err) = lease.write_state_json(&path, val, 0o600) {
                    let _ = lease.rollback_intent();
                    return Err(err);
                }
            }
            for rel in &removes {
                let path = self.path_for(rel)?;
                if let Err(err) = lease.remove_state_path(&path) {
                    let _ = lease.rollback_intent();
                    return Err(err);
                }
            }
            Ok(())
        })?;
        Ok(routing.clone())
    }

    // -----------------------------------------------------------------------
    // Panel Branding, Settings, Gate, Access, Sign-In Policy, External Auth,
    // Account Team & Security Policy Files
    // -----------------------------------------------------------------------

    pub fn get_panel_branding(&self) -> Result<PanelBrandingView> {
        let raw_val = self.extended.read_value_if_exists("panel/branding.json")?;
        let Some(val) = raw_val else {
            return Ok(PanelBrandingView {
                state: "default".to_owned(),
                branding: None,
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
                hide_powered_by: valid.hide_powered_by,
                primary_color: valid.primary_color,
                accent_color: valid.accent_color,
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
            hide_powered_by: valid.hide_powered_by,
            primary_color: valid.primary_color,
            accent_color: valid.accent_color,
            support_url: valid.support_url,
            support_email: valid.support_email,
            default_theme: valid.default_theme,
            default_density: valid.default_density,
            logo,
            favicon,
            updated_at: now_iso_utc(),
        })?;
        self.extended.write_json("panel/branding.json", &rec)?;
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
        self.extended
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
        let Some(val) = self.extended.read_value_if_exists("panel/settings.json")? else {
            return Ok(PanelSettingsView {
                state: "default".to_owned(),
                settings: None,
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
                live_updates: valid.live_updates,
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
            live_updates: valid.live_updates,
            reverse_proxy_allowed_hosts: valid.reverse_proxy_allowed_hosts,
            updated_at: now_iso_utc(),
        })?;
        self.extended.write_json("panel/settings.json", &rec)?;
        self.get_panel_settings()
    }

    pub fn get_panel_gate(&self) -> Result<SecRecord<PanelGatePolicy>> {
        let Some(rec) = self
            .extended
            .read_if_exists::<SecRecord<PanelGatePolicy>>("server/sec-panel-gate.json")?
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
        self.extended
            .write_json("server/sec-panel-gate.json", &rec)?;
        Ok(rec)
    }

    pub fn get_sec_panel_access(&self) -> Result<SecRecord<SecPanelAccessPolicy>> {
        let Some(rec) = self
            .extended
            .read_if_exists::<SecRecord<SecPanelAccessPolicy>>("server/sec-panel-access.json")?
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
        self.extended
            .write_json("server/sec-panel-access.json", &rec)?;
        Ok(rec)
    }

    pub fn get_panel_temporary_logins(&self) -> Result<PanelTemporaryLogins> {
        let Some(raw) = self
            .extended
            .read_if_exists::<PanelTemporaryLogins>("server/sec-panel-temporary-logins.json")?
        else {
            return Ok(PanelTemporaryLogins::default());
        };
        validate_panel_temporary_logins(&raw)
    }

    pub fn save_panel_temporary_logins(
        &self,
        logins: &PanelTemporaryLogins,
    ) -> Result<PanelTemporaryLogins> {
        let valid = validate_panel_temporary_logins(logins)?;
        self.extended
            .write_json("server/sec-panel-temporary-logins.json", &valid)?;
        Ok(valid)
    }

    pub fn get_sign_in_policy(&self) -> Result<SignInPolicyView> {
        let Some(val) = self
            .extended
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
        self.extended
            .write_json("panel/sign-in-policy.json", &rec)?;
        self.get_sign_in_policy()
    }

    pub fn get_external_auth(&self) -> Result<ExternalAuthFile> {
        self.extended
            .read_or_default("panel/external-auth.json", ExternalAuthFile::default())
    }

    pub fn save_external_auth(&self, auth: &ExternalAuthFile) -> Result<ExternalAuthFile> {
        let mut normalized = auth.clone();
        normalized.version = 1;
        for p in &normalized.providers {
            assert_id(&p.id, "provider.id")?;
            assert_line(&p.label, 80, "provider.label", false)?;
            assert_line(&p.issuer, 512, "provider.issuer", false)?;
            assert_line(&p.client_id, 256, "provider.clientId", false)?;
        }
        self.extended
            .write_json("panel/external-auth.json", &normalized)?;
        Ok(normalized)
    }

    pub fn get_account_team(&self, account_id: &str) -> Result<TeamFile> {
        let valid_id = assert_id(account_id, "accountId")?;
        self.extended.read_or_default(
            &format!("accounts/team/{valid_id}.json"),
            TeamFile::default(),
        )
    }

    pub fn save_account_team(&self, account_id: &str, team: &TeamFile) -> Result<TeamFile> {
        let valid_id = assert_id(account_id, "accountId")?;
        let mut normalized = team.clone();
        normalized.version = 1;
        self.extended
            .write_json(&format!("accounts/team/{valid_id}.json"), &normalized)?;
        Ok(normalized)
    }

    pub fn get_sec_waf(&self) -> Result<Option<SecRecord<SecWafPolicy>>> {
        let Some(rec) = self
            .extended
            .read_if_exists::<SecRecord<SecWafPolicy>>("server/sec-waf.json")?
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
        self.extended.write_json("server/sec-waf.json", &rec)?;
        Ok(rec)
    }

    pub fn get_sec_waf_sites(&self) -> Result<Option<SecRecord<SecWafSites>>> {
        let Some(rec) = self
            .extended
            .read_if_exists::<SecRecord<SecWafSites>>("server/sec-waf-sites.json")?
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
        self.extended
            .write_json("server/sec-waf-sites.json", &rec)?;
        Ok(rec)
    }

    pub fn get_sec_flood(&self) -> Result<Option<SecRecord<SecFloodPolicy>>> {
        let Some(rec) = self
            .extended
            .read_if_exists::<SecRecord<SecFloodPolicy>>("server/sec-flood.json")?
        else {
            return Ok(None);
        };
        Ok(Some(validate_sec_record(&rec, validate_sec_flood_policy)?))
    }

    pub fn save_sec_flood(&self, policy: &SecFloodPolicy) -> Result<SecRecord<SecFloodPolicy>> {
        let rec = validate_sec_record(
            &SecRecord {
                version: 1,
                policy: policy.clone(),
                updated_at: now_iso_utc(),
            },
            validate_sec_flood_policy,
        )?;
        self.extended.write_json("server/sec-flood.json", &rec)?;
        Ok(rec)
    }

    pub fn get_sec_dns_cluster(&self) -> Result<Option<SecRecord<SecDnsClusterConfig>>> {
        let Some(rec) = self
            .extended
            .read_if_exists::<SecRecord<SecDnsClusterConfig>>("dns/sec-cluster.json")?
        else {
            return Ok(None);
        };
        Ok(Some(validate_sec_record(
            &rec,
            validate_sec_dns_cluster_config,
        )?))
    }

    pub fn save_sec_dns_cluster(
        &self,
        cfg: &SecDnsClusterConfig,
    ) -> Result<SecRecord<SecDnsClusterConfig>> {
        let rec = validate_sec_record(
            &SecRecord {
                version: 1,
                policy: cfg.clone(),
                updated_at: now_iso_utc(),
            },
            validate_sec_dns_cluster_config,
        )?;
        self.extended.write_json("dns/sec-cluster.json", &rec)?;
        Ok(rec)
    }

    pub fn get_sec_compiler_access(&self) -> Result<Option<SecRecord<SecCompilerAccessPolicy>>> {
        let Some(rec) = self
            .extended
            .read_if_exists::<SecRecord<SecCompilerAccessPolicy>>("server/compiler-access.json")?
        else {
            return Ok(None);
        };
        Ok(Some(validate_sec_record(
            &rec,
            validate_sec_compiler_access_policy,
        )?))
    }

    pub fn save_sec_compiler_access(
        &self,
        policy: &SecCompilerAccessPolicy,
    ) -> Result<SecRecord<SecCompilerAccessPolicy>> {
        let rec = validate_sec_record(
            &SecRecord {
                version: 1,
                policy: policy.clone(),
                updated_at: now_iso_utc(),
            },
            validate_sec_compiler_access_policy,
        )?;
        self.extended
            .write_json("server/compiler-access.json", &rec)?;
        Ok(rec)
    }

    // Small convenience check ensuring abs paths on certificates are validated when referenced
    pub fn validate_certificate_paths(cert: &StoredCertificate) -> Result<()> {
        assert_abs_path(&cert.cert_path, "certPath")?;
        assert_abs_path(&cert.key_path, "keyPath")?;
        if let Some(chain) = &cert.chain_path {
            assert_abs_path(chain, "chainPath")?;
        }
        Ok(())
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
