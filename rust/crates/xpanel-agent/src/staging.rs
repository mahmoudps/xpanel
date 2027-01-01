//! Files of a site, read and written one at a time as the account through the confined file helper:
//! what the Site Publisher and an import need of them.

use serde_json::{Value, json};
use xpanel_core::protocol::AccountFileRequest;
use xpanel_core::{ErrorCode, Limit, Result, XpanelError};

use crate::account_files::AccountFileRunner;
use crate::crypto_util::{base64_decode, base64_encode};
use crate::ports::AccountRecord;

fn fail(code: ErrorCode, message: &str) -> XpanelError {
    let mut err = XpanelError::new(code, message);
    err.detail.insert("stateChanged".to_owned(), json!(false));
    err
}

/// Home-relative file operations, each run as the account.
pub(crate) trait StagingFiles {
    async fn read(&self, path: &str) -> Result<Vec<u8>>;
    /// Writes a new file; an existing file is never replaced.
    async fn put(&self, path: &str, bytes: &[u8], mode: u32) -> Result<()>;
    /// Moves a file or folder to the account trash and returns its trash id.
    async fn trash(&self, path: &str) -> Result<String>;
    async fn restore(&self, trash_id: &str) -> Result<()>;
}

/// The host side: each operation runs in the account's confined file helper.
pub(crate) struct ConfinedStagingFiles<'a> {
    pub runner: &'a AccountFileRunner,
    pub account: &'a AccountRecord,
    pub disk_quota_mb: Limit,
}

impl ConfinedStagingFiles<'_> {
    async fn exec(&self, request: AccountFileRequest) -> Result<Value> {
        self.runner
            .execute_request(
                self.account,
                &self.account.account.home,
                self.disk_quota_mb,
                request,
            )
            .await
    }
}

fn unreadable() -> XpanelError {
    fail(
        ErrorCode::ServiceUnavailable,
        "the confined file helper reply could not be verified",
    )
}

impl StagingFiles for ConfinedStagingFiles<'_> {
    async fn read(&self, path: &str) -> Result<Vec<u8>> {
        let v = self
            .exec(AccountFileRequest::GetBytes {
                path: path.to_owned(),
            })
            .await?;
        let raw = v["contentBase64"]
            .as_str()
            .and_then(base64_decode)
            .ok_or_else(unreadable)?;
        if v["sizeBytes"].as_u64() != Some(raw.len() as u64) {
            return Err(fail(
                ErrorCode::Conflict,
                "a file changed while it was read",
            ));
        }
        Ok(raw)
    }
    async fn put(&self, path: &str, bytes: &[u8], mode: u32) -> Result<()> {
        let request = AccountFileRequest::PutBytes {
            path: path.to_owned(),
            content_base64: base64_encode(bytes),
            overwrite: false,
            mode,
        };
        self.exec(request).await.map(|_| ())
    }
    async fn trash(&self, path: &str) -> Result<String> {
        let v = self
            .exec(AccountFileRequest::Trash {
                path: path.to_owned(),
            })
            .await?;
        v["id"].as_str().map(str::to_owned).ok_or_else(unreadable)
    }
    async fn restore(&self, trash_id: &str) -> Result<()> {
        let request = AccountFileRequest::Restore {
            trash_id: trash_id.to_owned(),
            overwrite: false,
        };
        self.exec(request).await.map(|_| ())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};
    use xpanel_core::{Account, AccountStatus, ShellAccess, SiteType};

    use crate::ports::{DomainRecord, ExtendedAccountFields};

    const ACC: &str = "11111111-1111-4111-8111-111111111111";

    pub(crate) fn account() -> AccountRecord {
        AccountRecord {
            account: Account {
                id: ACC.to_owned(),
                username: "alice".to_owned(),
                uid: 1001,
                gid: 1001,
                home: "/home/alice".to_owned(),
                primary_domain: "alice.example.test".to_owned(),
                plan_id: "p1".to_owned(),
                owner_id: None,
                status: AccountStatus::Active,
                suspend_reason: None,
                contact_email: "alice@example.test".to_owned(),
                ipv4: "192.0.2.10".to_owned(),
                ipv6: None,
                shell: ShellAccess::None,
                created_at: "2026-01-01T00:00:00Z".to_owned(),
            },
            extra: ExtendedAccountFields::default(),
        }
    }

    pub(crate) fn domain(id: &str, name: &str, kind: &str, doc_root: &str) -> DomainRecord {
        serde_json::from_value(json!({
            "id": id, "accountId": ACC, "name": name, "kind": kind,
            "docRoot": doc_root, "siteType": SiteType::Php,
        }))
        .unwrap()
    }

    /// A trashed file: its path, content and mode.
    type Trashed = (String, Vec<u8>, u32);

    /// Home-relative folders, files (content, mode) and links, as the confined helper sees them.
    #[derive(Default)]
    pub(crate) struct MemFiles {
        dirs: RefCell<BTreeSet<String>>,
        files: RefCell<BTreeMap<String, (Vec<u8>, u32)>>,
        trash: RefCell<BTreeMap<String, Vec<Trashed>>>,
    }

    fn under(path: &str, root: &str) -> Option<String> {
        path.strip_prefix(&format!("{root}/")).map(str::to_owned)
    }

    fn missing() -> XpanelError {
        XpanelError::new(ErrorCode::NotFound, "missing")
    }

    impl MemFiles {
        pub(crate) fn with(files: &[(&str, &str)]) -> Self {
            let mem = Self::default();
            for (path, content) in files {
                mem.write(path, content);
            }
            mem
        }
        fn write(&self, path: &str, content: &str) {
            let parts: Vec<&str> = path.split('/').collect();
            for end in 1..parts.len() {
                self.dirs.borrow_mut().insert(parts[..end].join("/"));
            }
            self.files
                .borrow_mut()
                .insert(path.to_owned(), (content.as_bytes().to_vec(), 0o640));
        }
        pub(crate) fn content(&self, path: &str) -> Option<String> {
            self.files
                .borrow()
                .get(path)
                .map(|(c, _)| String::from_utf8(c.clone()).unwrap())
        }
    }

    impl StagingFiles for MemFiles {
        async fn read(&self, path: &str) -> Result<Vec<u8>> {
            self.files
                .borrow()
                .get(path)
                .map(|(c, _)| c.clone())
                .ok_or_else(missing)
        }
        async fn put(&self, path: &str, bytes: &[u8], mode: u32) -> Result<()> {
            let parent = path.rsplit_once('/').map_or("", |(p, _)| p);
            if !self.dirs.borrow().contains(parent) {
                return Err(missing());
            }
            if self.files.borrow().contains_key(path) {
                return Err(XpanelError::new(ErrorCode::Conflict, "exists"));
            }
            self.files
                .borrow_mut()
                .insert(path.to_owned(), (bytes.to_vec(), mode));
            Ok(())
        }
        async fn trash(&self, path: &str) -> Result<String> {
            let mut moved = Vec::new();
            if let Some((c, m)) = self.files.borrow_mut().remove(path) {
                moved.push((path.to_owned(), c, m));
            } else if self.dirs.borrow_mut().remove(path) {
                self.dirs.borrow_mut().retain(|d| under(d, path).is_none());
                let inside: Vec<String> = self
                    .files
                    .borrow()
                    .keys()
                    .filter(|p| under(p, path).is_some())
                    .cloned()
                    .collect();
                for p in inside {
                    let (c, m) = self.files.borrow_mut().remove(&p).unwrap();
                    moved.push((p, c, m));
                }
            } else {
                return Err(missing());
            }
            let id = format!("trash-{}", self.trash.borrow().len() + 1);
            self.trash.borrow_mut().insert(id.clone(), moved);
            Ok(id)
        }
        async fn restore(&self, trash_id: &str) -> Result<()> {
            let items = self
                .trash
                .borrow_mut()
                .remove(trash_id)
                .ok_or_else(missing)?;
            for (p, c, m) in items {
                self.files.borrow_mut().insert(p, (c, m));
            }
            Ok(())
        }
    }
}
