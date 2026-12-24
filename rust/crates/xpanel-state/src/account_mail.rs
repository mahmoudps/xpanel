//! The mail routing of every account on disk: each record is saved under the account that owns
//! it, in its domain's folder (`accounts/<username>/mail/<domain>/<list>.json`), or in the
//! account's own `mail/<list>.json` when it names no domain (an account-wide filter or spam
//! setting). A mailbox's vacation reply is `mail/<domain>/vacations/<mailbox>.json`.
//!
//! The panel works on the whole `MailRoutingState`; `split` turns it into these files and `read`
//! gathers them back, so removing an account's folder removes its mail routing with it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::atomic::{
    list_json_files, list_subdirs, read_json_if_exists, read_json_value_if_exists,
};
use crate::generation::encode_uri_component;
use crate::paths::{self, MailList};
use crate::types::MailRoutingState;

/// Mail routing files are root-only: they name every address and destination of an account.
pub const MAIL_FILE_MODE: u32 = 0o600;

const VACATIONS_DIR: &str = "vacations";

fn validation(msg: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, msg)
}

/// Who owns a mail record: the account by id, or the account of the record's domain.
#[derive(Debug, Default)]
pub struct MailOwners {
    usernames_by_account_id: BTreeMap<String, String>,
    usernames_by_domain: BTreeMap<String, String>,
}

impl MailOwners {
    /// `accounts` is (account id, username); `domains` is (domain name, account id).
    pub fn new<'a>(
        accounts: impl IntoIterator<Item = (&'a str, &'a str)>,
        domains: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Self {
        let usernames_by_account_id: BTreeMap<String, String> = accounts
            .into_iter()
            .map(|(id, username)| (id.to_owned(), username.to_owned()))
            .collect();
        let usernames_by_domain = domains
            .into_iter()
            .filter_map(|(domain, account_id)| {
                usernames_by_account_id
                    .get(account_id)
                    .map(|u| (domain.to_ascii_lowercase(), u.clone()))
            })
            .collect();
        Self {
            usernames_by_account_id,
            usernames_by_domain,
        }
    }

    pub(crate) fn owner(&self, record: &Value, domain: Option<&str>) -> Option<&str> {
        match record.get("accountId").and_then(Value::as_str) {
            Some(id) => self.usernames_by_account_id.get(id),
            None => domain.and_then(|d| self.usernames_by_domain.get(d)),
        }
        .map(String::as_str)
    }
}

/// The routing split into its account files, and the records no account owns.
#[derive(Debug, Default, PartialEq)]
pub struct MailRoutingFiles {
    /// State-relative path to the file's JSON: a list, or one vacation object.
    pub files: BTreeMap<String, Value>,
    pub orphans: Vec<Value>,
}

fn domain_part(address: &str) -> Option<&str> {
    address.rsplit_once('@').map(|(_, d)| d)
}

/// The domain a record belongs to: its own domain field, else the domain of its address.
pub fn record_domain(record: &Value) -> Result<Option<String>> {
    let named = ["domain", "sourceDomain"]
        .iter()
        .find_map(|k| record.get(*k).and_then(Value::as_str))
        .or_else(|| {
            ["sourceAddress", "address", "mailbox"]
                .iter()
                .find_map(|k| record.get(*k).and_then(Value::as_str))
                .and_then(domain_part)
        });
    let Some(raw) = named.filter(|d| !d.is_empty()) else {
        return Ok(None);
    };
    crate::validate::validate_domain_name(raw)
        .map(Some)
        .map_err(|_| validation(format!("a mail record names an invalid domain \"{raw}\"")))
}

/// Splits the routing into the files of the accounts that own each record.
pub fn split(routing: &MailRoutingState, owners: &MailOwners) -> Result<MailRoutingFiles> {
    let mut out = MailRoutingFiles::default();
    let lists: [(MailList, &[Value]); 7] = [
        (MailList::Forwarders, &routing.forwarders),
        (MailList::DomainForwarders, &routing.domain_forwarders),
        (MailList::DefaultAddresses, &routing.default_addresses),
        (MailList::Filters, &routing.filters),
        (
            MailList::Autoresponders,
            routing.autoresponders.as_deref().unwrap_or_default(),
        ),
        (
            MailList::MailingLists,
            routing.mailing_lists.as_deref().unwrap_or_default(),
        ),
        (
            MailList::SpamPolicies,
            routing.spam_policies.as_deref().unwrap_or_default(),
        ),
    ];
    for (list, records) in lists {
        for record in records {
            let domain = record_domain(record)?;
            let Some(username) = owners.owner(record, domain.as_deref()) else {
                out.orphans.push(record.clone());
                continue;
            };
            let rel = paths::account_mail_list(username, domain.as_deref(), list);
            out.files
                .entry(rel)
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()
                .expect("mail list files are arrays")
                .push(record.clone());
        }
    }
    for vacation in &routing.vacations {
        let mailbox = vacation
            .get("mailbox")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
            .ok_or_else(|| validation("a vacation needs a mailbox"))?;
        let Some(domain) = record_domain(vacation)? else {
            return Err(validation(format!(
                "the vacation mailbox \"{mailbox}\" has no domain"
            )));
        };
        let Some(username) = owners.owner(vacation, Some(&domain)) else {
            out.orphans.push(vacation.clone());
            continue;
        };
        let rel = paths::account_mail_vacation(username, &domain, &encode_uri_component(mailbox));
        if out.files.insert(rel, vacation.clone()).is_some() {
            return Err(validation(format!(
                "duplicate vacation for mailbox \"{mailbox}\""
            )));
        }
    }
    Ok(out)
}

fn read_list(root: &Path, rel: &str) -> Result<Vec<Value>> {
    let path = crate::atomic::confined_state_path(root, rel)?;
    Ok(read_json_if_exists::<Vec<Value>>(&path)?.unwrap_or_default())
}

/// Every mail routing file of every account on disk, as state-relative paths. Other files of
/// the mail folders (the archive policy, a mailbox's own settings) are not mail routing.
pub fn existing_files(root: &Path) -> Result<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for username in list_subdirs(&root.join(paths::ACCOUNTS_DIR))? {
        let mut domains: Vec<Option<String>> = vec![None];
        domains.extend(
            list_subdirs(&root.join(paths::account_mail_dir(&username)))?
                .into_iter()
                .map(Some),
        );
        for domain in &domains {
            for list in MailList::ALL {
                let rel = paths::account_mail_list(&username, domain.as_deref(), list);
                if root.join(&rel).exists() {
                    out.insert(rel);
                }
            }
            if let Some(domain) = domain {
                let dir = format!(
                    "{}/{domain}/{VACATIONS_DIR}",
                    paths::account_mail_dir(&username)
                );
                for file in list_json_files(&root.join(&dir))? {
                    if let Some(name) = file.file_name().and_then(|n| n.to_str()) {
                        out.insert(format!("{dir}/{name}"));
                    }
                }
            }
        }
    }
    Ok(out)
}

/// Gathers the mail routing of every account; `None` when no account has any.
pub fn read(root: &Path) -> Result<Option<MailRoutingState>> {
    read_of(root, &list_subdirs(&root.join(paths::ACCOUNTS_DIR))?)
}

/// Gathers the mail routing of the named accounts; `None` when none of them has any.
pub fn read_of(root: &Path, usernames: &[String]) -> Result<Option<MailRoutingState>> {
    let mut lists: BTreeMap<MailList, Vec<Value>> = BTreeMap::new();
    let mut vacations = Vec::new();
    for username in usernames {
        let mut domains: Vec<Option<String>> = vec![None];
        domains.extend(
            list_subdirs(&root.join(paths::account_mail_dir(username)))?
                .into_iter()
                .map(Some),
        );
        for domain in &domains {
            for list in MailList::ALL {
                let rel = paths::account_mail_list(username, domain.as_deref(), list);
                lists
                    .entry(list)
                    .or_default()
                    .extend(read_list(root, &rel)?);
            }
            if let Some(domain) = domain {
                let dir = root.join(format!(
                    "{}/{domain}/{VACATIONS_DIR}",
                    paths::account_mail_dir(username)
                ));
                for file in list_json_files(&dir)? {
                    if let Some(v) = read_json_value_if_exists(&file)? {
                        vacations.push(v);
                    }
                }
            }
        }
    }
    let mut take = |list: MailList| lists.remove(&list).unwrap_or_default();
    let some_if_any = |v: Vec<Value>| (!v.is_empty()).then_some(v);
    let routing = MailRoutingState {
        forwarders: take(MailList::Forwarders),
        domain_forwarders: take(MailList::DomainForwarders),
        default_addresses: take(MailList::DefaultAddresses),
        filters: take(MailList::Filters),
        vacations,
        autoresponders: some_if_any(take(MailList::Autoresponders)),
        mailing_lists: some_if_any(take(MailList::MailingLists)),
        spam_policies: some_if_any(take(MailList::SpamPolicies)),
    };
    Ok((routing != MailRoutingState::default()).then_some(routing))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ALICE: &str = "11111111-1111-4111-8111-111111111111";
    const BOB: &str = "22222222-2222-4222-8222-222222222222";

    fn owners() -> MailOwners {
        MailOwners::new(
            [(ALICE, "alice"), (BOB, "bob")],
            [("alice.test", ALICE), ("bob.test", BOB)],
        )
    }

    #[test]
    fn records_land_in_their_owner_domain_files() {
        let routing = MailRoutingState {
            forwarders: vec![
                json!({"accountId": ALICE, "sourceAddress": "a@alice.test"}),
                json!({"accountId": BOB, "sourceAddress": "b@bob.test"}),
                json!({"accountId": "33333333-3333-4333-8333-333333333333", "sourceAddress": "x@gone.test"}),
            ],
            domain_forwarders: vec![json!({"accountId": ALICE, "sourceDomain": "alice.test"})],
            filters: vec![json!({"accountId": ALICE, "scope": "account"})],
            vacations: vec![json!({"mailbox": "info@bob.test"})],
            spam_policies: Some(vec![
                json!({"scope": "mailbox", "mailbox": "info@alice.test"}),
            ]),
            ..MailRoutingState::default()
        };
        let out = split(&routing, &owners()).unwrap();
        assert_eq!(out.orphans.len(), 1);
        let names: Vec<&str> = out.files.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            [
                "accounts/alice/mail/alice.test/domain-forwarders.json",
                "accounts/alice/mail/alice.test/forwarders.json",
                "accounts/alice/mail/alice.test/spam-policies.json",
                "accounts/alice/mail/filters.json",
                "accounts/bob/mail/bob.test/forwarders.json",
                "accounts/bob/mail/bob.test/vacations/info%40bob.test.json",
            ]
        );
    }

    #[test]
    fn a_hostile_domain_never_becomes_a_path() {
        let routing = MailRoutingState {
            forwarders: vec![json!({"accountId": ALICE, "sourceAddress": "a@../../etc"})],
            ..MailRoutingState::default()
        };
        assert!(split(&routing, &owners()).is_err());
    }
}
