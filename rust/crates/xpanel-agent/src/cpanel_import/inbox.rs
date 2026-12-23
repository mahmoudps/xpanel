//! cPanel's account Maildir has no domain or local-part directory. Move its messages into
//! a reviewed, newly provisioned service mailbox without adopting the account password.

use super::*;
use crate::state_store::FileDesiredStateStore;
use xpanel_core::Limit;

fn mismatch() -> xpanel_core::XpanelError {
    xpanel_err(
        ErrorCode::PreconditionFailed,
        "the main inbox does not match the reviewed mailbox",
    )
}

/// Root messages and Maildir++ folders only. Keep indexes and configuration out of the
/// newly served mailbox. No arbitrary home subtree becomes mailbox content.
fn message(rel: &str) -> Option<(&str, &str)> {
    let path = rel.strip_prefix("mail/")?;
    let (parent, name) = path.rsplit_once('/')?;
    let folder = match parent.split_once('/') {
        Some((label, folder)) if label.starts_with('.') && label.len() > 1 => folder,
        None => parent,
        _ => return None,
    };
    (matches!(folder, "cur" | "new" | "tmp") && !name.is_empty()).then_some((parent, name))
}

/// The inbox's own Dovecot files that move with its messages, as their path below `mail/`: the
/// folders it subscribes, and in each folder the names of the keywords its messages carry.
fn mailbox_file(rel: &str) -> Option<&str> {
    let path = rel.strip_prefix("mail/")?;
    let moves = match path.split_once('/') {
        Some((label, name)) => {
            label.starts_with('.') && label.len() > 1 && name == "dovecot-keywords"
        }
        None => matches!(path, "subscriptions" | "dovecot-keywords"),
    };
    moves.then_some(path)
}

/// Whether a home path is one of the cPanel default inbox's that move into its mailbox.
pub(super) fn moves(rel: &str) -> bool {
    message(rel).is_some() || mailbox_file(rel).is_some()
}

impl ReadState {
    pub(super) fn note_inbox(&mut self, entry: &HomeEntry<'_>) {
        if entry.kind != Kind::File {
            return;
        }
        let is_message = message(entry.rel).is_some();
        if is_message || mailbox_file(entry.rel).is_some() {
            // The original path is never written, so a later hardlink cannot point back to it.
            self.unstored.insert(entry.rel.to_owned());
        }
        if is_message {
            self.inbox_messages += 1;
            self.inbox_bytes = self.inbox_bytes.saturating_add(entry.size);
        }
        if let Some((None, rest)) = mail_store::part(entry.rel) {
            self.unstored.insert(entry.rel.to_owned());
            if mail_store::holds_messages(rest) {
                self.inbox_store = true;
                self.inbox_bytes = self.inbox_bytes.saturating_add(entry.size);
            }
        }
    }

    pub(super) fn add_inbox(
        &self,
        primary: &str,
        mailboxes: &mut Vec<Value>,
        ftp: &[Value],
        mail: &[Value],
    ) -> Result<()> {
        if self.inbox_messages == 0 && !self.inbox_store {
            return Ok(());
        }
        if self.links.contains(&format!("{}/homedir/mail", self.top))
            || self
                .links
                .contains(&format!("{}/homedir/mail/{primary}", self.top))
        {
            return Err(mismatch());
        }
        let mut occupied = self.maildirs.clone();
        occupied.extend(
            mailboxes
                .iter()
                .filter_map(|m| m["address"].as_str().map(str::to_owned)),
        );
        occupied.extend(
            ftp.iter()
                .filter_map(|m| m["login"].as_str().map(str::to_owned)),
        );
        // Never turn an alias from the archive into the new account mailbox.
        for routes in mail.iter().filter(|d| d["domain"] == primary) {
            for alias in routes["forwarders"].as_array().into_iter().flatten() {
                if let Some(local) = alias["local"].as_str() {
                    occupied.insert(format!("{local}@{primary}"));
                }
            }
        }
        // The account signs in to this inbox with its own password.
        let kept = self
            .account_shadow
            .as_deref()
            .and_then(service_password::kept);
        let base = &self.source_user;
        for i in 0..=occupied.len() {
            let local = match i {
                0 => base.clone(),
                1 => format!("{base}-inbox"),
                _ => format!("{base}-inbox-{i}"),
            };
            let address = format!("{local}@{primary}");
            if !occupied.contains(&address) && is_hosted_address(&address) {
                mailboxes.push(json!({
                    "address":address, "mainInbox":true, "maildir":format!("mail/{primary}/{local}"),
                    "hasMaildir":true, "messageCount":(!self.inbox_store).then_some(self.inbox_messages), "mailboxBytes":self.inbox_bytes,
                    "passwordResetRequired":kept.is_none(), "authString":kept,
                }));
                return Ok(());
            }
        }
        Err(mismatch())
    }
}

#[derive(Clone)]
pub(super) struct Inbox {
    address: String,
    path: String,
    remaining: Option<u64>,
}

impl Inbox {
    #[cfg(test)]
    pub(super) fn fixture(address: &str) -> Self {
        let parts = v::normalize_hosted_email(address, "main inbox").unwrap();
        Self {
            address: address.to_owned(),
            path: format!("mail/{}/{}", parts.domain, parts.local),
            remaining: None,
        }
    }

    /// Bind the stream to the account's own service user, including its identity on a sync.
    pub(super) async fn resolve(
        store: &FileDesiredStateStore,
        executor: &LinuxHostExecutor,
        account: &AccountRecord,
        body: &Value,
    ) -> Result<Option<Self>> {
        let Some(mapping) = body.get("mainInbox") else {
            return Ok(None);
        };
        let address = mapping["address"].as_str().ok_or_else(mismatch)?;
        let acc = &account.account;
        let parts = v::normalize_hosted_email(address, "main inbox")?;
        if parts.domain != acc.primary_domain
            || !crate::ports::is_account_home(&acc.home, &acc.username)
        {
            return Err(mismatch());
        }
        let user = store
            .list_service_users(&acc.id)?
            .into_iter()
            .find(|u| {
                u.login == address
                    && u.services.email
                    && u.id == mapping["id"].as_str().unwrap_or_default()
            })
            .ok_or_else(mismatch)?;
        let path = format!("mail/{}/{}", parts.domain, parts.local);
        let mut folder = PathBuf::from(&acc.home);
        let mut exists = true;
        for segment in path.split('/') {
            folder.push(segment);
            match std::fs::symlink_metadata(&folder) {
                Ok(meta) if meta.is_dir() => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    exists = false;
                    break;
                }
                _ => return Err(mismatch()),
            }
        }
        let remaining = match user.mail_quota_mb.ok_or_else(mismatch)? {
            Limit::Unlimited => None,
            Limit::Bounded(mb) => {
                let used = if exists {
                    let report = executor
                        .run_command_as(
                            &owned(&[
                                "/usr/bin/du",
                                "--summarize",
                                "--bytes",
                                "--one-file-system",
                                "--",
                                folder.to_str().ok_or_else(mismatch)?,
                            ]),
                            Some(&acc.username),
                        )
                        .await?;
                    if !report.ok {
                        return Err(mismatch());
                    }
                    report
                        .stdout
                        .split_whitespace()
                        .next()
                        .and_then(|n| n.parse::<u64>().ok())
                        .ok_or_else(mismatch)?
                } else {
                    0
                };
                Some(mb.saturating_mul(MB).saturating_sub(used))
            }
        };
        Ok(Some(Self {
            address: address.to_owned(),
            path,
            remaining,
        }))
    }

    /// The inbox's own folders, empty ones too: without its `cur` Dovecot lists no folder.
    fn folder(&self, rel: &str) -> Option<String> {
        let path = rel.strip_prefix("mail/")?;
        let maildir = match path.split_once('/') {
            Some((label, dir)) if label.starts_with('.') && label.len() > 1 => dir,
            None => path,
            _ => return None,
        };
        matches!(maildir, "cur" | "new" | "tmp")
            .then(|| maildir_on_disk(&format!("{}/{path}", self.path)))
    }

    /// A Maildir name is an opaque unique key apart from the flags after ":2,".
    fn destination(&self, rel: &str) -> Option<String> {
        let Some((folder, name)) = message(rel) else {
            return mailbox_file(rel).map(|path| maildir_on_disk(&format!("{}/{path}", self.path)));
        };
        let flags = name
            .rsplit_once(":2,")
            .filter(|(_, flags)| {
                flags.len() <= 64 && flags.bytes().all(|b| b.is_ascii_alphabetic())
            })
            .map_or_else(String::new, |(_, flags)| format!(":2,{flags}"));
        Some(maildir_on_disk(&format!(
            "{}/{}/{}{flags}",
            self.path,
            folder,
            uuid::Uuid::new_v4().simple()
        )))
    }
}

impl Sink {
    pub(super) fn inbox_path(&self, s: &ReadState, entry: &HomeEntry<'_>) -> Option<String> {
        if !matches!(s.format, "cpmove" | "backup") {
            return None;
        }
        if let Some((mailbox, rest)) = mail_store::part(entry.rel) {
            let (domain, local) = match mailbox {
                Some(named) => named,
                None => self
                    .inbox
                    .as_ref()?
                    .path
                    .strip_prefix("mail/")?
                    .split_once('/')?,
            };
            return Some(format!("{}/{rest}", mail_store::folder(domain, local)));
        }
        let inbox = self.inbox.as_ref()?;
        match entry.kind {
            Kind::File => inbox.destination(entry.rel),
            Kind::Dir => inbox.folder(entry.rel),
            _ => None,
        }
    }

    pub(super) fn verify_inbox(&self, plan: &Value) -> Result<()> {
        let recorded = plan["mailboxes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|m| m["mainInbox"] == true);
        match (&self.inbox, recorded) {
            (None, None) => Ok(()),
            (Some(_), None) if self.cleanup.delta => Ok(()),
            (Some(mailbox), Some(row)) if row["address"] == mailbox.address => {
                let bytes = row["mailboxBytes"].as_u64().ok_or_else(mismatch)?;
                if mailbox.remaining.is_some_and(|available| bytes > available) {
                    return Err(xpanel_err(
                        ErrorCode::LimitExceeded,
                        "the main inbox exceeds the available mailbox quota",
                    ));
                }
                Ok(())
            }
            _ => Err(mismatch()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inbox_quota_and_reviewed_destination_are_checked_before_extraction() {
        use nix::sys::memfd::{MFdFlags, memfd_create};
        let file = std::fs::File::from(memfd_create("mail-test", MFdFlags::MFD_CLOEXEC).unwrap());
        let mut sink = Sink::new(file, PathBuf::new());
        sink.inbox = Some(Inbox {
            address: "bob@bob.example".to_owned(),
            path: "mail/bob.example/bob".to_owned(),
            remaining: Some(8),
        });
        let mut plan =
            json!({"mailboxes":[{"mainInbox":true,"address":"bob@bob.example","mailboxBytes":9}]});
        assert_eq!(
            sink.verify_inbox(&plan).unwrap_err().code,
            ErrorCode::LimitExceeded
        );
        plan["mailboxes"][0]["mailboxBytes"] = json!(8);
        assert!(sink.verify_inbox(&plan).is_ok());
        plan["mailboxes"][0]["address"] = json!("sales@bob.example");
        assert!(sink.verify_inbox(&plan).is_err());
    }
}
