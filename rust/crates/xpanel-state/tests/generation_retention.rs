//! Which stored generations stay, and what goes with the others.

use std::collections::BTreeSet;
use std::fs;
use std::ops::RangeInclusive;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use xpanel_state::generation::KEPT_GENERATIONS;
use xpanel_state::types::GenerationIdentity;
use xpanel_state::{
    GenerationStatus, StateStore, kept_generations, paths, remove_old_generation_files,
    removed_accounts,
};

static SEQ: AtomicUsize = AtomicUsize::new(1);

/// A state root with stored generations, each with its snapshot, manifest, journal and staged
/// files.
struct Root(PathBuf);

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Root {
    fn new(ids: RangeInclusive<u64>, accounts: impl Fn(u64) -> Vec<&'static str>) -> Self {
        let root = std::env::temp_dir().join(format!(
            "xpanel-generation-retention-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        for dir in ["", "manifests", "journal", "staging"] {
            fs::create_dir_all(root.join("generations").join(dir)).unwrap();
        }
        let root = Self(root);
        for id in ids {
            let held: Vec<_> = accounts(id)
                .into_iter()
                .map(|a| json!({ "id": a, "username": a, "passwordHash": "x" }))
                .collect();
            root.write(
                &format!("{id}.json"),
                &json!({ "accounts": held }).to_string(),
            );
            root.write(&format!("manifests/gen-{id}.json"), "{}");
            root.write(&format!("journal/gen-{id}.json"), "{}");
            root.write(&format!("staging/gen-{id}/file"), "");
        }
        root
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.0.join("generations").join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn mark_removed(&self, accounts: &[&str]) {
        fs::write(
            self.0.join(paths::REMOVED_ACCOUNTS_FILE),
            json!(accounts).to_string(),
        )
        .unwrap();
    }

    /// Applies the rule and answers the ids left on the disk, after checking that each one
    /// left is whole.
    fn retain(&self, listed: &[GenerationIdentity]) -> Vec<u64> {
        let kept = kept_generations(&self.0, listed).unwrap().unwrap();
        remove_old_generation_files(&self.0, &kept).unwrap();
        let left = |dir: &str| -> BTreeSet<u64> {
            fs::read_dir(self.0.join("generations").join(dir))
                .unwrap()
                .filter_map(|e| {
                    let name = e.unwrap().file_name().into_string().unwrap();
                    let id = name.strip_prefix("gen-").unwrap_or(&name);
                    id.strip_suffix(".json").unwrap_or(id).parse().ok()
                })
                .collect()
        };
        let ids = left("");
        for dir in ["manifests", "journal", "staging"] {
            assert_eq!(left(dir), ids, "{dir}");
        }
        ids.into_iter().collect()
    }
}

/// `ids` as the control database lists them: superseded but for `active` and the failed ones.
fn listed(
    ids: RangeInclusive<u64>,
    active: u64,
    failed: impl Fn(u64) -> bool,
) -> Vec<GenerationIdentity> {
    ids.map(|id| GenerationIdentity {
        id,
        status: match id {
            _ if id == active => GenerationStatus::Active,
            _ if failed(id) => GenerationStatus::RolledBack,
            _ => GenerationStatus::Superseded,
        },
        checksum: "a".repeat(64),
    })
    .collect()
}

#[test]
fn the_newest_that_went_live_stay_with_the_failed_ones_among_them() {
    // Every tenth failed; 448 is live. The fiftieth that went live, counted from it, is 394.
    let root = Root::new(1..=448, |_| vec![]);
    let left = root.retain(&listed(1..=448, 448, |id| id % 10 == 0));
    assert_eq!(left, (394..=448).collect::<Vec<_>>());
    let went_live = left.iter().filter(|id| *id % 10 != 0).count();
    assert_eq!(went_live, KEPT_GENERATIONS);
    // Fewer than that all stay.
    let few = Root::new(1..=9, |_| vec![]);
    assert_eq!(few.retain(&listed(1..=9, 9, |_| false)).len(), 9);
}

#[test]
fn failed_attempts_never_push_out_what_can_be_rolled_back_to() {
    // Ten went live, then 190 attempts failed.
    let root = Root::new(1..=200, |_| vec![]);
    let left = root.retain(&listed(1..=200, 10, |id| id > 10));
    assert_eq!(left, (1..=10).chain(151..=200).collect::<Vec<_>>());
}

#[test]
fn the_live_one_and_what_an_open_reconciliation_names_always_stay() {
    let root = Root::new(1..=200, |_| vec!["alice"]);
    root.write(
        "journal/active-journal.json",
        &json!({ "generationId": 4, "previousActiveGenerationId": 3, "phase": "needs_attention" })
            .to_string(),
    );
    // Alice was deleted for good, but the live snapshot cannot say whether it still holds her.
    root.mark_removed(&["alice"]);
    root.write("200.json", "not json");
    let left = root.retain(&listed(1..=200, 200, |_| false));
    assert_eq!(
        left,
        [3, 4].into_iter().chain(151..=200).collect::<Vec<_>>()
    );
    // Before a generation is live there is no rule to apply.
    let mut none = listed(1..=200, 0, |_| true);
    assert_eq!(kept_generations(&root.0, &none).unwrap(), None);
    none.clear();
    assert_eq!(kept_generations(&root.0, &none).unwrap(), None);
    // An open journal that cannot be read keeps everything rather than guess.
    root.write("journal/active-journal.json", "{");
    assert!(kept_generations(&root.0, &listed(1..=200, 200, |_| false)).is_err());
}

#[test]
fn an_account_deleted_for_good_takes_the_generations_that_hold_it() {
    // Alice was created in 4 and deleted after 7.
    let root = Root::new(1..=9, |id| match id {
        4..=7 => vec!["carol", "alice"],
        _ => vec!["carol"],
    });
    root.mark_removed(&["alice"]);
    // The live generation still holds her: nothing goes, and she stays on record.
    let kept = kept_generations(&root.0, &listed(1..=7, 7, |_| false))
        .unwrap()
        .unwrap();
    assert_eq!(kept.ids.len(), 7);
    assert!(kept.settled_accounts.is_empty());

    let list = listed(1..=9, 9, |id| id == 8);
    let kept = kept_generations(&root.0, &list).unwrap().unwrap();
    assert_eq!(kept.settled_accounts, BTreeSet::from(["alice".to_owned()]));
    assert_eq!(root.retain(&list), [1, 2, 3, 8, 9]);
    // A snapshot nothing can read may hold her, and restores nothing.
    root.write("2.json", "{");
    assert_eq!(root.retain(&list), [1, 3, 8, 9]);

    StateStore::from_root(&root.0)
        .forget_removed_accounts(&kept.settled_accounts)
        .unwrap();
    assert!(removed_accounts(&root.0).unwrap().is_empty());
}

#[test]
fn an_account_only_a_rollback_took_out_costs_no_generation() {
    // 6 is a rollback to 1, from before bob: going forward to 5 again brings him back.
    let root = Root::new(1..=7, |id| {
        if (2..=5).contains(&id) {
            vec!["bob"]
        } else {
            vec![]
        }
    });
    assert_eq!(root.retain(&listed(1..=7, 7, |_| false)).len(), 7);
}

#[test]
fn what_a_crash_left_goes_the_next_time_and_the_newest_never_does() {
    let root = Root::new(1..=5, |_| vec![]);
    // 1 and 2 left the list, and the crash came after the snapshot of 1.
    fs::remove_file(root.0.join("generations/1.json")).unwrap();
    // Other files of the folder are not generations.
    root.write("applied.json", "{}");
    let list = listed(3..=5, 4, |id| id == 5);
    assert_eq!(root.retain(&list), [3, 4, 5]);
    assert!(root.0.join("generations/applied.json").is_file());
    // Listed without its snapshot, 3 restores nothing; the newest stays whatever it lacks.
    for id in [3, 5] {
        fs::remove_file(root.0.join(format!("generations/{id}.json"))).unwrap();
    }
    let kept = kept_generations(&root.0, &list).unwrap().unwrap();
    assert!(kept.is_old(3) && !kept.is_old(4) && !kept.is_old(5) && !kept.is_old(6));
}

#[test]
fn a_file_that_cannot_be_removed_is_reported_and_the_others_go() {
    if nix::unistd::geteuid().is_root() {
        return xpanel_core::testing::skip("root may write and read everywhere");
    }
    let root = Root::new(1..=60, |_| vec![]);
    let manifests = root.0.join("generations/manifests");
    fs::set_permissions(&manifests, fs::Permissions::from_mode(0o500)).unwrap();
    let kept = kept_generations(&root.0, &listed(1..=60, 60, |_| false))
        .unwrap()
        .unwrap();
    let err = remove_old_generation_files(&root.0, &kept).unwrap_err();
    fs::set_permissions(&manifests, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(err.message.contains("manifests/gen-"), "{}", err.message);
    assert!(!root.0.join("generations/1.json").exists());
    assert!(!root.0.join("generations/journal/gen-1.json").exists());
    assert!(manifests.join("gen-1.json").exists());
    assert_eq!(remove_old_generation_files(&root.0, &kept).unwrap(), 10);
    assert!(!manifests.join("gen-1.json").exists());
}
