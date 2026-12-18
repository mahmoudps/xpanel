//! The server settings store: files under `<state_root>/server/` (`paths::SERVER_DIR`), by their
//! path inside that folder, with confined relative paths, safe segment normalization and atomic
//! JSON writes. Every write and removal holds the state writer lease and journals the file's
//! pre-image, so it never interleaves with another state change and a crash leaves no half write.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::atomic::{
    confined_state_path, list_json_files, list_subdirs, read_json_if_exists,
    read_json_value_if_exists,
};
use crate::lock::{WriterLock, WriterLockOptions};
use crate::types::{BackupDestination, BackupSchedule, DnsTemplate, FilesystemQuotaState};

#[derive(Debug, Clone)]
pub struct ServerSettingsStore {
    state_root: PathBuf,
    base_dir: PathBuf,
    lock: WriterLock,
}

pub(crate) fn safe_segment(raw: &str) -> Result<String> {
    if raw.is_empty()
        || raw == "."
        || raw == ".."
        || raw.contains("..")
        || !raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
    {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            format!("invalid state path segment: {raw}"),
        ));
    }
    Ok(raw.to_owned())
}

impl ServerSettingsStore {
    pub fn new(lock: WriterLock) -> Self {
        let state_root = lock.state_dir().to_path_buf();
        let base_dir = state_root.join(crate::paths::SERVER_DIR);
        Self {
            state_root,
            base_dir,
            lock,
        }
    }

    pub fn from_root(state_root: impl Into<PathBuf>) -> Self {
        Self::new(WriterLock::new(
            state_root.into(),
            WriterLockOptions::default(),
        ))
    }

    pub fn state_root(&self) -> &Path {
        &self.state_root
    }

    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    pub fn resolve_rel(&self, rel: &str) -> Result<PathBuf> {
        confined_state_path(&self.base_dir, rel)
    }

    pub fn read_or_default<T: DeserializeOwned>(&self, rel: &str, default: T) -> Result<T> {
        let path = self.resolve_rel(rel)?;
        Ok(read_json_if_exists(&path)?.unwrap_or(default))
    }

    pub fn read_if_exists<T: DeserializeOwned>(&self, rel: &str) -> Result<Option<T>> {
        let path = self.resolve_rel(rel)?;
        read_json_if_exists(&path)
    }

    pub fn read_value_if_exists(&self, rel: &str) -> Result<Option<serde_json::Value>> {
        let path = self.resolve_rel(rel)?;
        read_json_value_if_exists(&path)
    }

    pub fn write_json<T: Serialize>(&self, rel: &str, data: &T) -> Result<()> {
        self.write_json_with_mode(rel, data, 0o600)
    }

    pub fn write_json_with_mode<T: Serialize>(&self, rel: &str, data: &T, mode: u32) -> Result<()> {
        self.resolve_rel(rel)?;
        crate::lock::write_setting(&self.lock, &crate::paths::server_file(rel), data, mode)
    }

    /// `write_json` under a lease the caller holds for its own read-check-write.
    pub fn write_json_under<T: Serialize>(
        &self,
        lease: &mut crate::lock::FileWriterLease,
        rel: &str,
        data: &T,
    ) -> Result<()> {
        self.resolve_rel(rel)?;
        crate::lock::write_setting_under(lease, &crate::paths::server_file(rel), data, 0o600)
    }

    pub fn remove(&self, rel: &str) -> Result<()> {
        self.resolve_rel(rel)?;
        crate::lock::remove_setting(&self.lock, &crate::paths::server_file(rel))
    }

    pub fn list_json_names(&self, sub_dir: &str) -> Result<Vec<String>> {
        let dir = self.resolve_rel(sub_dir)?;
        let files = list_json_files(&dir)?;
        let mut names = Vec::with_capacity(files.len());
        for p in files {
            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                names.push(stem.to_owned());
            }
        }
        Ok(names)
    }

    pub fn list_files<T: DeserializeOwned>(&self, sub_dir: &str) -> Result<Vec<T>> {
        let dir = self.resolve_rel(sub_dir)?;
        let files = list_json_files(&dir)?;
        let mut out = Vec::with_capacity(files.len());
        for path in files {
            if let Some(item) = read_json_if_exists::<T>(&path)? {
                out.push(item);
            }
        }
        Ok(out)
    }

    pub fn list_subdirs(&self, sub_dir: &str) -> Result<Vec<String>> {
        let dir = self.resolve_rel(sub_dir)?;
        list_subdirs(&dir)
    }

    // -----------------------------------------------------------------------
    // Setup Wizard & Quota State
    // -----------------------------------------------------------------------

    pub fn get_quota_state(&self) -> Result<Option<FilesystemQuotaState>> {
        self.read_if_exists("quota-state.json")
    }

    pub fn save_quota_state(&self, state: &FilesystemQuotaState) -> Result<()> {
        self.write_json("quota-state.json", state)
    }

    // -----------------------------------------------------------------------
    // DNS Templates
    // -----------------------------------------------------------------------

    pub fn list_dns_templates(&self) -> Result<Vec<DnsTemplate>> {
        self.list_files("dns/templates")
    }

    pub fn get_dns_template(&self, name: &str) -> Result<Option<DnsTemplate>> {
        let seg = safe_segment(name)?;
        self.read_if_exists(&format!("dns/templates/{seg}.json"))
    }

    pub fn save_dns_template(&self, template: &DnsTemplate) -> Result<()> {
        let seg = safe_segment(&template.name)?;
        self.write_json(&format!("dns/templates/{seg}.json"), template)
    }

    pub fn delete_dns_template(&self, name: &str) -> Result<()> {
        let seg = safe_segment(name)?;
        self.remove(&format!("dns/templates/{seg}.json"))
    }

    // -----------------------------------------------------------------------
    // Backups & Transfers
    // -----------------------------------------------------------------------

    pub fn list_backup_destinations(&self) -> Result<Vec<BackupDestination>> {
        self.list_files("backups/destinations")
    }

    pub fn get_backup_destination(&self, id: &str) -> Result<Option<BackupDestination>> {
        let seg = safe_segment(id)?;
        self.read_if_exists(&format!("backups/destinations/{seg}.json"))
    }

    pub fn save_backup_destination(&self, dest: &BackupDestination) -> Result<()> {
        let seg = safe_segment(&dest.id)?;
        self.write_json(&format!("backups/destinations/{seg}.json"), dest)
    }

    pub fn delete_backup_destination(&self, id: &str) -> Result<()> {
        let seg = safe_segment(id)?;
        self.remove(&format!("backups/destinations/{seg}.json"))
    }

    pub fn get_backup_schedule(&self) -> Result<BackupSchedule> {
        self.read_or_default(
            "backups/schedule.json",
            BackupSchedule {
                enabled: false,
                frequency: "daily".to_owned(),
                kind: "compressed".to_owned(),
                full_weekday: 0,
                strict_retention: false,
                cron: None,
                retention_count: 7,
                retention_weekly: 4,
                retention_monthly: 0,
                compress: "gzip".to_owned(),
                selected_account_ids: Vec::new(),
                destination_ids: Vec::new(),
                include_databases: true,
                include_mail: true,
                include_dns: true,
                include_control: true,
                // Never saved: no time, so the revision stays the same until the first save.
                updated_at: String::new(),
            },
        )
    }

    pub fn save_backup_schedule(&self, schedule: &BackupSchedule) -> Result<()> {
        self.write_json("backups/schedule.json", schedule)
    }
}

fn canonical(v: &serde_json::Value, out: &mut String) {
    match v {
        serde_json::Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::Value::String(k.clone()).to_string());
                out.push(':');
                canonical(&m[k], out);
            }
            out.push('}');
        }
        serde_json::Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// SHA-256 over the canonical JSON (sorted keys) of `v`.
pub fn revision_of(v: &serde_json::Value) -> String {
    let mut text = String::new();
    canonical(v, &mut text);
    hex::encode(<sha2::Sha256 as sha2::Digest>::digest(text.as_bytes()))
}
