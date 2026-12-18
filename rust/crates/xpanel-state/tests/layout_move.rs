//! The one-time move from the old state layout into the scoped tree, on a copy of today's
//! layout: the new files, the retired old paths, the backup, a second run, and the rollback.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use xpanel_state::StateStore;
use xpanel_state::layout_move::{self, wait_for_layout};
use xpanel_state::paths::{self, Preference, Scope, ServerRecord};

const ALICE: &str = "11111111-1111-4111-8111-111111111111";
const BOB: &str = "22222222-2222-4222-8222-222222222222";
const GONE: &str = "99999999-9999-4999-8999-999999999999";
const RESELLER: &str = "33333333-3333-4333-8333-333333333333";
const ROOT_PRINCIPAL: &str = "44444444-4444-4444-8444-444444444444";
const USER_PRINCIPAL: &str = "55555555-5555-4555-8555-555555555555";
const LOST_PRINCIPAL: &str = "66666666-6666-4666-8666-666666666666";
const MEMBER: &str = "77777777-7777-4777-8777-777777777777";

/// The move as the agent runs it, with the control database's one user sign-in.
fn move_state_layout(root: &Path) -> xpanel_core::Result<Option<layout_move::LayoutMoveReport>> {
    let principals = BTreeMap::from([(USER_PRINCIPAL.to_owned(), ALICE.to_owned())]);
    layout_move::move_state_layout(root, &principals)
}

struct Fixture {
    parent: PathBuf,
    root: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let parent =
            std::env::temp_dir().join(format!("xpanel-layout-move-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&parent);
        let root = parent.join("state");
        fs::create_dir_all(&root).unwrap();
        Self { parent, root }
    }

    fn write(&self, rel: &str, value: &Value) {
        let path = self.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
    }

    fn read(&self, rel: &str) -> Value {
        serde_json::from_slice(&fs::read(self.root.join(rel)).unwrap()).unwrap()
    }

    fn exists(&self, rel: &str) -> bool {
        self.root.join(rel).exists()
    }

    /// Today's layout: two accounts, shared mail lists, vacations, runtime registries, the old
    /// database folders and the account settings kept under `extended/`.
    fn old_layout(&self) {
        for (id, user, domain) in [(ALICE, "alice", "alice.test"), (BOB, "bob", "bob.test")] {
            self.write(
                &format!("accounts/{user}/account.json"),
                &json!({ "id": id, "username": user }),
            );
            self.write(
                &format!("accounts/{user}/domains/{domain}.json"),
                &json!({ "name": domain, "accountId": id }),
            );
        }
        self.write(
            "accounts/alice/databases/alice_wp.json",
            &json!({ "name": "alice_wp" }),
        );
        self.write(
            "accounts/alice/db-users/alice_u.json",
            &json!({ "name": "alice_u" }),
        );
        self.write(
            "accounts/alice/postgresql/databases/alice_pg.json",
            &json!({ "name": "alice_pg" }),
        );
        self.write(
            "accounts/alice/postgresql/users/alice_pgu.json",
            &json!({ "name": "alice_pgu" }),
        );
        self.write(
            "extended/mail/forwarders.json",
            &json!([
                { "id": "f1", "accountId": ALICE, "sourceAddress": "sales@alice.test", "destinations": ["x@remote.test"] },
                { "id": "f2", "accountId": BOB, "sourceAddress": "info@bob.test", "destinations": ["y@remote.test"] },
                { "id": "f3", "accountId": GONE, "sourceAddress": "old@gone.test", "destinations": ["z@remote.test"] },
            ]),
        );
        self.write(
            "extended/mail/filters.json",
            &json!([{ "id": "flt", "accountId": ALICE, "scope": "account", "name": "all" }]),
        );
        self.write("extended/mail/marketing.json", &json!({ "campaigns": [] }));
        self.write(
            "extended/webmail/vacation/info%40bob.test.json",
            &json!({ "mailbox": "info@bob.test", "enabled": true }),
        );
        self.write(
            &format!("extended/runtime/{ALICE}.json"),
            &json!({ "apps": [], "pythonEnvs": [] }),
        );
        self.write(
            &format!("extended/runtime/{GONE}.json"),
            &json!({ "apps": [] }),
        );
        for (rel, _) in old_settings() {
            self.write(&rel, &json!({ "old": rel }));
        }
        self.write(&format!("extended/edge/cache/{GONE}.json"), &json!({}));
        self.write(
            "extended/webmail/boxtrapper/info%40bob.test.json",
            &json!({ "mailbox": "info@bob.test", "enabled": true }),
        );
        self.write(
            "extended/webmail/boxtrapper/old%40gone.test.json",
            &json!({ "mailbox": "old@gone.test", "enabled": true }),
        );
        // Server files beside the moved ones.
        self.write(
            "extended/git-webhooks/w1.json",
            &json!({ "accountId": BOB }),
        );
        self.write("extended/accounts/announcements.json", &json!([]));
        self.write("extended/mailx/routing.json", &json!({}));
    }

    fn tree(&self) -> BTreeMap<String, Vec<u8>> {
        tree(&self.root)
    }

    fn siblings(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.parent)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        names
    }
}

/// Every file under `root` with its bytes, the writer lock files and authority aside.
fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .to_string();
            if rel.starts_with('.') || rel == "authority.json" {
                continue;
            }
            if path.is_dir() {
                out.insert(format!("{rel}/"), Vec::new());
                walk(root, &path, out);
            } else {
                out.insert(rel, fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// Each old account setting file with its new path: groups 1 to 4 of the move.
fn old_settings() -> Vec<(String, &'static str)> {
    vec![
        (
            format!("extended/web/extras/{ALICE}.json"),
            "accounts/alice/web/extras.json",
        ),
        (
            format!("extended/apps/{ALICE}.json"),
            "accounts/alice/web/apps.json",
        ),
        (
            format!("extended/apps/{ALICE}/app1.json"),
            "accounts/alice/web/apps/app1.json",
        ),
        (
            format!("extended/web-features/{ALICE}/extras.json"),
            "accounts/alice/web/features/extras.json",
        ),
        (
            format!("extended/edge/cache/{ALICE}.json"),
            "accounts/alice/edge/cache.json",
        ),
        (
            format!("extended/edge/leech/{ALICE}.json"),
            "accounts/alice/edge/leech.json",
        ),
        (
            format!("extended/edge/proxy-projects/{ALICE}.json"),
            "accounts/alice/edge/proxy-projects.json",
        ),
        (
            format!("extended/edge/proxy-rules/{ALICE}.json"),
            "accounts/alice/edge/proxy-rules.json",
        ),
        (
            format!("extended/edge/moved/{ALICE}.json"),
            "accounts/alice/edge/moved.json",
        ),
        (format!("extended/git/{BOB}.json"), "accounts/bob/git.json"),
        (
            format!("extended/accounts/team/{ALICE}.json"),
            "accounts/alice/team.json",
        ),
        (
            format!("extended/accounts/staging/{ALICE}.json"),
            "accounts/alice/staging.json",
        ),
        (
            format!("extended/accounts/announcement-dismissals/{BOB}.json"),
            "accounts/bob/announcement-dismissals.json",
        ),
        (
            format!("extended/mailx/archive/{ALICE}.json"),
            "accounts/alice/mail/archive.json",
        ),
    ]
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.parent);
    }
}

#[test]
fn the_move_builds_the_account_tree_and_retires_every_old_path() {
    let fx = Fixture::new("forward");
    fx.old_layout();
    let before = fx.tree();

    let report = move_state_layout(&fx.root).unwrap().expect("a move ran");

    assert_eq!(
        report.dropped, 4,
        "the forwarder, runtime, cache and BoxTrapper settings of a removed account"
    );
    assert_eq!(
        fx.read("accounts/alice/mail/alice.test/forwarders.json")[0]["id"],
        "f1"
    );
    assert_eq!(
        fx.read("accounts/bob/mail/bob.test/forwarders.json")[0]["id"],
        "f2"
    );
    assert_eq!(fx.read("accounts/alice/mail/filters.json")[0]["id"], "flt");
    assert_eq!(
        fx.read("accounts/bob/mail/bob.test/vacations/info%40bob.test.json")["mailbox"],
        "info@bob.test"
    );
    assert_eq!(
        fx.read("accounts/alice/runtime.json"),
        json!({ "apps": [], "pythonEnvs": [] })
    );
    for (rel, name) in [
        ("accounts/alice/databases/mariadb/alice_wp.json", "alice_wp"),
        (
            "accounts/alice/databases/mariadb/users/alice_u.json",
            "alice_u",
        ),
        (
            "accounts/alice/databases/postgresql/alice_pg.json",
            "alice_pg",
        ),
        (
            "accounts/alice/databases/postgresql/users/alice_pgu.json",
            "alice_pgu",
        ),
    ] {
        assert_eq!(fx.read(rel)["name"], name, "{rel}");
    }
    for (old, new) in old_settings() {
        assert_eq!(fx.read(new), json!({ "old": old }), "{new}");
        assert!(!fx.exists(&old), "{old} is retired");
    }
    assert_eq!(
        fx.read("accounts/bob/mail/bob.test/mailboxes/info%40bob.test/boxtrapper.json")["mailbox"],
        "info@bob.test"
    );
    for old in [
        "extended/mail/forwarders.json",
        "extended/mail/filters.json",
        "extended/webmail/vacation",
        "extended/runtime",
        "accounts/alice/databases/alice_wp.json",
        "accounts/alice/db-users",
        "accounts/alice/postgresql",
        "extended/web/extras",
        "extended/apps",
        "extended/web-features",
        "extended/edge/cache",
        "extended/edge/leech",
        "extended/edge/proxy-projects",
        "extended/edge/proxy-rules",
        "extended/edge/moved",
        "extended/git",
        "extended/accounts/team",
        "extended/accounts/staging",
        "extended/accounts/announcement-dismissals",
        "extended/mailx/archive",
        "extended/webmail/boxtrapper",
        // parents the move emptied
        "extended/edge",
        "extended/web",
        "extended/webmail",
    ] {
        assert!(!fx.exists(old), "{old} is retired");
    }
    // The server files beside them move into the server scope, and `extended` goes.
    assert!(!fx.exists("extended"));
    for (old, new) in [
        ("extended/mail/marketing.json", "server/mail/marketing.json"),
        (
            "extended/git-webhooks/w1.json",
            "server/git-webhooks/w1.json",
        ),
        (
            "extended/accounts/announcements.json",
            "server/accounts/announcements.json",
        ),
        ("extended/mailx/routing.json", "server/mailx/routing.json"),
    ] {
        assert_eq!(fx.read(new), before_json(&before, old), "{old}");
    }

    // The new store reads the moved routing; the removed account's record is not carried.
    let routing = StateStore::from_root(&fx.root)
        .get_mail_routing()
        .unwrap()
        .unwrap();
    assert_eq!(routing.forwarders.len(), 2);
    assert_eq!(routing.filters.len(), 1);
    assert_eq!(routing.vacations.len(), 1);

    // The backup beside the root is the tree as it was.
    assert!(report.backup.starts_with(&fx.parent));
    assert_eq!(tree(&report.backup), before);

    // A second run finds nothing old and changes nothing.
    let after = fx.tree();
    assert!(move_state_layout(&fx.root).unwrap().is_none());
    assert_eq!(fx.tree(), after);
}

#[test]
fn a_failed_move_puts_the_old_tree_back() {
    let fx = Fixture::new("rollback");
    fx.old_layout();
    // The runtime registry's new path is taken by a folder, so its move fails after the
    // database and mail files were already written.
    fs::create_dir_all(fx.root.join("accounts/alice/runtime.json/blocker")).unwrap();
    let before = fx.tree();

    let err = move_state_layout(&fx.root).unwrap_err();

    assert!(err.message.contains("runtime"), "{}", err.message);
    assert_eq!(fx.tree(), before, "the old tree is back, byte for byte");
    assert_eq!(fx.siblings(), ["state"], "no backup or failed copy is left");
}

#[test]
fn a_failed_move_of_any_settings_group_puts_the_old_tree_back() {
    // One new path per group, each taken by a folder so its move fails.
    for (group, taken) in [
        ("web", "accounts/alice/web/extras.json"),
        ("edge and git", "accounts/bob/git.json"),
        ("account", "accounts/alice/team.json"),
        (
            "mailbox",
            "accounts/bob/mail/bob.test/mailboxes/info%40bob.test/boxtrapper.json",
        ),
    ] {
        let fx = Fixture::new(&format!("rollback-{}", group.replace(' ', "-")));
        fx.old_layout();
        fs::create_dir_all(fx.root.join(taken).join("blocker")).unwrap();
        let before = fx.tree();

        assert!(move_state_layout(&fx.root).is_err(), "{group}");

        assert_eq!(
            fx.tree(),
            before,
            "{group}: the old tree is back, byte for byte"
        );
        assert_eq!(fx.siblings(), ["state"], "{group}: no copy is left");
    }
}

#[test]
fn settings_move_into_a_tree_whose_mail_moved_before() {
    let fx = Fixture::new("later");
    for (id, user, domain) in [(ALICE, "alice", "alice.test"), (BOB, "bob", "bob.test")] {
        fx.write(
            &format!("accounts/{user}/account.json"),
            &json!({ "id": id, "username": user }),
        );
        fx.write(
            &format!("accounts/{user}/domains/{domain}.json"),
            &json!({ "name": domain, "accountId": id }),
        );
    }
    let forwarders = json!([{ "id": "f1", "accountId": ALICE, "sourceAddress": "a@alice.test" }]);
    fx.write(
        "accounts/alice/mail/alice.test/forwarders.json",
        &forwarders,
    );
    fx.write(
        &format!("extended/edge/cache/{ALICE}.json"),
        &json!({ "enabled": false }),
    );

    let report = move_state_layout(&fx.root).unwrap().expect("a move ran");

    assert_eq!(report.written, ["accounts/alice/edge/cache.json"]);
    assert_eq!(
        fx.read("accounts/alice/edge/cache.json"),
        json!({ "enabled": false })
    );
    assert_eq!(
        fx.read("accounts/alice/mail/alice.test/forwarders.json"),
        forwarders,
        "the mail moved before is left alone"
    );
    assert!(move_state_layout(&fx.root).unwrap().is_none());
}

#[test]
fn a_tree_with_nothing_old_is_left_alone() {
    let fx = Fixture::new("noop");
    fx.write(
        "accounts/alice/account.json",
        &json!({ "id": ALICE, "username": "alice" }),
    );
    assert!(move_state_layout(&fx.root).unwrap().is_none());
    assert_eq!(fx.siblings(), ["state"]);
}

#[test]
fn a_reader_waits_for_the_move_and_the_backup_holds_no_lock() {
    let fx = Fixture::new("wait");
    fx.old_layout();
    let short = std::time::Duration::from_millis(600);
    assert!(
        wait_for_layout(&fx.root, short).is_err(),
        "old paths are still there"
    );

    let report = move_state_layout(&fx.root).unwrap().expect("a move ran");
    wait_for_layout(&fx.root, short).unwrap();
    assert!(!report.backup.join(".lock").exists());
    assert!(
        !fx.root.join(".lock").exists(),
        "the move released its lease"
    );
}

fn before_json(tree: &BTreeMap<String, Vec<u8>>, rel: &str) -> Value {
    serde_json::from_slice(&tree[rel]).unwrap()
}

impl Fixture {
    /// Today's server, reseller and sign-in records: type-first folders at the root and
    /// everything else under `extended/`.
    fn old_scoped_layout(&self) {
        self.old_layout();
        self.write(
            "server.json",
            &json!({ "settings": { "hostname": "panel.test" } }),
        );
        self.write("firewall.json", &json!({ "rules": [] }));
        self.write("ip-pool.json", &json!([]));
        self.write("ip-ranges.json", &json!([]));
        self.write("mail-ips.json", &json!({ "mode": "server-default" }));
        self.write("uid-allocator.json", &json!({ "nextUid": 20002 }));
        self.write("acl-lists/standard.json", &json!({ "name": "standard" }));
        self.write(
            &format!("resellers/{RESELLER}.json"),
            &json!({ "id": RESELLER, "username": "res1" }),
        );
        self.write(
            "plans/p-root.json",
            &json!({ "id": "p-root", "ownerId": null }),
        );
        self.write(
            "plans/p-res.json",
            &json!({ "id": "p-res", "ownerId": RESELLER }),
        );
        self.write(
            "plans/p-gone.json",
            &json!({ "id": "p-gone", "ownerId": GONE }),
        );
        self.write(
            "feature-lists/f-root.json",
            &json!({ "id": "f-root", "ownerId": null }),
        );
        self.write(
            "feature-lists/f-res.json",
            &json!({ "id": "f-res", "ownerId": RESELLER }),
        );
        self.write(
            "zones/alice.test.json",
            &json!({ "name": "alice.test", "accountId": ALICE }),
        );
        self.write(
            "zones/panel.test.json",
            &json!({ "name": "panel.test", "accountId": null }),
        );
        self.write(
            "certificates/c-bob.json",
            &json!({ "id": "c-bob", "accountId": BOB }),
        );
        self.write(
            "certificates/c-srv.json",
            &json!({ "id": "c-srv", "accountId": null }),
        );
        self.write(
            "private/account-provisioning/alice.json",
            &json!({ "written": "by a removed service" }),
        );
        self.write("extended/setup-wizard.json", &json!({ "step": 3 }));
        self.write("extended/ui-preferences/xwhm/principal/x.json", &json!({}));
        self.write("extended/server/ddns.json", &json!({ "records": [] }));
        self.write("extended/plans/enhancements.json", &json!({ "items": [] }));
        self.write(
            "extended/backups/schedule.json",
            &json!({ "enabled": false }),
        );
        self.write("extended/server/.ddns.json.tmp", &json!({}));
        // Sign-in preferences: root, a reseller, an account user, one whose account the
        // control database does not know, a team member and a mailbox.
        self.write(
            &format!("extended/preferences/{ROOT_PRINCIPAL}.json"),
            &json!({ "theme": "dark" }),
        );
        self.write(
            &format!("extended/preferences/{RESELLER}.json"),
            &json!({ "theme": "light" }),
        );
        self.write(
            &format!("extended/admin/favorites/{ROOT_PRINCIPAL}.json"),
            &json!({ "items": ["a"] }),
        );
        self.write(
            &format!("extended/admin/notifications/{RESELLER}.json"),
            &json!({ "readIds": ["n1"] }),
        );
        self.write(
            &format!("extended/panel/preferences/ui/root-{ROOT_PRINCIPAL}.json"),
            &json!({ "uiTheme": "default" }),
        );
        self.write(
            &format!("extended/panel/preferences/personal/reseller-{RESELLER}.json"),
            &json!({ "language": "ar" }),
        );
        self.write(
            &format!("extended/panel/preferences/ui/user-{USER_PRINCIPAL}.json"),
            &json!({ "uiTheme": "user" }),
        );
        self.write(
            &format!("extended/panel/preferences/ui/user-{LOST_PRINCIPAL}.json"),
            &json!({ "uiTheme": "lost" }),
        );
        self.write(
            &format!("extended/panel/preferences/personal/team-{MEMBER}.json"),
            &json!({ "language": "en" }),
        );
        // Alice's team file moves in the same run.
        self.write(
            &format!("extended/accounts/team/{ALICE}.json"),
            &json!({ "version": 1, "members": [{ "id": MEMBER, "username": "helper" }] }),
        );
        self.write(
            "accounts/bob/users/u1.json",
            &json!({ "id": "u1", "login": "Info@bob.test" }),
        );
        let hash = sha256_hex("info@bob.test");
        self.write(
            &format!("extended/panel/preferences/personal/mailbox-{hash}.json"),
            &json!({ "language": "ar" }),
        );
    }
}

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(text.as_bytes()))
}

#[test]
fn the_move_puts_every_record_in_the_scope_of_its_owner() {
    let fx = Fixture::new("scopes");
    fx.old_scoped_layout();
    let before = fx.tree();

    let report = move_state_layout(&fx.root).unwrap().expect("a move ran");

    // Server records and ACL lists.
    for (old, record) in [
        ("server.json", ServerRecord::Settings),
        ("firewall.json", ServerRecord::Firewall),
        ("ip-pool.json", ServerRecord::IpPool),
        ("ip-ranges.json", ServerRecord::Ipv6Ranges),
        ("mail-ips.json", ServerRecord::MailIps),
    ] {
        assert_eq!(
            fx.read(&paths::server_record(record)),
            before_json(&before, old)
        );
        assert!(!fx.exists(old), "{old} is retired");
    }
    assert_eq!(
        fx.read(paths::UID_ALLOCATOR_FILE)["nextUid"],
        20002,
        "stays at the root"
    );
    assert_eq!(fx.read(&paths::acl_list("standard"))["name"], "standard");
    // Resellers by username, each catalog in the folder of its owner.
    assert_eq!(fx.read(&paths::reseller_file("res1"))["id"], RESELLER);
    assert_eq!(
        fx.read(&paths::plan(Scope::Server, "p-root"))["id"],
        "p-root"
    );
    assert_eq!(
        fx.read(&paths::plan(Scope::Reseller("res1"), "p-res"))["id"],
        "p-res"
    );
    assert_eq!(
        fx.read(&paths::feature_list(Scope::Server, "f-root"))["id"],
        "f-root"
    );
    assert_eq!(
        fx.read(&paths::feature_list(Scope::Reseller("res1"), "f-res"))["id"],
        "f-res"
    );
    // Zones and certificates in the folder of their account, the server's when none.
    assert_eq!(
        fx.read(&paths::zone(Scope::Account("alice"), "alice.test"))["name"],
        "alice.test"
    );
    assert_eq!(
        fx.read(&paths::zone(Scope::Server, "panel.test"))["name"],
        "panel.test"
    );
    assert_eq!(
        fx.read(&paths::certificate(Scope::Account("bob"), "c-bob"))["id"],
        "c-bob"
    );
    assert_eq!(
        fx.read(&paths::certificate(Scope::Server, "c-srv"))["id"],
        "c-srv"
    );
    // Preferences of every sign-in kind.
    for (rel, old) in [
        (
            paths::preference(Scope::Server, Preference::Admin, ROOT_PRINCIPAL),
            format!("extended/preferences/{ROOT_PRINCIPAL}.json"),
        ),
        (
            paths::preference(Scope::Reseller("res1"), Preference::Admin, RESELLER),
            format!("extended/preferences/{RESELLER}.json"),
        ),
        (
            paths::preference(Scope::Server, Preference::Favorites, ROOT_PRINCIPAL),
            format!("extended/admin/favorites/{ROOT_PRINCIPAL}.json"),
        ),
        (
            paths::preference(Scope::Reseller("res1"), Preference::Notifications, RESELLER),
            format!("extended/admin/notifications/{RESELLER}.json"),
        ),
        (
            paths::preference(Scope::Server, Preference::Ui, ROOT_PRINCIPAL),
            format!("extended/panel/preferences/ui/root-{ROOT_PRINCIPAL}.json"),
        ),
        (
            paths::preference(Scope::Reseller("res1"), Preference::Personal, RESELLER),
            format!("extended/panel/preferences/personal/reseller-{RESELLER}.json"),
        ),
        (
            paths::preference(Scope::Account("alice"), Preference::Ui, USER_PRINCIPAL),
            format!("extended/panel/preferences/ui/user-{USER_PRINCIPAL}.json"),
        ),
        (
            paths::preference(Scope::Account("alice"), Preference::Personal, MEMBER),
            format!("extended/panel/preferences/personal/team-{MEMBER}.json"),
        ),
        (
            paths::mailbox_preference("bob", "bob.test", "info@bob.test", Preference::Personal),
            format!(
                "extended/panel/preferences/personal/mailbox-{}.json",
                sha256_hex("info@bob.test")
            ),
        ),
    ] {
        assert_eq!(fx.read(&rel), before_json(&before, &old), "{rel}");
    }
    // Other server settings, flattened out of `extended/server/`.
    assert_eq!(
        fx.read(&paths::server_file("ddns.json")),
        json!({ "records": [] })
    );
    assert_eq!(
        fx.read(&paths::server_file("enhancements.json")),
        json!({ "items": [] })
    );
    assert_eq!(
        fx.read(&paths::server_file("backups/schedule.json")),
        json!({ "enabled": false })
    );
    // Retired, in the backup only: old folders, the setup wizard, temporary files, the
    // removed services' files and records whose owner is gone.
    for old in [
        "extended",
        "private",
        "plans",
        "feature-lists",
        "zones",
        "certificates",
        "acl-lists",
        &format!("resellers/{RESELLER}.json"),
    ] {
        assert!(!fx.exists(old), "{old} is retired");
    }
    assert!(!fx.exists(&paths::server_file("setup-wizard.json")));
    assert!(!fx.exists(&paths::server_file(".ddns.json.tmp")));
    assert!(!fx.exists("server/ui-preferences"));
    assert_eq!(
        report.dropped, 6,
        "four records of the removed account, the plan of a removed reseller and the \
         preferences of a sign-in the control database does not know"
    );
    assert_eq!(tree(&report.backup), before);

    // A second run finds nothing old and changes nothing.
    let after = fx.tree();
    assert!(move_state_layout(&fx.root).unwrap().is_none());
    assert_eq!(fx.tree(), after);
}

#[test]
fn a_failed_scoped_move_puts_the_old_tree_back() {
    // A file where the reseller's plans folder goes, so creating it fails after other files
    // were already moved.
    let fx = Fixture::new("rollback-scopes");
    fx.old_scoped_layout();
    fx.write("resellers/res1/plans", &json!({}));
    let before = fx.tree();

    assert!(move_state_layout(&fx.root).is_err());

    assert_eq!(fx.tree(), before, "the old tree is back, byte for byte");
    assert_eq!(fx.siblings(), ["state"], "no backup or failed copy is left");
}

#[test]
fn two_old_files_for_one_new_path_stop_the_move() {
    let fx = Fixture::new("collision");
    fx.old_scoped_layout();
    fx.write(
        "extended/server/backups/schedule.json",
        &json!({ "enabled": true }),
    );
    let before = fx.tree();

    let err = move_state_layout(&fx.root).unwrap_err();

    assert!(err.message.contains("already taken"), "{}", err.message);
    assert_eq!(fx.tree(), before);
}
