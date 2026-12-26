//! A saved copy of the desired state: taken between two changes and put back as one change.
//!
//! The copy leaves out the generations, which belong to this server and its control database, the
//! archives of transfers and imports, and every dot name (locks, journals, unfinished writes).

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::generation::merge_uid_allocator_monotonically;
use crate::lock::AUTHORITY_FILE;
use crate::paths;
use crate::store::{StateStore, collect_rel_files_in_dir};
use crate::types::UidAllocatorState;
use crate::validate::{conflict, validation};
use crate::{MutationOptions, StateAuthorityMetadata, WriterLease};

const GENERATIONS_DIR: &str = "generations";

/// One state file, by its path under the state root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateFile {
    pub rel: String,
    pub bytes: Vec<u8>,
    pub mode: u32,
}

fn failed(path: &Path, e: &std::io::Error) -> XpanelError {
    XpanelError::new(
        ErrorCode::ServiceUnavailable,
        format!("{} could not be read or written: {e}", path.display()),
    )
}

/// The files of a copy that a restore puts back. The revision and lease record, the list of
/// deleted accounts and the generations stay this server's own. A path no release of this state
/// layout writes is refused by name, and so is a file that cannot be read.
pub fn read_copy(from: &Path) -> Result<Vec<StateFile>> {
    let mut rels = Vec::new();
    collect_rel_files_in_dir(from, from, &mut rels)?;
    let mut files = Vec::new();
    for rel in rels {
        match rel.split('/').next().unwrap_or(&rel) {
            GENERATIONS_DIR | AUTHORITY_FILE | paths::REMOVED_ACCOUNTS_FILE => continue,
            paths::SERVER_DIR
            | paths::RESELLERS_DIR
            | paths::ACCOUNTS_DIR
            | paths::UID_ALLOCATOR_FILE => {}
            _ => {
                return Err(validation(format!(
                    "the copy holds {rel}, which is no part of the panel's state"
                )));
            }
        }
        let path = from.join(&rel);
        let bytes = std::fs::read(&path).map_err(|e| failed(&path, &e))?;
        let meta = std::fs::metadata(&path).map_err(|e| failed(&path, &e))?;
        files.push(StateFile {
            rel,
            bytes,
            mode: meta.permissions().mode() & 0o777,
        });
    }
    Ok(files)
}

impl StateStore {
    /// Copies the state files, with their modes, into the folder `to`. The writer lease is held
    /// while they are read, so the copy never holds half of a change.
    pub fn copy_files(&self, to: &Path) -> Result<()> {
        let lease = self.acquire_writer_lease()?;
        let mut rels = Vec::new();
        collect_rel_files_in_dir(self.root(), self.root(), &mut rels)?;
        for rel in rels {
            if rel.starts_with(&format!("{GENERATIONS_DIR}/")) {
                continue;
            }
            let (from, into) = (self.root().join(&rel), to.join(&rel));
            if let Some(dir) = into.parent() {
                std::fs::create_dir_all(dir).map_err(|e| failed(dir, &e))?;
            }
            match std::fs::copy(&from, &into) {
                Ok(_) => {}
                // A ledger kept without the lease may go away between the listing and the read.
                Err(e) if e.kind() == ErrorKind::NotFound && !from.exists() => {}
                Err(e) => return Err(failed(&from, &e)),
            }
        }
        lease.release()
    }

    /// Puts files of a saved copy back as one change: all of them, or none after an error or a
    /// crash. A file that already holds the same bytes is left alone.
    pub fn restore_files(&self, files: Vec<StateFile>) -> Result<StateAuthorityMetadata> {
        self.run_locked_mutation_value("restore-files", &MutationOptions::default(), |lease| {
            self.assert_trash_untouched(&files)?;
            let (mut created, mut replaced, mut writes) = (Vec::new(), Vec::new(), Vec::new());
            for mut file in files {
                let path = self.path_for(&file.rel)?;
                if file.rel == paths::UID_ALLOCATOR_FILE {
                    file.bytes = self.keep_given_uids(&file.bytes)?;
                }
                match std::fs::read(&path) {
                    Ok(current) if current == file.bytes => continue,
                    Ok(_) => replaced.push(file.rel.clone()),
                    Err(e) if e.kind() == ErrorKind::NotFound => created.push(file.rel.clone()),
                    Err(e) => return Err(failed(&path, &e)),
                }
                writes.push((path, file));
            }
            let replaced: Vec<&str> = replaced.iter().map(String::as_str).collect();
            lease.record_intent("restore-files", created, &replaced)?;
            for (path, file) in &writes {
                lease.write_state_bytes(path, &file.bytes, file.mode)?;
            }
            Ok(())
        })
    }

    /// An account in the Trash keeps its files as they are until it is restored or deleted, and
    /// a saved copy puts none into the Trash.
    fn assert_trash_untouched(&self, files: &[StateFile]) -> Result<()> {
        let accounts = self.list_stored_accounts(None)?;
        let held: BTreeSet<&str> = accounts
            .iter()
            .filter(|a| a.trash.is_some())
            .map(|a| a.username.as_str())
            .collect();
        for file in files {
            if !held.is_empty()
                && file.rel == format!("{}/cpanel-imports.json", paths::TRANSFERS_DIR)
            {
                return Err(conflict("account trash protects retained imports"));
            }
            let Some(name) = paths::account_of(&file.rel) else {
                continue;
            };
            let saved_in_trash = || {
                file.rel == paths::account_file(name)
                    && serde_json::from_slice::<serde_json::Value>(&file.bytes)
                        .is_ok_and(|v| !v["trash"].is_null())
            };
            if held.contains(name) || saved_in_trash() {
                return Err(conflict("restore retained accounts before a panel restore"));
            }
        }
        Ok(())
    }

    /// The saved list of system UIDs with every UID given since: none is ever given twice.
    fn keep_given_uids(&self, saved: &[u8]) -> Result<Vec<u8>> {
        let saved: UidAllocatorState = serde_json::from_slice(saved)
            .map_err(|_| validation("the saved list of account UIDs is unreadable"))?;
        let current: Option<UidAllocatorState> = self.read_json(paths::UID_ALLOCATOR_FILE)?;
        serde_json::to_vec_pretty(&merge_uid_allocator_monotonically(current.as_ref(), &saved))
            .map_err(|e| validation(format!("invalid list of account UIDs: {e}")))
    }
}
