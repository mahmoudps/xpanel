//! What opens a mailbox besides its password, and which other mailboxes of the account read it.
//! Both are part of the mailbox's own record, so a copy, a move or a deletion of the mailbox
//! takes them along.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use xpanel_core::Result;

use crate::validate::{parse_service_login, validation};

/// Device passwords of one mailbox.
pub const MAX_APP_PASSWORDS: usize = 25;
/// Shares of one mailbox.
pub const MAX_SHARES: usize = 100;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MailAccess {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub app_passwords: Vec<AppPassword>,
    /// Mail programs are refused the mailbox password; webmail and the panel keep it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub app_passwords_only: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shares: Vec<MailShare>,
}

/// A password made for one device. Only its digest is kept: it is random and long, so a digest
/// without a salt gives nothing away, and Dovecot finds the entry by it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppPassword {
    pub id: String,
    pub label: String,
    /// SHA-256 of the password, lowercase hexadecimal.
    pub digest: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShareRights {
    Read,
    Write,
}

impl ShareRights {
    /// The rights in Dovecot's letters. Nobody but the owner removes a folder; a reader leaves the
    /// read marks as they are, because all who read a folder see the same ones.
    pub fn letters(self) -> &'static str {
        match self {
            Self::Read => "lr",
            Self::Write => "lrwstipek",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailShare {
    pub id: String,
    /// The address of the mailbox that sees it, one of the same account.
    pub with: String,
    /// One folder and those below it; the whole mailbox without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    pub rights: ShareRights,
    /// The other mailbox may send with this mailbox's address.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub send_as: bool,
}

impl MailShare {
    /// Both reach one folder for the same mailbox, so which rights count would be a guess.
    fn overlaps(&self, other: &Self) -> bool {
        let below = |a: &str, b: &str| {
            let rest = b.strip_prefix(a);
            rest.is_some_and(|r| r.is_empty() || r.starts_with('.'))
        };
        self.with == other.with
            && match (&self.folder, &other.folder) {
                (None, _) | (_, None) => true,
                (Some(a), Some(b)) => {
                    a == b || (below(a, b) && a != "INBOX") || (below(b, a) && b != "INBOX")
                }
            }
    }
}

/// What one mailbox gets from another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedMailbox<'a> {
    pub owner: &'a str,
    /// The folder it is shown as, after [`xpanel_os::mail::SHARED_PREFIX`].
    pub name: String,
    pub shares: Vec<&'a MailShare>,
}

impl MailAccess {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The record of `login` as it may be saved. Whether the other mailboxes exist is the
    /// store's to check when the shares change.
    pub fn validated(&self, login: &str) -> Result<Self> {
        if self.app_passwords.len() > MAX_APP_PASSWORDS {
            return Err(validation(format!(
                "a mailbox can have at most {MAX_APP_PASSWORDS} device passwords"
            )));
        }
        let mut ids = BTreeSet::new();
        for p in &self.app_passwords {
            let digest = p.digest.len() == 64
                && p.digest
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
            if !digest || !is_word(&p.id) || !ids.insert(&p.id) {
                return Err(validation("a device password of this mailbox is damaged"));
            }
            assert_label(&p.label)?;
        }
        if self.app_passwords_only && self.app_passwords.is_empty() {
            return Err(validation(
                "create a device password before mail programs are asked for one",
            ));
        }
        if self.shares.len() > MAX_SHARES {
            return Err(validation(format!(
                "a mailbox can be shared at most {MAX_SHARES} times"
            )));
        }
        let mut shares: Vec<MailShare> = Vec::with_capacity(self.shares.len());
        for share in &self.shares {
            if !is_word(&share.id) || shares.iter().any(|s| s.id == share.id) {
                return Err(validation("a share of this mailbox is damaged"));
            }
            // It becomes part of the tables of the mail programs.
            let (local, domain) = parse_service_login(&share.with.trim().to_ascii_lowercase())?;
            let with = format!("{local}@{domain}");
            if with.eq_ignore_ascii_case(login) {
                return Err(validation("a mailbox cannot be shared with itself"));
            }
            let folder = share.folder.as_deref().map(assert_folder).transpose()?;
            let share = MailShare {
                with,
                folder,
                ..share.clone()
            };
            if shares.iter().any(|s| s.overlaps(&share)) {
                return Err(validation(format!(
                    "two shares with {} cover the same folder",
                    share.with
                ))
                .on_field("shares"));
            }
            shares.push(share);
        }
        Ok(Self {
            shares,
            ..self.clone()
        })
    }
}

impl MailAccess {
    /// Adds `share`, or gives the one of the same mailbox and folder its rights.
    pub fn share(&mut self, share: MailShare) {
        let same = |s: &&mut MailShare| {
            s.with.eq_ignore_ascii_case(share.with.trim()) && s.folder == share.folder
        };
        match self.shares.iter_mut().find(same) {
            Some(held) => {
                *held = MailShare {
                    id: held.id.clone(),
                    ..share
                }
            }
            None => self.shares.push(share),
        }
    }
}

fn is_word(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// The name of a device as the user wrote it.
pub fn assert_label(label: &str) -> Result<String> {
    let label = label.trim();
    if label.is_empty() || label.chars().count() > 60 || label.chars().any(char::is_control) {
        return Err(
            validation("the name of the device must have 1 to 60 characters").on_field("label"),
        );
    }
    Ok(label.to_owned())
}

/// A folder in the spelling of the mail server. The marks that Dovecot reads as a pattern or a
/// quote in a rules file would share other folders too.
fn assert_folder(folder: &str) -> Result<String> {
    let bad = |c: char| c.is_control() || matches!(c, '"' | '\\' | '*' | '?' | '%' | '/');
    if folder.trim() != folder
        || folder.is_empty()
        || folder.len() > 255
        || folder.chars().any(bad)
        || folder.split('.').any(str::is_empty)
    {
        return Err(validation(
            "this folder cannot be shared: its name has a character that is not allowed there",
        )
        .on_field("folder"));
    }
    Ok(if folder.eq_ignore_ascii_case("INBOX") {
        "INBOX".to_owned()
    } else {
        folder.to_owned()
    })
}

/// What `guest` sees of the mailboxes in `owners`, in the order of their addresses. The name is
/// the part before the `@`, with the domain when it is another one than the guest's; a dot would
/// divide a name into folders.
pub fn shared_with<'a>(
    guest: &str,
    owners: impl IntoIterator<Item = (&'a str, &'a MailAccess)>,
) -> Vec<SharedMailbox<'a>> {
    let mut found: BTreeMap<&str, Vec<&MailShare>> = BTreeMap::new();
    for (owner, access) in owners {
        for share in access.shares.iter().filter(|s| s.with == guest) {
            found.entry(owner).or_default().push(share);
        }
    }
    let domain = |address: &str| address.split_once('@').map(|(_, d)| d.to_owned());
    let mut names = BTreeSet::new();
    let mut out = Vec::with_capacity(found.len());
    for (owner, shares) in found {
        let shown = if domain(owner) == domain(guest) {
            owner.split('@').next().unwrap_or(owner)
        } else {
            owner
        };
        let base = shown.replace('.', "-");
        let mut name = base.clone();
        let mut next = 2;
        while !names.insert(name.clone()) {
            name = format!("{base}-{next}");
            next += 1;
        }
        out.push(SharedMailbox {
            owner,
            name,
            shares,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn share(with: &str, folder: Option<&str>) -> MailShare {
        MailShare {
            id: format!(
                "{}-{}",
                with.len(),
                folder.map_or(0, |f| f.bytes().map(usize::from).sum())
            ),
            with: with.to_owned(),
            folder: folder.map(str::to_owned),
            rights: ShareRights::Read,
            send_as: false,
        }
    }

    fn shares(list: Vec<MailShare>) -> MailAccess {
        MailAccess {
            shares: list,
            ..Default::default()
        }
    }

    #[test]
    fn an_empty_record_is_not_written() {
        assert_eq!(serde_json::to_string(&MailAccess::default()).unwrap(), "{}");
        assert!(serde_json::from_str::<MailAccess>("{}").unwrap().is_empty());
    }

    #[test]
    fn a_share_reaches_one_folder_and_no_pattern() {
        let ok = shares(vec![
            share("Ann@A.test", Some("inbox")),
            share("ann@a.test", Some("عملاء.Old Orders")),
            share("bob@a.test", None),
        ])
        .validated("sales@a.test")
        .unwrap();
        assert_eq!(ok.shares[0].with, "ann@a.test");
        assert_eq!(ok.shares[0].folder.as_deref(), Some("INBOX"));
        for bad in [
            "*", "Old?", "a\"b", "a\\b", "", " a", "a..b", "a\nb", "%", ".a",
        ] {
            let refused = shares(vec![share("ann@a.test", Some(bad))]).validated("sales@a.test");
            assert!(refused.is_err(), "{bad:?}");
        }
        for twice in [
            vec![share("sales@a.test", None)],
            vec![share("ann@a.test, root", None)],
            vec![share("ann", None)],
            vec![share("ann@a.test", None), share("ANN@a.test", Some("Old"))],
            vec![
                share("ann@a.test", Some("Old.2025")),
                share("ann@a.test", Some("Old")),
            ],
        ] {
            assert!(shares(twice).validated("sales@a.test").is_err());
        }
    }

    #[test]
    fn a_share_given_again_changes_its_rights() {
        let mut access = shares(vec![share("ann@a.test", Some("Old"))]);
        access.share(MailShare {
            id: "new".into(),
            rights: ShareRights::Write,
            ..share("ann@a.test", Some("Old"))
        });
        access.share(share("ann@a.test", Some("New")));
        let held: Vec<_> = access.shares.iter().map(|s| s.rights).collect();
        assert_eq!(held, [ShareRights::Write, ShareRights::Read]);
        assert_ne!(access.shares[0].id, "new");
    }

    #[test]
    fn mail_programs_are_not_locked_out_without_an_application_password() {
        let mut access = MailAccess {
            app_passwords_only: true,
            ..Default::default()
        };
        assert!(access.validated("a@a.test").is_err());
        let password = AppPassword {
            id: "p1".into(),
            label: "Phone".into(),
            digest: "a".repeat(64),
            created_at: "2026-01-01T00:00:00.000Z".into(),
        };
        access.app_passwords.push(password.clone());
        assert!(access.validated("a@a.test").is_ok());
        access.app_passwords.push(password);
        assert!(access.validated("a@a.test").is_err(), "one id twice");
    }

    #[test]
    fn a_guest_sees_each_owner_under_one_name() {
        let to_ann = shares(vec![
            share("ann@a.test", Some("Orders")),
            share("ann@a.test", Some("Bills")),
            share("bob@a.test", None),
        ]);
        let all = shares(vec![share("ann@a.test", None)]);
        let owners = [
            ("sales.team@a.test", &to_ann),
            ("sales-team@a.test", &all),
            ("sales.team@b.test", &all),
        ];
        let seen = shared_with("ann@a.test", owners);
        let names: Vec<_> = seen
            .iter()
            .map(|s| (s.owner, s.name.as_str(), s.shares.len()))
            .collect();
        assert_eq!(
            names,
            [
                ("sales-team@a.test", "sales-team", 1),
                ("sales.team@a.test", "sales-team-2", 2),
                ("sales.team@b.test", "sales-team@b-test", 1),
            ]
        );
        assert!(shared_with("eve@a.test", owners).is_empty());
    }
}
