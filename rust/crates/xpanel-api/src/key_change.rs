//! The change of the server secret (`xpanel-ctl keys change`). The command puts the new secret in
//! place and leaves the one before it in `server.secret.old`; the API, at its start and before it
//! answers anybody, seals again with the new secret whatever the old one sealed. Each value is
//! taken as it is found, so a start that was cut is finished by the next one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;
use xpanel_core::{AuditOutcome, Result};
use xpanel_db::repos::audit::{AuditWriteOptions, append_audit};
use xpanel_db::{Db, NewAuditEntry};
use xpanel_state::StateStore;

use crate::session::{seal_secret_blob, unseal_secret_blob};

/// The values of the server settings that the server secret seals, in hex: the file, where they
/// stand in it (a map of them, or one entry or a list of entries with the field named next), and
/// what they are sealed as.
const SETTINGS: [(&str, &str, Option<&str>, &str); 4] = [
    (
        "node-credentials.json",
        "/tokens",
        None,
        "node-link-token-seal",
    ),
    (
        "transfers/credentials.json",
        "/credentials",
        Some("sealedToken"),
        "transfer-credential-seal",
    ),
    (
        "dns/cluster.json",
        "/members",
        Some("tokenSealed"),
        "dns-cluster-token-seal",
    ),
    (
        "panel/server-assistant.json",
        "/settings",
        Some("keySealed"),
        "server-assistant-key",
    ),
];
const TOTP: &str = "totp-seal";
/// Sealed for the length of a session, and every session ends with the change.
const SESSION_ONLY: [&str; 1] = ["mailbox-seal"];

/// Whether a change of the secret knows what is sealed for `purpose`; one it does not know would
/// be lost by the change.
pub fn covers(purpose: &str) -> bool {
    purpose == TOTP
        || SESSION_ONLY.contains(&purpose)
        || SETTINGS.iter().any(|(_, _, _, known)| *known == purpose)
}

pub fn old_secret_path(secret_file: &Path) -> PathBuf {
    let mut name = secret_file.as_os_str().to_owned();
    name.push(".old");
    name.into()
}

struct Change<'a> {
    old: &'a str,
    new: &'a str,
    sealed: usize,
    unreadable: usize,
}

impl Change<'_> {
    /// The value sealed with the new secret; none when it already is, or when neither secret
    /// opens it, which the change did not cause.
    fn again(&mut self, purpose: &str, sealed: &[u8]) -> Option<Vec<u8>> {
        let open = |secret| {
            let failed = ("unreadable", xpanel_core::ErrorCode::PreconditionFailed);
            unseal_secret_blob(purpose, sealed, secret, failed).ok()
        };
        if open(self.new).is_some() {
            return None;
        }
        let again = open(self.old).and_then(|text| seal_secret_blob(purpose, &text, self.new).ok());
        match again {
            Some(_) => self.sealed += 1,
            None => self.unreadable += 1,
        }
        again
    }

    fn again_in(&mut self, purpose: &str, value: &mut Value) -> bool {
        let sealed = value.as_str().and_then(|text| hex::decode(text).ok());
        let Some(again) = sealed.and_then(|sealed| self.again(purpose, &sealed)) else {
            return false;
        };
        *value = hex::encode(again).into();
        true
    }
}

/// Seals again with `new` everything `old` sealed, and signs everybody out.
pub fn take_over(db: &Db, store: &StateStore, old: &str, new: &str) -> Result<()> {
    if old == new {
        return Ok(());
    }
    let mut change = Change {
        old,
        new,
        sealed: 0,
        unreadable: 0,
    };
    let settings = store.server_settings();
    crate::server_nodes::keep_id(store, old)?;
    for (file, list, field, purpose) in SETTINGS {
        let Some(mut saved) = settings.read_value_if_exists(file)? else {
            continue;
        };
        let values: Vec<&mut Value> = match (saved.pointer_mut(list), field) {
            (Some(Value::Object(map)), None) => map.values_mut().collect(),
            (Some(Value::Array(entries)), Some(field)) => entries
                .iter_mut()
                .filter_map(|e| e.get_mut(field))
                .collect(),
            (Some(entry), Some(field)) => entry.get_mut(field).into_iter().collect(),
            _ => continue,
        };
        let mut changed = false;
        for value in values.into_iter().filter(|value| !value.is_null()) {
            changed |= change.again_in(purpose, value);
        }
        if changed {
            settings.write_json_with_mode(file, &saved, 0o600)?;
        }
    }
    crate::ops_assistant::sign_ledger_again(store, old, new)?;
    xpanel_db::repos::principals::seal_totp_again(db, |sealed| change.again(TOTP, sealed))?;
    append_audit(
        db,
        &NewAuditEntry {
            actor: "host".to_owned(),
            action: "server.keys_changed".to_owned(),
            target: "server".to_owned(),
            detail: BTreeMap::from([
                ("sealedAgain".to_owned(), change.sealed.into()),
                ("unreadable".to_owned(), change.unreadable.into()),
            ]),
            outcome: AuditOutcome::Ok,
            principal_id: None,
            ip: None,
        },
        &AuditWriteOptions::default(),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use xpanel_db::repos::principals::{create_root_principal, find_principal_by_username};
    use xpanel_state::StateStoreConfig;

    const OLD: &str = "the-old-server-secret-of-32-bytes!";
    const NEW: &str = "the-new-server-secret-of-32-bytes!";

    #[test]
    fn everything_the_old_secret_sealed_opens_with_the_new_one() {
        let dir = crate::test_dir::TestDir::new("xpanel-key-change");
        let db = Db::open_path(dir.join("control.db")).unwrap();
        db.migrate().unwrap();
        let store = StateStore::new(StateStoreConfig {
            root: dir.join("state"),
            state_gid: None,
        });
        let hash = "$argon2id$v=19$m=65536,t=3,p=1$c29tZXNhbHQ$c29tZWhhc2hzb21laGFzaA";
        let root = create_root_principal(&db, None, "root", hash, Some(false)).unwrap();
        let seal = |purpose: &str| seal_secret_blob(purpose, b"kept", OLD).unwrap();
        let totp = seal(TOTP);
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE principals SET totp_secret_enc = ?1, totp_enabled_at = '2026-01-01T00:00:00.000Z'
                 WHERE id = ?2",
                (&totp, &root.id),
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
        let hex_of = |purpose: &str| hex::encode(seal(purpose));
        let settings = store.server_settings();
        let files = [
            json!({ "tokens": { "node_a": hex_of(SETTINGS[0].3) }, "announced": null }),
            json!({ "credentials": [
                { "id": "1", "sealedToken": hex_of(SETTINGS[1].3) },
                { "id": "2", "sealedToken": "00" },
            ] }),
            json!({ "members": [{ "name": "ns2", "tokenSealed": hex_of(SETTINGS[2].3) }] }),
            json!({ "settings": { "keySealed": hex_of(SETTINGS[3].3) }, "history": [] }),
        ];
        for ((file, ..), saved) in SETTINGS.iter().zip(&files) {
            settings.write_json(file, saved).unwrap();
        }
        let id = crate::server_nodes::self_id(&store, OLD).unwrap();

        // The second run is the start after one that was cut.
        for _ in 0..2 {
            take_over(&db, &store, OLD, NEW).unwrap();
            let opens = |purpose: &str, sealed: &[u8]| {
                let failed = ("lost", xpanel_core::ErrorCode::PreconditionFailed);
                assert_eq!(
                    unseal_secret_blob(purpose, sealed, NEW, failed).unwrap(),
                    b"kept",
                    "{purpose}"
                );
            };
            let places = [
                "/tokens/node_a",
                "/credentials/0/sealedToken",
                "/members/0/tokenSealed",
                "/settings/keySealed",
            ];
            for ((file, _, _, purpose), place) in SETTINGS.iter().zip(places) {
                let saved = settings.read_value_if_exists(file).unwrap().unwrap();
                let sealed = saved.pointer(place).unwrap().as_str().unwrap();
                opens(purpose, &hex::decode(sealed).unwrap());
            }
            let saved = settings
                .read_value_if_exists(SETTINGS[1].0)
                .unwrap()
                .unwrap();
            assert_eq!(
                saved["credentials"][1]["sealedToken"], "00",
                "never readable: left"
            );
            let root = find_principal_by_username(&db, "root").unwrap().unwrap();
            opens(TOTP, &root.totp_secret_enc.unwrap());
            assert_eq!(crate::server_nodes::self_id(&store, NEW).unwrap(), id);
        }
    }
}
