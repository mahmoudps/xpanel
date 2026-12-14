//! Extended features desired-state sub-store rooted at `<state_root>/extended/`.
//!
//! Mirrors `packages/state/src/extended-store.ts` with confined relative paths,
//! safe segment normalization, and atomic JSON writes.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::atomic::{
    atomic_remove, atomic_write_json, confined_state_path, ensure_state_dir, list_json_files,
    list_subdirs, now_iso_utc, read_json_if_exists, read_json_value_if_exists,
};
use crate::types::{
    BackupDestination, BackupSchedule, BackupSnapshotRecord, CalDavCalendar, CardDavContact,
    ClusterNodeRecord, ContainerRecord, DeliveryRecord, DnsTemplate, DomainForwarder, EmailAuthProvisionRecord,
    EmailFilter, EmailForwarder, FilesystemQuotaState, GitRepoRecord, HotlinkProtectionConfig,
    InstalledAppRecord, MailingList, SetupWizardState, SpamSettings, TransferSession,
    VacationResponder, WebDiskConfig, WebExtrasConfig, WebmailIdentity, WebmailMessage,
};

#[derive(Debug, Clone)]
pub struct ExtendedFeaturesStore {
    state_root: PathBuf,
    base_dir: PathBuf,
    state_gid: Option<u32>,
}

fn safe_segment(raw: &str) -> Result<String> {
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

fn sanitize_key(raw: &str) -> Result<String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty()
        || s.len() > 190
        || s.starts_with('.')
        || s.contains("..")
        || !s
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'@' | b'-'))
    {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            format!("invalid state path key: {raw}"),
        ));
    }
    safe_segment(&s.replace('@', "_at_"))
}

impl ExtendedFeaturesStore {
    pub fn new(state_root: impl Into<PathBuf>, state_gid: Option<u32>) -> Self {
        let state_root = state_root.into();
        let base_dir = state_root.join("extended");
        Self {
            state_root,
            base_dir,
            state_gid,
        }
    }

    pub fn from_root(state_root: impl Into<PathBuf>) -> Self {
        Self::new(state_root, None)
    }

    pub fn state_root(&self) -> &Path {
        &self.state_root
    }

    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    pub fn state_gid(&self) -> Option<u32> {
        self.state_gid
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

    pub fn write_json_with_mode<T: Serialize>(
        &self,
        rel: &str,
        data: &T,
        mode: u32,
    ) -> Result<()> {
        let path = self.resolve_rel(rel)?;
        if let Some(parent) = path.parent() {
            ensure_state_dir(parent, self.state_gid)?;
        }
        atomic_write_json(&path, data, mode, self.state_gid)
    }

    pub fn remove(&self, rel: &str) -> Result<()> {
        let path = self.resolve_rel(rel)?;
        atomic_remove(&path).map(|_| ())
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

    pub fn get_setup_wizard(&self) -> Result<Option<SetupWizardState>> {
        self.read_if_exists("setup-wizard.json")
    }

    pub fn save_setup_wizard(&self, state: &SetupWizardState) -> Result<()> {
        self.write_json("setup-wizard.json", state)
    }

    pub fn get_quota_state(&self) -> Result<Option<FilesystemQuotaState>> {
        self.read_if_exists("quota-state.json")
    }

    pub fn save_quota_state(&self, state: &FilesystemQuotaState) -> Result<()> {
        self.write_json("quota-state.json", state)
    }

    // -----------------------------------------------------------------------
    // Mail Forwarders, Mailing Lists, Filters, Spam & Delivery
    // -----------------------------------------------------------------------

    pub fn list_domain_forwarders(&self, account_id: Option<&str>) -> Result<Vec<DomainForwarder>> {
        let items: Vec<DomainForwarder> = self.list_files("mail/domain-forwarders")?;
        Ok(match account_id {
            Some(aid) => items.into_iter().filter(|x| x.account_id == aid).collect(),
            None => items,
        })
    }

    pub fn get_domain_forwarder(&self, id: &str) -> Result<Option<DomainForwarder>> {
        let seg = safe_segment(id)?;
        self.read_if_exists(&format!("mail/domain-forwarders/{seg}.json"))
    }

    pub fn save_domain_forwarder(&self, item: &DomainForwarder) -> Result<()> {
        let seg = safe_segment(&item.id)?;
        self.write_json(&format!("mail/domain-forwarders/{seg}.json"), item)
    }

    pub fn delete_domain_forwarder(&self, id: &str) -> Result<()> {
        let seg = safe_segment(id)?;
        self.remove(&format!("mail/domain-forwarders/{seg}.json"))
    }

    pub fn list_email_forwarders(&self, account_id: Option<&str>) -> Result<Vec<EmailForwarder>> {
        let items: Vec<EmailForwarder> = self.list_files("mail/email-forwarders")?;
        Ok(match account_id {
            Some(aid) => items.into_iter().filter(|x| x.account_id == aid).collect(),
            None => items,
        })
    }

    pub fn get_email_forwarder(&self, id: &str) -> Result<Option<EmailForwarder>> {
        let seg = safe_segment(id)?;
        self.read_if_exists(&format!("mail/email-forwarders/{seg}.json"))
    }

    pub fn save_email_forwarder(&self, item: &EmailForwarder) -> Result<()> {
        let seg = safe_segment(&item.id)?;
        self.write_json(&format!("mail/email-forwarders/{seg}.json"), item)
    }

    pub fn delete_email_forwarder(&self, id: &str) -> Result<()> {
        let seg = safe_segment(id)?;
        self.remove(&format!("mail/email-forwarders/{seg}.json"))
    }

    pub fn list_mailing_lists(&self, account_id: Option<&str>) -> Result<Vec<MailingList>> {
        let items: Vec<MailingList> = self.list_files("mail/mailing-lists")?;
        Ok(match account_id {
            Some(aid) => items.into_iter().filter(|x| x.account_id == aid).collect(),
            None => items,
        })
    }

    pub fn get_mailing_list(&self, id: &str) -> Result<Option<MailingList>> {
        let seg = safe_segment(id)?;
        self.read_if_exists(&format!("mail/mailing-lists/{seg}.json"))
    }

    pub fn save_mailing_list(&self, item: &MailingList) -> Result<()> {
        let seg = safe_segment(&item.id)?;
        self.write_json(&format!("mail/mailing-lists/{seg}.json"), item)
    }

    pub fn delete_mailing_list(&self, id: &str) -> Result<()> {
        let seg = safe_segment(id)?;
        self.remove(&format!("mail/mailing-lists/{seg}.json"))
    }

    pub fn list_email_filters(&self, account_id: Option<&str>) -> Result<Vec<EmailFilter>> {
        let mut items: Vec<EmailFilter> = self.list_files("mail/filters")?;
        if let Some(aid) = account_id {
            items.retain(|x| x.account_id == aid);
        }
        items.sort_by_key(|x| x.priority);
        Ok(items)
    }

    pub fn get_email_filter(&self, id: &str) -> Result<Option<EmailFilter>> {
        let seg = safe_segment(id)?;
        self.read_if_exists(&format!("mail/filters/{seg}.json"))
    }

    pub fn save_email_filter(&self, item: &EmailFilter) -> Result<()> {
        let seg = safe_segment(&item.id)?;
        self.write_json(&format!("mail/filters/{seg}.json"), item)
    }

    pub fn delete_email_filter(&self, id: &str) -> Result<()> {
        let seg = safe_segment(id)?;
        self.remove(&format!("mail/filters/{seg}.json"))
    }

    pub fn get_spam_settings(&self, account_id: &str) -> Result<SpamSettings> {
        let seg = safe_segment(account_id)?;
        self.read_or_default(
            &format!("mail/spam/{seg}.json"),
            SpamSettings {
                account_id: account_id.to_owned(),
                spam_assassin_enabled: true,
                score_threshold: 5.0,
                auto_delete: false,
                auto_delete_score: 8.0,
                spam_box_enabled: true,
                whitelist: Vec::new(),
                blacklist: Vec::new(),
                updated_at: now_iso_utc(),
            },
        )
    }

    pub fn save_spam_settings(&self, settings: &SpamSettings) -> Result<()> {
        let seg = safe_segment(&settings.account_id)?;
        self.write_json(&format!("mail/spam/{seg}.json"), settings)
    }

    pub fn list_delivery_records(&self, account_id: Option<&str>) -> Result<Vec<DeliveryRecord>> {
        let mut items: Vec<DeliveryRecord> = self.list_files("mail/delivery")?;
        if let Some(aid) = account_id {
            items.retain(|x| x.account_id == aid);
        }
        items.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
        Ok(items)
    }

    pub fn append_delivery_record(&self, record: &DeliveryRecord) -> Result<()> {
        let seg = safe_segment(&record.id)?;
        self.write_json(&format!("mail/delivery/{seg}.json"), record)
    }

    // -----------------------------------------------------------------------
    // Webmail (Messages, Identities, Vacation, CalDAV, CardDAV)
    // -----------------------------------------------------------------------

    pub fn list_webmail_messages(
        &self,
        mailbox_login: &str,
        folder: Option<&str>,
    ) -> Result<Vec<WebmailMessage>> {
        let box_seg = sanitize_key(mailbox_login)?;
        let mut items: Vec<WebmailMessage> =
            self.list_files(&format!("webmail/{box_seg}/messages"))?;
        if let Some(f) = folder {
            items.retain(|m| m.folder == f);
        }
        items.sort_by(|a, b| b.sent_at.cmp(&a.sent_at));
        Ok(items)
    }

    pub fn save_webmail_message(&self, msg: &WebmailMessage) -> Result<()> {
        let box_seg = sanitize_key(&msg.mailbox_login)?;
        let id_seg = safe_segment(&msg.id)?;
        self.write_json(&format!("webmail/{box_seg}/messages/{id_seg}.json"), msg)
    }

    pub fn mark_webmail_message_read(&self, mailbox_login: &str, id: &str) -> Result<bool> {
        let box_seg = sanitize_key(mailbox_login)?;
        let id_seg = safe_segment(id)?;
        let rel = format!("webmail/{box_seg}/messages/{id_seg}.json");
        let Some(mut msg) = self.read_if_exists::<WebmailMessage>(&rel)? else {
            return Ok(false);
        };
        msg.read = true;
        self.write_json(&rel, &msg)?;
        Ok(true)
    }

    pub fn delete_webmail_message(&self, mailbox_login: &str, id: &str) -> Result<()> {
        let box_seg = sanitize_key(mailbox_login)?;
        let id_seg = safe_segment(id)?;
        self.remove(&format!("webmail/{box_seg}/messages/{id_seg}.json"))
    }

    pub fn list_webmail_identities(&self, mailbox_login: &str) -> Result<Vec<WebmailIdentity>> {
        let box_seg = sanitize_key(mailbox_login)?;
        self.list_files(&format!("webmail/{box_seg}/identities"))
    }

    pub fn save_webmail_identity(&self, identity: &WebmailIdentity) -> Result<()> {
        let box_seg = sanitize_key(&identity.mailbox_login)?;
        let id_seg = safe_segment(&identity.id)?;
        self.write_json(
            &format!("webmail/{box_seg}/identities/{id_seg}.json"),
            identity,
        )
    }

    pub fn delete_webmail_identity(&self, mailbox_login: &str, id: &str) -> Result<()> {
        let box_seg = sanitize_key(mailbox_login)?;
        let id_seg = safe_segment(id)?;
        self.remove(&format!("webmail/{box_seg}/identities/{id_seg}.json"))
    }

    pub fn get_vacation_responder(&self, mailbox_login: &str) -> Result<VacationResponder> {
        let box_seg = sanitize_key(mailbox_login)?;
        self.read_or_default(
            &format!("webmail/{box_seg}/vacation.json"),
            VacationResponder {
                mailbox_login: mailbox_login.to_owned(),
                enabled: false,
                subject: "Out of Office".to_owned(),
                body: String::new(),
                start_at: None,
                end_at: None,
                updated_at: now_iso_utc(),
            },
        )
    }

    pub fn save_vacation_responder(&self, responder: &VacationResponder) -> Result<()> {
        let box_seg = sanitize_key(&responder.mailbox_login)?;
        self.write_json(&format!("webmail/{box_seg}/vacation.json"), responder)
    }

    pub fn list_calendars(&self, mailbox_login: &str) -> Result<Vec<CalDavCalendar>> {
        let box_seg = sanitize_key(mailbox_login)?;
        self.list_files(&format!("webmail/{box_seg}/calendars"))
    }

    pub fn get_calendar(&self, mailbox_login: &str, id: &str) -> Result<Option<CalDavCalendar>> {
        let box_seg = sanitize_key(mailbox_login)?;
        let id_seg = safe_segment(id)?;
        self.read_if_exists(&format!("webmail/{box_seg}/calendars/{id_seg}.json"))
    }

    pub fn save_calendar(&self, cal: &CalDavCalendar) -> Result<()> {
        let box_seg = sanitize_key(&cal.mailbox_login)?;
        let id_seg = safe_segment(&cal.id)?;
        self.write_json(&format!("webmail/{box_seg}/calendars/{id_seg}.json"), cal)
    }

    pub fn delete_calendar(&self, mailbox_login: &str, id: &str) -> Result<()> {
        let box_seg = sanitize_key(mailbox_login)?;
        let id_seg = safe_segment(id)?;
        self.remove(&format!("webmail/{box_seg}/calendars/{id_seg}.json"))
    }

    pub fn list_contacts(&self, mailbox_login: &str) -> Result<Vec<CardDavContact>> {
        let box_seg = sanitize_key(mailbox_login)?;
        self.list_files(&format!("webmail/{box_seg}/contacts"))
    }

    pub fn save_contact(&self, contact: &CardDavContact) -> Result<()> {
        let box_seg = sanitize_key(&contact.mailbox_login)?;
        let id_seg = safe_segment(&contact.id)?;
        self.write_json(
            &format!("webmail/{box_seg}/contacts/{id_seg}.json"),
            contact,
        )
    }

    pub fn delete_contact(&self, mailbox_login: &str, id: &str) -> Result<()> {
        let box_seg = sanitize_key(mailbox_login)?;
        let id_seg = safe_segment(id)?;
        self.remove(&format!("webmail/{box_seg}/contacts/{id_seg}.json"))
    }

    // -----------------------------------------------------------------------
    // DNS Templates & Email Auth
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

    pub fn get_email_auth(&self, domain: &str) -> Result<Option<EmailAuthProvisionRecord>> {
        let seg = safe_segment(domain)?;
        self.read_if_exists(&format!("dns/email-auth/{seg}.json"))
    }

    pub fn save_email_auth(&self, record: &EmailAuthProvisionRecord) -> Result<()> {
        let seg = safe_segment(&record.domain)?;
        self.write_json(&format!("dns/email-auth/{seg}.json"), record)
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
                retain_count: 7,
                selected_account_ids: Vec::new(),
                destination_ids: Vec::new(),
                include_databases: true,
                include_mail: true,
                updated_at: now_iso_utc(),
            },
        )
    }

    pub fn save_backup_schedule(&self, schedule: &BackupSchedule) -> Result<()> {
        self.write_json("backups/schedule.json", schedule)
    }

    pub fn list_backup_snapshots(
        &self,
        account_id: Option<&str>,
    ) -> Result<Vec<BackupSnapshotRecord>> {
        let mut items: Vec<BackupSnapshotRecord> = self.list_files("backups/snapshots")?;
        if let Some(aid) = account_id {
            items.retain(|x| x.account_id == aid);
        }
        items.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(items)
    }

    pub fn get_backup_snapshot(&self, id: &str) -> Result<Option<BackupSnapshotRecord>> {
        let seg = safe_segment(id)?;
        self.read_if_exists(&format!("backups/snapshots/{seg}.json"))
    }

    pub fn save_backup_snapshot(&self, snap: &BackupSnapshotRecord) -> Result<()> {
        let seg = safe_segment(&snap.id)?;
        self.write_json(&format!("backups/snapshots/{seg}.json"), snap)
    }

    pub fn delete_backup_snapshot(&self, id: &str) -> Result<()> {
        let seg = safe_segment(id)?;
        self.remove(&format!("backups/snapshots/{seg}.json"))
    }

    pub fn list_transfers(&self) -> Result<Vec<TransferSession>> {
        let mut items: Vec<TransferSession> = self.list_files("backups/transfers")?;
        items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Ok(items)
    }

    pub fn get_transfer(&self, id: &str) -> Result<Option<TransferSession>> {
        let seg = safe_segment(id)?;
        self.read_if_exists(&format!("backups/transfers/{seg}.json"))
    }

    pub fn save_transfer(&self, transfer: &TransferSession) -> Result<()> {
        let seg = safe_segment(&transfer.id)?;
        self.write_json(&format!("backups/transfers/{seg}.json"), transfer)
    }

    // -----------------------------------------------------------------------
    // Web Extras, Git, Hotlink, WebDisk, Remote DB Hosts, Containers, Apps, Cluster
    // -----------------------------------------------------------------------

    pub fn get_hotlink_config(&self, account_id: &str) -> Result<HotlinkProtectionConfig> {
        let seg = safe_segment(account_id)?;
        self.read_or_default(
            &format!("web/hotlink/{seg}.json"),
            HotlinkProtectionConfig {
                account_id: account_id.to_owned(),
                enabled: false,
                allowed_domains: Vec::new(),
                extensions: vec![
                    "jpg".to_owned(),
                    "jpeg".to_owned(),
                    "png".to_owned(),
                    "gif".to_owned(),
                    "webp".to_owned(),
                ],
                allow_blank_referrer: true,
                redirect_url: None,
                updated_at: now_iso_utc(),
            },
        )
    }

    pub fn save_hotlink_config(&self, cfg: &HotlinkProtectionConfig) -> Result<()> {
        let seg = safe_segment(&cfg.account_id)?;
        self.write_json(&format!("web/hotlink/{seg}.json"), cfg)
    }

    pub fn get_web_disk_config(&self, account_id: &str) -> Result<WebDiskConfig> {
        let seg = safe_segment(account_id)?;
        self.read_or_default(
            &format!("web/webdisk/{seg}.json"),
            WebDiskConfig {
                account_id: account_id.to_owned(),
                enabled: false,
                read_only: false,
                digest_auth: false,
                path: "/".to_owned(),
                updated_at: now_iso_utc(),
            },
        )
    }

    pub fn save_web_disk_config(&self, cfg: &WebDiskConfig) -> Result<()> {
        let seg = safe_segment(&cfg.account_id)?;
        self.write_json(&format!("web/webdisk/{seg}.json"), cfg)
    }

    pub fn list_git_repos(&self, account_id: &str) -> Result<Vec<GitRepoRecord>> {
        let seg = safe_segment(account_id)?;
        self.list_files(&format!("web/git/{seg}"))
    }

    pub fn get_git_repo(&self, account_id: &str, id: &str) -> Result<Option<GitRepoRecord>> {
        let acc_seg = safe_segment(account_id)?;
        let id_seg = safe_segment(id)?;
        self.read_if_exists(&format!("web/git/{acc_seg}/{id_seg}.json"))
    }

    pub fn save_git_repo(&self, repo: &GitRepoRecord) -> Result<()> {
        let acc_seg = safe_segment(&repo.account_id)?;
        let id_seg = safe_segment(&repo.id)?;
        self.write_json(&format!("web/git/{acc_seg}/{id_seg}.json"), repo)
    }

    pub fn delete_git_repo(&self, account_id: &str, id: &str) -> Result<()> {
        let acc_seg = safe_segment(account_id)?;
        let id_seg = safe_segment(id)?;
        self.remove(&format!("web/git/{acc_seg}/{id_seg}.json"))
    }

    pub fn get_web_extras(&self, account_id: &str) -> Result<WebExtrasConfig> {
        let seg = safe_segment(account_id)?;
        self.read_or_default(
            &format!("web/extras/{seg}.json"),
            WebExtrasConfig {
                account_id: account_id.to_owned(),
                error_pages: Default::default(),
                redirects: Vec::new(),
                mime_types: Default::default(),
                ip_blocker: Vec::new(),
                directory_indexes: "default".to_owned(),
                updated_at: now_iso_utc(),
            },
        )
    }

    pub fn save_web_extras(&self, cfg: &WebExtrasConfig) -> Result<()> {
        let seg = safe_segment(&cfg.account_id)?;
        self.write_json(&format!("web/extras/{seg}.json"), cfg)
    }

    pub fn get_remote_db_hosts(&self, account_id: &str) -> Result<Vec<String>> {
        let seg = safe_segment(account_id)?;
        self.read_or_default(&format!("databases/remote-hosts/{seg}.json"), Vec::new())
    }

    pub fn save_remote_db_hosts(&self, account_id: &str, hosts: &[String]) -> Result<()> {
        let seg = safe_segment(account_id)?;
        self.write_json(&format!("databases/remote-hosts/{seg}.json"), &hosts)
    }

    pub fn list_containers(&self, account_id: &str) -> Result<Vec<ContainerRecord>> {
        let seg = safe_segment(account_id)?;
        self.list_files(&format!("containers/{seg}"))
    }

    pub fn get_container(&self, account_id: &str, id: &str) -> Result<Option<ContainerRecord>> {
        let acc_seg = safe_segment(account_id)?;
        let id_seg = safe_segment(id)?;
        self.read_if_exists(&format!("containers/{acc_seg}/{id_seg}.json"))
    }

    pub fn save_container(&self, container: &ContainerRecord) -> Result<()> {
        let acc_seg = safe_segment(&container.account_id)?;
        let id_seg = safe_segment(&container.id)?;
        self.write_json(&format!("containers/{acc_seg}/{id_seg}.json"), container)
    }

    pub fn delete_container(&self, account_id: &str, id: &str) -> Result<()> {
        let acc_seg = safe_segment(account_id)?;
        let id_seg = safe_segment(id)?;
        self.remove(&format!("containers/{acc_seg}/{id_seg}.json"))
    }

    pub fn list_installed_apps(&self, account_id: &str) -> Result<Vec<InstalledAppRecord>> {
        let seg = safe_segment(account_id)?;
        self.list_files(&format!("apps/{seg}"))
    }

    pub fn get_installed_app(
        &self,
        account_id: &str,
        id: &str,
    ) -> Result<Option<InstalledAppRecord>> {
        let acc_seg = safe_segment(account_id)?;
        let id_seg = safe_segment(id)?;
        self.read_if_exists(&format!("apps/{acc_seg}/{id_seg}.json"))
    }

    pub fn save_installed_app(&self, app: &InstalledAppRecord) -> Result<()> {
        let acc_seg = safe_segment(&app.account_id)?;
        let id_seg = safe_segment(&app.id)?;
        self.write_json(&format!("apps/{acc_seg}/{id_seg}.json"), app)
    }

    pub fn delete_installed_app(&self, account_id: &str, id: &str) -> Result<()> {
        let acc_seg = safe_segment(account_id)?;
        let id_seg = safe_segment(id)?;
        self.remove(&format!("apps/{acc_seg}/{id_seg}.json"))
    }

    pub fn list_cluster_nodes(&self) -> Result<Vec<ClusterNodeRecord>> {
        self.list_files("cluster/nodes")
    }

    pub fn get_cluster_node(&self, id: &str) -> Result<Option<ClusterNodeRecord>> {
        let seg = safe_segment(id)?;
        self.read_if_exists(&format!("cluster/nodes/{seg}.json"))
    }

    pub fn save_cluster_node(&self, node: &ClusterNodeRecord) -> Result<()> {
        let seg = safe_segment(&node.id)?;
        self.write_json(&format!("cluster/nodes/{seg}.json"), node)
    }

    pub fn delete_cluster_node(&self, id: &str) -> Result<()> {
        let seg = safe_segment(id)?;
        self.remove(&format!("cluster/nodes/{seg}.json"))
    }
}
