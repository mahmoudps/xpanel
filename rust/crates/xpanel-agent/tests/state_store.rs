use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use xpanel_agent::state_store::FileDesiredStateStore;
use xpanel_core::ErrorCode;
use xpanel_state::paths::{self, Scope, ServerRecord};
use xpanel_state::{DesiredStateStore, MutationOptions};

struct TempStateDir {
    path: PathBuf,
}

impl TempStateDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp state dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempStateDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn write_json(root: &Path, rel: &str, value: &Value) {
    let target = root.join(rel);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    let body = serde_json::to_string_pretty(value).expect("serialize json");
    fs::write(target, format!("{body}\n")).expect("write json file");
}

fn read_json(root: &Path, rel: &str) -> Value {
    let raw = fs::read_to_string(root.join(rel)).expect("read json file");
    serde_json::from_str(&raw).expect("parse json file")
}

fn seed_canonical_tree(root: &Path) {
    let fl_id = "11111111-1111-4111-8111-111111111111";
    let plan_id = "22222222-2222-4222-8222-222222222222";
    let reseller_id = "33333333-3333-4333-8333-333333333333";
    let account_id = "44444444-4444-4444-8444-444444444444";
    let domain_id = "55555555-5555-4555-8555-555555555555";
    let svc_user_id = "66666666-6666-4666-8666-666666666666";
    let db_id = "77777777-7777-4777-8777-777777777777";
    let db_user_id = "88888888-8888-4888-8888-888888888888";
    let pg_db_id = "99999999-9999-4999-8999-999999999999";
    let pg_user_id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let zone_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    let cert_acc_id = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
    let cert_srv_id = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
    let cron_id = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee";

    write_json(
        root,
        "authority.json",
        &json!({
            "revision": 42,
            "fencingToken": 9,
            "updatedAt": "2026-12-14T12:00:00.000Z",
            "references": { "GEN": 3 }
        }),
    );

    write_json(
        root,
        &paths::server_record(ServerRecord::Settings),
        &json!({
            "settings": {
                "hostname": "panel.example.net",
                "nameservers": ["ns1.example.net", "ns2.example.net"],
                "adminEmail": "hostmaster@example.net",
                "engine": "apache",
                "apacheMpm": "itk",
                "panelPort": 2087,
                "sshPort": 22,
                "backendPort": 8080,
                "backendTlsPort": 8443,
                "nginx": {
                    "workerProcesses": 4,
                    "workerConnections": 4096,
                    "workerRlimitNofile": 16384,
                    "multiAccept": true,
                    "keepaliveTimeoutSec": 30
                },
                "apache": {
                    "startServers": 4,
                    "minSpareServers": 2,
                    "maxSpareServers": 8,
                    "maxRequestWorkers": 64,
                    "maxConnectionsPerChild": 1000,
                    "serverLimit": 64
                }
            },
            "setupCompletedAt": "2026-12-01T00:00:00.000Z",
            "updatedAt": "2026-12-14T12:00:00.000Z"
        }),
    );

    write_json(
        root,
        &paths::server_record(ServerRecord::Firewall),
        &json!({
            "rules": [],
            "prefixLists": [],
            "enabled": false,
            "blockPing": false
        }),
    );

    write_json(
        root,
        &paths::server_record(ServerRecord::IpPool),
        &json!([
            {
                "id": "198f5be4-24f6-4027-81cf-40672f3e667c",
                "address": "192.0.2.10",
                "version": 4,
                "prefixLength": 24,
                "interfaceName": "eth0",
                "role": "shared",
                "ownerKind": "root",
                "ownerId": null,
                "ptrHostname": "panel.example.net",
                "isPrimary": true,
                "notes": ""
            }
        ]),
    );

    write_json(
        root,
        &paths::feature_list(Scope::Server, fl_id),
        &json!({
            "id": fl_id,
            "name": "Standard",
            "ownerId": null,
            "disabled": []
        }),
    );

    write_json(
        root,
        &paths::plan(Scope::Server, plan_id),
        &json!({
            "id": plan_id,
            "name": "Starter",
            "ownerId": null,
            "featureListId": fl_id,
            "resources": {
                "diskMb": 10240,
                "bandwidthMbMonth": 102400,
                "ioReadBps": 50000000,
                "ioWriteBps": 50000000,
                "ioReadIops": 2000,
                "ioWriteIops": 2000,
                "memoryMb": 1024,
                "maxProcesses": 64,
                "cpuPercent": 200
            },
            "caps": {
                "addonDomains": 5,
                "aliasDomains": 5,
                "subdomains": 10,
                "mailboxes": 10,
                "forwarders": 20,
                "mailingLists": 2,
                "ftpAccounts": 5,
                "databases": 10,
                "phpWorkers": 4
            },
            "dedicatedIp": false,
            "enforceBandwidth": true,
            "shell": "jailed",
            "defaultMailboxQuotaMb": 512
        }),
    );

    write_json(
        root,
        &paths::reseller_file("res1"),
        &json!({
            "id": reseller_id,
            "username": "res1",
            "acl": ["create-account"],
            "maxAccounts": 20,
            "totalDiskMb": 50000,
            "totalBandwidthMb": 500000,
            "oversell": { "disk": false, "bandwidth": false },
            "nameservers": ["ns1.example.net", "ns2.example.net"],
            "delegatedIps": ["192.0.2.10"]
        }),
    );

    write_json(
        root,
        &paths::certificate(Scope::Account("xpa1"), cert_acc_id),
        &json!({
            "id": cert_acc_id,
            "accountId": account_id,
            "names": ["xpanel-a1.example.net"],
            "source": "acme",
            "challenge": "http-01",
            "notBefore": "2026-12-01T00:00:00.000Z",
            "notAfter": "2027-03-01T00:00:00.000Z",
            "autoRenew": true,
            "certPath": format!("/etc/xpanel/ssl/{cert_acc_id}/fullchain.pem"),
            "keyPath": format!("/etc/xpanel/ssl/{cert_acc_id}/privkey.pem"),
            "chainPath": null,
            "fingerprintSha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "lastError": null,
            "renewedAt": null
        }),
    );

    write_json(
        root,
        &paths::certificate(Scope::Server, cert_srv_id),
        &json!({
            "id": cert_srv_id,
            "accountId": null,
            "names": ["panel.example.net"],
            "source": "self-signed",
            "challenge": null,
            "notBefore": "2026-12-01T00:00:00.000Z",
            "notAfter": "2027-12-01T00:00:00.000Z",
            "autoRenew": false,
            "certPath": format!("/etc/xpanel/ssl/{cert_srv_id}/fullchain.pem"),
            "keyPath": format!("/etc/xpanel/ssl/{cert_srv_id}/privkey.pem"),
            "chainPath": null,
            "fingerprintSha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "lastError": null,
            "renewedAt": null
        }),
    );

    write_json(
        root,
        &paths::zone(Scope::Account("xpa1"), "xpanel-a1.example.net"),
        &json!({
            "id": zone_id,
            "accountId": account_id,
            "name": "xpanel-a1.example.net",
            "serial": 2026121401,
            "records": [
                {
                    "id": "12121212-1212-4121-8121-121212121212",
                    "zone": "xpanel-a1.example.net",
                    "name": "@",
                    "type": "A",
                    "ttl": 3600,
                    "content": "192.0.2.10",
                    "priority": null
                }
            ]
        }),
    );

    write_json(
        root,
        "accounts/xpa1/account.json",
        &json!({
            "id": account_id,
            "username": "xpa1",
            "uid": 20000,
            "gid": 20000,
            "home": "/home/xpa1",
            "primaryDomain": "xpanel-a1.example.net",
            "planId": plan_id,
            "ownerId": null,
            "status": "active",
            "suspendReason": null,
            "suspendedAt": null,
            "contactEmail": "xpa1@example.net",
            "ipv4": "192.0.2.10",
            "shell": "jailed",
            "createdAt": "2026-12-01T00:00:00.000Z",
            "limits": {
                "resources": {
                    "memoryMb": 2048
                }
            }
        }),
    );

    write_json(
        root,
        "accounts/xpa1/domains/xpanel-a1.example.net.json",
        &json!({
            "id": domain_id,
            "accountId": account_id,
            "name": "xpanel-a1.example.net",
            "kind": "primary",
            "parentId": null,
            "docRoot": "/home/xpa1/public_html",
            "siteType": "php",
            "upstream": null,
            "redirect": null,
            "php": {
                "version": "8.3",
                "handler": "fpm",
                "fpm": {
                    "mode": "ondemand",
                    "maxChildren": 4,
                    "startServers": 2,
                    "minSpareServers": 1,
                    "maxSpareServers": 3,
                    "maxRequests": 500,
                    "processIdleTimeoutSec": 10
                },
                "ini": {}
            },
            "wildcard": false,
            "certificateId": cert_acc_id,
            "suspended": false,
            "expiresAt": null,
            "pathQuotaMb": "unlimited"
        }),
    );

    write_json(
        root,
        &format!("accounts/xpa1/users/{svc_user_id}.json"),
        &json!({
            "id": svc_user_id,
            "accountId": account_id,
            "domainId": domain_id,
            "localPart": "info",
            "login": "info@xpanel-a1.example.net",
            "passwordHash": "{ARGON2ID}$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2hoYXNoaGFzaGhhc2g",
            "services": { "email": true, "ftp": false, "webdisk": false },
            "mailboxQuotaMb": 512,
            "ftpDir": "public_html"
        }),
    );

    write_json(
        root,
        "accounts/xpa1/databases/mariadb/xpa1_app.json",
        &json!({
            "id": db_id,
            "accountId": account_id,
            "engine": "mariadb",
            "name": "xpa1_app",
            "trashedAt": null
        }),
    );

    write_json(
        root,
        "accounts/xpa1/databases/mariadb/users/xpa1_usr.json",
        &json!({
            "id": db_user_id,
            "accountId": account_id,
            "name": "xpa1_usr",
            "authPlugin": "mysql_native_password",
            "authString": "*AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "grants": [{ "databaseId": db_id, "privileges": ["SELECT", "INSERT"] }]
        }),
    );

    write_json(
        root,
        "accounts/xpa1/databases/postgresql/xpa1_pg.json",
        &json!({
            "id": pg_db_id,
            "accountId": account_id,
            "engine": "postgresql",
            "name": "xpa1_pg",
            "owner": "xpa1_pguser",
            "trashedAt": null
        }),
    );

    write_json(
        root,
        "accounts/xpa1/databases/postgresql/users/xpa1_pguser.json",
        &json!({
            "id": pg_user_id,
            "accountId": account_id,
            "name": "xpa1_pguser",
            "authPlugin": "scram-sha-256",
            "authString": "SCRAM-SHA-256$4096:c2FsdHNhbHRzYWx0c2FsdA==$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB="
        }),
    );

    write_json(
        root,
        "accounts/xpa1/cron.json",
        &json!([
            {
                "id": cron_id,
                "accountId": account_id,
                "schedule": "0 * * * *",
                "command": "/usr/bin/php /home/xpa1/artisan schedule:run",
                "comment": "hourly",
                "enabled": true
            }
        ]),
    );

    write_json(
        root,
        "accounts/xpa1/mail/forwarders.json",
        &json!([
            {
                "id": "f1111111-1111-4111-8111-111111111111",
                "accountId": account_id,
                "source": "sales@xpanel-a1.example.net",
                "destinations": ["info@xpanel-a1.example.net"]
            }
        ]),
    );
    write_json(
        root,
        "accounts/xpa1/mail/xpanel-a1.example.net/vacations/info%40xpanel-a1.example.net.json",
        &json!({
            "mailbox": "info@xpanel-a1.example.net",
            "subject": "OOO",
            "body": "Back soon"
        }),
    );

    // Hidden and non-json entries should be ignored by directory scanners.
    let plans = root.join(paths::plans_dir(Scope::Server));
    write_json(&plans, ".ignored.json", &json!({ "broken": true }));
    fs::write(plans.join("README.txt"), "ignore\n").expect("write non-json");
}

#[test]
fn reads_canonical_packages_state_directory_tree() {
    let dir = TempStateDir::new("xpanel-state-read");
    seed_canonical_tree(dir.path());
    let store = FileDesiredStateStore::new(dir.path());

    let snap = store.read_snapshot().expect("read canonical snapshot");
    assert_eq!(snap.revision, 42);
    assert!(!snap.checksum.is_empty());
    assert_eq!(snap.accounts.len(), 1);
    assert_eq!(snap.accounts[0].account.username, "xpa1");
    assert_eq!(
        snap.accounts[0].account.primary_domain,
        "xpanel-a1.example.net"
    );
    assert_eq!(snap.plans.len(), 1);
    assert!(snap.plans[0].enforce_bandwidth);
    assert_eq!(snap.resellers.len(), 1);
    assert_eq!(snap.feature_lists.len(), 1);
    assert_eq!(snap.domains.len(), 1);
    assert_eq!(snap.domains[0].name, "xpanel-a1.example.net");
    assert_eq!(snap.service_users.len(), 1);
    assert_eq!(snap.service_users[0].login, "info@xpanel-a1.example.net");
    assert_eq!(
        snap.service_users[0].mail_quota_mb,
        Some(xpanel_core::Limit::Bounded(512))
    );
    assert_eq!(snap.databases.len(), 2);
    assert_eq!(snap.database_users.len(), 2);
    assert_eq!(snap.zones.len(), 1);
    assert_eq!(snap.zones[0].name, "xpanel-a1.example.net");
    assert_eq!(snap.certificates.len(), 2);
    assert!(snap.certificates.iter().any(|c| c.account_id.is_none()));
    assert_eq!(snap.cron_jobs.len(), 1);
    assert_eq!(snap.ip_pool.len(), 1);
    assert_eq!(snap.ip_pool[0].address, "192.0.2.10");
    assert!(snap.server.is_some());
    assert!(snap.firewall.is_some());

    let routing = snap.mail_routing.expect("mail routing loaded");
    assert_eq!(routing["forwarders"].as_array().unwrap().len(), 1);
    assert_eq!(routing["vacations"].as_array().unwrap().len(), 1);

    // Direct getters and listers
    let acc_by_user = store
        .get_account_by_username("xpa1")
        .expect("get by username")
        .expect("xpa1 exists");
    assert_eq!(
        acc_by_user.account.id,
        "44444444-4444-4444-8444-444444444444"
    );
    assert!(store.get_account_by_username("../etc").unwrap().is_none());
    assert_eq!(store.list_accounts().unwrap().len(), 1);
    assert!(store.read_account("xpa1").unwrap().is_some());
    assert!(
        store
            .get_plan("22222222-2222-4222-8222-222222222222")
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .get_reseller("33333333-3333-4333-8333-333333333333")
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .get_feature_list("11111111-1111-4111-8111-111111111111")
            .unwrap()
            .is_some()
    );
    assert_eq!(
        store
            .list_domains(Some("44444444-4444-4444-8444-444444444444"))
            .unwrap()
            .len(),
        1
    );
    assert!(
        store
            .get_domain("55555555-5555-4555-8555-555555555555")
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .get_service_user_by_login("INFO@XPANEL-A1.EXAMPLE.NET")
            .unwrap()
            .is_some()
    );
    assert_eq!(
        store
            .list_service_users("44444444-4444-4444-8444-444444444444")
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .list_databases("44444444-4444-4444-8444-444444444444")
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        store
            .list_dns_zones(Some("44444444-4444-4444-8444-444444444444"))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store.get_server_settings().unwrap().unwrap().hostname,
        "panel.example.net"
    );
}

#[test]
fn set_bandwidth_limits_updates_per_account_json_and_preserves_fields() {
    let dir = TempStateDir::new("xpanel-state-bw");
    seed_canonical_tree(dir.path());
    let store = FileDesiredStateStore::new(dir.path());
    let account_id = "44444444-4444-4444-8444-444444444444".to_string();

    let err = store
        .set_bandwidth_limits(
            &[(account_id.clone(), Some("2026-12".to_string()))],
            Some(99),
        )
        .expect_err("stale revision must conflict");
    assert_eq!(err.code, ErrorCode::Conflict);

    store
        .set_bandwidth_limits(
            &[(account_id.clone(), Some("2026-12".to_string()))],
            Some(42),
        )
        .expect("set bandwidth limit");
    assert_eq!(store.get_revision().unwrap(), 43);
    assert!(!dir.path().join("accounts.json").exists());

    let raw_acc = read_json(dir.path(), "accounts/xpa1/account.json");
    assert_eq!(raw_acc["bandwidthLimitedMonth"], "2026-12");
    assert!(raw_acc.get("suspendedAt").is_some());
    assert!(raw_acc["suspendedAt"].is_null());
    assert_eq!(
        store
            .get_account(&account_id)
            .unwrap()
            .unwrap()
            .extra
            .bandwidth_limited_month
            .as_deref(),
        Some("2026-12")
    );

    store
        .set_bandwidth_limits(&[(account_id.clone(), None)], Some(43))
        .expect("clear bandwidth limit");
    let cleared_raw = read_json(dir.path(), "accounts/xpa1/account.json");
    assert!(cleared_raw.get("bandwidthLimitedMonth").is_none());
    assert_eq!(store.get_revision().unwrap(), 44);
}

#[test]
fn an_account_is_shown_its_own_limits_over_those_of_its_plan() {
    let dir = TempStateDir::new("xpanel-state-own-limits");
    seed_canonical_tree(dir.path());
    let mut account = read_json(dir.path(), "accounts/xpa1/account.json");
    account["limits"]["caps"] = json!({ "phpWorkers": 35, "mailboxes": "unlimited" });
    write_json(dir.path(), "accounts/xpa1/account.json", &account);
    let store = FileDesiredStateStore::new(dir.path());
    let account = store.get_account_by_username("xpa1").unwrap().unwrap();
    let plan = store.get_plan(&account.account.plan_id).unwrap();

    let shown = xpanel_agent::account_views::build_account_live_resources(
        &store,
        &account,
        plan.as_ref(),
        &json!({}),
    );
    let (resources, caps) = (&shown["plan"]["resources"], &shown["plan"]["caps"]);
    assert_eq!(
        (&resources["memoryMb"], &resources["phpWorkers"]),
        (&json!(2048), &json!(35))
    );
    assert_eq!(
        (&caps["mailboxes"], &caps["databases"]),
        (&json!("unlimited"), &json!(10))
    );
}

#[test]
fn generation_snapshot_and_rollback_use_canonical_layout() {
    let dir = TempStateDir::new("xpanel-state-gen");
    seed_canonical_tree(dir.path());
    let store = FileDesiredStateStore::new(dir.path());

    store.snapshot_generation("4").expect("save generation 4");
    assert!(dir.path().join("generations/4.json").is_file());
    assert!(!dir.path().join("generations/snapshots/gen-4.json").exists());

    let loaded_gen = xpanel_state::read_generation_snapshot(dir.path(), 4)
        .expect("read generation 4")
        .expect("generation 4 exists");
    assert_eq!(loaded_gen.accounts.len(), 1);

    // Mutate state on disk after generation 4.
    let second_acc_id = "f1111111-1111-4111-8111-222222222222";
    write_json(
        dir.path(),
        "accounts/xpb2/account.json",
        &json!({
            "id": second_acc_id,
            "username": "xpb2",
            "uid": 20001,
            "gid": 20001,
            "home": "/home/xpb2",
            "primaryDomain": "xpanel-b2.example.net",
            "planId": "22222222-2222-4222-8222-222222222222",
            "ownerId": null,
            "status": "active",
            "suspendReason": null,
            "suspendedAt": null,
            "contactEmail": "xpb2@example.net",
            "ipv4": "192.0.2.10",
            "shell": "none",
            "createdAt": "2026-12-14T13:00:00.000Z"
        }),
    );
    write_json(
        dir.path(),
        &paths::zone(Scope::Account("xpb2"), "xpanel-b2.example.net"),
        &json!({
            "id": "f2222222-2222-4222-8222-222222222222",
            "accountId": second_acc_id,
            "name": "xpanel-b2.example.net",
            "serial": 2026121401,
            "records": []
        }),
    );
    let ip_pool = dir.path().join(paths::server_record(ServerRecord::IpPool));
    fs::remove_file(&ip_pool).expect("remove ip-pool");
    assert_eq!(store.list_account_records().unwrap().len(), 2);

    store
        .rollback_generation(
            "4",
            &MutationOptions {
                expected_revision: Some(42),
                ..MutationOptions::default()
            },
        )
        .expect("rollback to gen 4");

    assert_eq!(store.get_revision().unwrap(), 43);
    assert!(!dir.path().join("accounts/xpb2").exists());
    assert!(
        !dir.path()
            .join(paths::zone(Scope::Account("xpb2"), "xpanel-b2.example.net"))
            .exists()
    );
    assert!(ip_pool.is_file());
    assert!(!dir.path().join("accounts.json").exists());

    let restored = store.read_snapshot().expect("read restored snapshot");
    assert_eq!(restored.accounts.len(), 1);
    assert_eq!(restored.accounts[0].account.username, "xpa1");
    assert_eq!(restored.domains.len(), 1);
    assert_eq!(restored.zones.len(), 1);
    assert_eq!(restored.ip_pool.len(), 1);
}

#[test]
fn rollback_refuses_a_generation_that_holds_a_permanently_deleted_account() {
    let dir = TempStateDir::new("xpanel-state-gen-deleted");
    seed_canonical_tree(dir.path());
    let store = FileDesiredStateStore::new(dir.path());
    let opts = MutationOptions::default();
    store.snapshot_generation("4").unwrap();

    // Only a rollback took this account out, so its user and files are there to come back to.
    let account = dir.path().join("accounts/xpa1");
    let aside = dir.path().join("aside");
    fs::rename(&account, &aside).unwrap();
    store.rollback_generation("4", &opts).unwrap();
    assert!(account.join("account.json").is_file());
    fs::remove_dir_all(&aside).unwrap();

    let saved = xpanel_state::StateStore::from_root(dir.path());
    let id = saved.get_account("xpa1").unwrap().unwrap().id;
    saved.delete_account(&id, &opts).unwrap();
    let revision = store.get_revision().unwrap();
    let err = store.rollback_generation("4", &opts).unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    assert!(
        err.message.contains("permanently deleted account"),
        "{}",
        err.message
    );
    assert!(!account.exists());
    assert_eq!(store.get_revision().unwrap(), revision);
}

#[test]
fn a_rollback_gives_back_whole_records_and_refuses_a_copy_that_lacks_a_field() {
    let dir = TempStateDir::new("xpanel-state-gen-whole");
    seed_canonical_tree(dir.path());
    let uids = |names: &[(u32, &str)]| {
        let allocated: Vec<_> = names
            .iter()
            .map(|(uid, name)| {
                json!({ "uid": uid, "username": name, "allocatedAt": "2026-12-01T00:00:00.000Z" })
            })
            .collect();
        json!({ "nextUid": 20000 + names.len(), "allocated": allocated })
    };
    write_json(
        dir.path(),
        paths::UID_ALLOCATOR_FILE,
        &uids(&[(20000, "xpa1")]),
    );
    let store = FileDesiredStateStore::new(dir.path());
    let opts = MutationOptions::default();
    store.snapshot_generation("4").unwrap();

    let plan = paths::plan(Scope::Server, "22222222-2222-4222-8222-222222222222");
    let settings = paths::server_record(ServerRecord::Settings);
    let saved = [&plan, &settings].map(|rel| read_json(dir.path(), rel));
    let mut changed = saved.clone();
    changed[0]["dedicatedIp"] = json!(true);
    changed[1]["settings"]["panelPort"] = json!(2443);
    write_json(dir.path(), &plan, &changed[0]);
    write_json(dir.path(), &settings, &changed[1]);
    // A user id once given is never given again, so the list of them only grows.
    let given = uids(&[(20000, "xpa1"), (20001, "left")]);
    write_json(dir.path(), paths::UID_ALLOCATOR_FILE, &given);

    // Earlier releases left out the fields the host does not need.
    let mut lacking = read_json(dir.path(), "generations/4.json");
    lacking["plans"][0]
        .as_object_mut()
        .unwrap()
        .remove("dedicatedIp")
        .unwrap();
    write_json(dir.path(), "generations/3.json", &lacking);
    let revision = store.get_revision().unwrap();
    let refused = store.rollback_generation("3", &opts).unwrap_err();
    assert_eq!(refused.code, ErrorCode::Conflict);
    assert!(
        refused.message.contains("does not hold every setting"),
        "{}",
        refused.message
    );
    assert_eq!(
        [&plan, &settings].map(|rel| read_json(dir.path(), rel)),
        changed
    );
    assert_eq!(store.get_revision().unwrap(), revision);

    store.rollback_generation("4", &opts).unwrap();
    for (rel, held) in [&plan, &settings].into_iter().zip(&saved) {
        let back = read_json(dir.path(), rel);
        for (field, value) in held.as_object().unwrap() {
            assert_eq!(&back[field], value, "{rel} {field}");
        }
    }
    assert_eq!(read_json(dir.path(), paths::UID_ALLOCATOR_FILE), given);
}

#[test]
fn rejects_account_directory_username_mismatch() {
    let dir = TempStateDir::new("xpanel-state-mismatch");
    write_json(
        dir.path(),
        "accounts/wrongname/account.json",
        &json!({
            "id": "44444444-4444-4444-8444-444444444444",
            "username": "xpa1",
            "uid": 20000,
            "gid": 20000,
            "home": "/home/xpa1",
            "primaryDomain": "xpanel-a1.example.net",
            "planId": "22222222-2222-4222-8222-222222222222",
            "ownerId": null,
            "status": "active",
            "suspendReason": null,
            "suspendedAt": null,
            "contactEmail": "xpa1@example.net",
            "ipv4": "192.0.2.10",
            "shell": "jailed",
            "createdAt": "2026-12-01T00:00:00.000Z"
        }),
    );

    let store = FileDesiredStateStore::new(dir.path());
    let err = store
        .list_account_records()
        .expect_err("mismatched dir name must fail validation");
    assert_eq!(err.code, ErrorCode::Validation);
}

#[test]
fn quarantine_reaches_only_an_email_mailbox_of_the_named_account() {
    let dir = TempStateDir::new("xpanel-quarantine-scope");
    seed_canonical_tree(dir.path());
    let store = FileDesiredStateStore::new(dir.path());
    let snap = store.read_snapshot().expect("read snapshot");
    let account_id = snap.accounts[0].account.id.clone();
    assert_eq!(
        xpanel_agent::mail_quarantine::owned_mailbox(
            &store,
            &account_id,
            "Info@xpanel-a1.example.net"
        )
        .expect("own mailbox"),
        "info@xpanel-a1.example.net"
    );
    for (account, mailbox) in [
        (account_id.as_str(), "other@xpanel-a1.example.net"),
        (
            "00000000-0000-4000-8000-000000000000",
            "info@xpanel-a1.example.net",
        ),
    ] {
        let err = xpanel_agent::mail_quarantine::owned_mailbox(&store, account, mailbox)
            .expect_err("foreign mailbox");
        assert_eq!(err.code, ErrorCode::NotFound);
    }
}

#[tokio::test]
async fn calendars_come_only_from_the_mailboxs_own_calendar_store() {
    let dir = TempStateDir::new("xpanel-calendar-scope");
    seed_canonical_tree(dir.path());
    let store = FileDesiredStateStore::new(dir.path());
    let snap = store.read_snapshot().expect("read snapshot");
    let account_id = snap.accounts[0].account.id.clone();
    let ctx = xpanel_agent::mail_ops::resolve_mailbox_context(
        &store,
        &json!({ "mailbox": "info@xpanel-a1.example.net", "accountId": account_id }),
        None,
        None,
    )
    .expect("own mailbox");
    // without the account's calendar server the answer is host-gated, never a local stand-in
    for op in ["webmail.calendars.list", "webmail.calendars.create"] {
        let err = xpanel_agent::mail_calendar::handle(
            &store,
            &ctx,
            op,
            &json!({ "body": { "name": "Work" } }),
        )
        .await
        .expect_err("no calendar server in a test");
        assert_eq!(err.code, ErrorCode::EngineUnavailable, "{op}");
        assert_eq!(err.detail["reason"], "host_gated", "{op}");
        assert_eq!(err.detail["stateChanged"], false, "{op}");
    }
    assert!(!ctx.state_dir.join("calendars.json").exists());
    // sharing reads the grants from the same store, and changes nothing without it
    let err = xpanel_agent::mail_calendar::handle(
        &store,
        &ctx,
        "webmail.calendars.share",
        &json!({ "id": "calendar", "body": { "principal": "b@x.test" } }),
    )
    .await
    .expect_err("no calendar server in a test");
    assert_eq!(err.code, ErrorCode::EngineUnavailable);
    assert_eq!(err.detail["stateChanged"], false);
}

#[tokio::test]
async fn bandwidth_over_an_enforced_limit_marks_the_account_and_renders_the_limit_page() {
    use std::sync::Arc;
    use xpanel_agent::bandwidth::BandwidthMeterService;
    use xpanel_agent::db_adapter::SqliteAgentDb;

    let dir = TempStateDir::new("xpanel-state-bw-enforce");
    seed_canonical_tree(dir.path());
    let plan_rel = paths::plan(Scope::Server, "22222222-2222-4222-8222-222222222222");
    let mut plan = read_json(dir.path(), &plan_rel);
    plan["resources"]["bandwidthMbMonth"] = json!(1);
    write_json(dir.path(), &plan_rel, &plan);

    let now = time::OffsetDateTime::now_utc();
    let month = format!("{:04}-{:02}", now.year(), now.month() as u8);
    let logs = dir.path().join("logs");
    fs::create_dir_all(logs.join("xpa1/nginx")).unwrap();
    let stamp = now
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    fs::write(
        logs.join("xpa1/nginx/xpanel-a1.example.net.access.log"),
        format!("{{\"time\":\"{stamp}\",\"bytes\":2097152,\"request_bytes\":512}}\n"),
    )
    .unwrap();

    let store = Arc::new(FileDesiredStateStore::new(dir.path()));
    let meter = BandwidthMeterService::with_paths(
        store.clone(),
        dir.path().join("bandwidth.json"),
        logs.clone(),
    );
    let db = SqliteAgentDb::from_db(xpanel_db::client::Db::open_test().unwrap(), None);

    meter.collect_at(now).await.expect("collect");
    let report = meter.report().await.unwrap();
    let row = &report["accounts"][0];
    assert_eq!(row["limitState"], "over");
    assert_eq!(row["month"]["web"]["sentBytes"], 2097152);
    assert!(row["month"]["mail"].is_null());
    assert_eq!(report["sources"]["mail"]["state"], "unavailable");

    let changes = meter.record_limits(&db, now).await.expect("record limits");
    assert_eq!(changes.len(), 1);
    let raw = read_json(dir.path(), "accounts/xpa1/account.json");
    assert_eq!(raw["bandwidthLimitedMonth"], month.as_str());
    // A second run on the same data changes nothing.
    assert!(meter.record_limits(&db, now).await.unwrap().is_empty());

    let os = xpanel_os::SupportedOs {
        family: xpanel_core::OsFamily::Debian,
        id: xpanel_os::SupportedOsId::Ubuntu,
        version_id: "24.04".to_string(),
        major: 24,
        codename: "noble".to_string(),
    };
    let compiled = xpanel_agent::compiler::compile_full_generation(
        &store.read_snapshot().unwrap(),
        &os,
        None,
        None,
    )
    .expect("compile");
    let site = compiled
        .files
        .iter()
        .find(|f| f.content.contains("server_name xpanel-a1.example.net"))
        .expect("nginx site of the account");
    assert!(site.content.contains("Bandwidth limit exceeded"));
    assert!(site.content.contains("return 503"));

    // Raising the limit lifts the mark, and the site serves again.
    plan["resources"]["bandwidthMbMonth"] = json!(102400);
    write_json(dir.path(), &plan_rel, &plan);
    let lifted = meter.record_limits(&db, now).await.expect("lift");
    assert_eq!(lifted[0].reason, Some("limit-raised"));
    assert!(
        read_json(dir.path(), "accounts/xpa1/account.json")
            .get("bandwidthLimitedMonth")
            .is_none()
    );
    let compiled = xpanel_agent::compiler::compile_full_generation(
        &store.read_snapshot().unwrap(),
        &os,
        None,
        None,
    )
    .unwrap();
    assert!(
        !compiled
            .files
            .iter()
            .any(|f| f.content.contains("Bandwidth limit exceeded"))
    );
}

#[test]
fn a_database_locked_over_its_size_limit_keeps_only_read_and_shrink_grants() {
    use xpanel_agent::executor::HostAction;

    let dir = TempStateDir::new("xpanel-state-dbq");
    seed_canonical_tree(dir.path());
    let store = FileDesiredStateStore::new(dir.path());
    let os = xpanel_os::SupportedOs {
        family: xpanel_core::OsFamily::Debian,
        id: xpanel_os::SupportedOsId::Ubuntu,
        version_id: "24.04".to_string(),
        major: 24,
        codename: "noble".to_string(),
    };
    let grants_of = |root: &Path| -> Vec<String> {
        let compiled = xpanel_agent::compiler::compile_full_generation(
            &store.read_snapshot().unwrap(),
            &os,
            Some(root),
            None,
        )
        .expect("compile");
        compiled
            .post_actions
            .iter()
            .find_map(|a| match a {
                HostAction::MariadbGrants { users } => users
                    .iter()
                    .find(|u| u.user == "xpa1_usr" && u.host == "localhost")
                    .map(|u| u.grants.get("xpa1\\_app").cloned().unwrap_or_default()),
                _ => None,
            })
            .expect("grants of xpa1_usr")
    };
    assert_eq!(grants_of(dir.path()), ["SELECT", "INSERT"]);
    write_json(
        dir.path(),
        xpanel_agent::db_quota::DB_QUOTA_LOCKS,
        &json!({ "locked": ["xpa1_app"] }),
    );
    assert_eq!(grants_of(dir.path()), ["SELECT"]);
}

fn ubuntu_noble() -> xpanel_os::SupportedOs {
    xpanel_os::SupportedOs {
        family: xpanel_core::OsFamily::Debian,
        id: xpanel_os::SupportedOsId::Ubuntu,
        version_id: "24.04".to_string(),
        major: 24,
        codename: "noble".to_string(),
    }
}

const NGINX_SITE: &str = "/etc/xpanel/accounts/xpa1/nginx/site.conf";

/// The parts of the accounts that do not render from the saved state.
fn failed_units(store: &FileDesiredStateStore, root: Option<&Path>) -> Vec<String> {
    let snapshot = store.read_snapshot().unwrap();
    let compiled =
        xpanel_agent::compiler::compile_full_generation(&snapshot, &ubuntu_noble(), root, None);
    let failed = compiled.unwrap().part_failures.into_list();
    failed.map(|f| f.unit).collect()
}

#[test]
fn saved_edge_cache_turns_the_account_cache_off_and_moves_its_key_epoch() {
    let dir = TempStateDir::new("xpanel-state-edge-cache");
    seed_canonical_tree(dir.path());
    let store = FileDesiredStateStore::new(dir.path());
    let site_of = |root: Option<&Path>| {
        xpanel_agent::compiler::compile_full_generation(
            &store.read_snapshot().unwrap(),
            &ubuntu_noble(),
            root,
            None,
        )
        .map(|c| {
            c.files
                .into_iter()
                .find(|f| f.content.contains("server_name xpanel-a1.example.net"))
                .expect("nginx site of the account")
                .content
        })
    };
    let rel = &xpanel_state::paths::account_setting(
        "xpa1",
        xpanel_state::paths::AccountSetting::EdgeCache,
    );
    let before = site_of(Some(dir.path())).unwrap();
    assert!(!before.contains("X-Cache-Status BYPASS"));
    write_json(
        dir.path(),
        rel,
        &json!({ "version": 1, "enabled": false, "epoch": "mabc12", "purgedAt": "2026-12-16T10:00:00.000Z", "updatedAt": "2026-12-16T10:00:00.000Z" }),
    );
    let after = site_of(Some(dir.path())).unwrap();
    assert!(after.contains("set $xpanel_cache_epoch \"mabc12:\";"));
    assert!(after.contains("add_header X-Cache-Status BYPASS always;"));
    // A record the renderer cannot trust is a problem of its account: its last files stay.
    write_json(
        dir.path(),
        rel,
        &json!({ "enabled": true, "epoch": "NOT valid" }),
    );
    assert_eq!(failed_units(&store, Some(dir.path())), [NGINX_SITE]);
}

#[test]
fn a_site_that_is_being_moved_says_so_until_it_is_served_elsewhere() {
    let dir = TempStateDir::new("xpanel-state-moving-page");
    seed_canonical_tree(dir.path());
    let mut account = read_json(dir.path(), "accounts/xpa1/account.json");
    account["status"] = json!("suspended");
    write_json(dir.path(), "accounts/xpa1/account.json", &account);
    let store = FileDesiredStateStore::new(dir.path());
    let compile = || {
        xpanel_agent::compiler::compile_full_generation(
            &store.read_snapshot().unwrap(),
            &ubuntu_noble(),
            Some(dir.path()),
            None,
        )
        .expect("compile")
        .files
    };
    let site = |files: &[xpanel_agent::reconciler::RenderedConfigFile]| {
        let site = files.iter().find(|f| f.path == NGINX_SITE);
        site.expect("the site is rendered").content.clone()
    };
    // Its page answers before what served the site ends.
    let steps = xpanel_agent::compiler::compile_full_generation(
        &store.read_snapshot().unwrap(),
        &ubuntu_noble(),
        Some(dir.path()),
        None,
    )
    .expect("compile")
    .post_actions;
    let place = |wanted: &str, name: &str| {
        steps.iter().position(|step| {
            matches!(step, xpanel_agent::executor::HostAction::Systemd { verb, unit }
                if verb == wanted && unit.starts_with(name))
        })
    };
    let page = place("reload-or-restart", "nginx").expect("nginx reads the page");
    assert!(place("stop", "xpanel-php-fpm-xpa1-").expect("the pool ends") > page);
    let pages = "/usr/share/xpanel/suspended";
    let suspended = site(&compile());
    assert!(suspended.contains(&format!("root {pages};")));
    assert!(suspended.contains("Retry-After 3600 "));
    write_json(
        dir.path(),
        "accounts/xpa1/edge/moved.json",
        &json!({ "version": 1, "hostname": "new.example.net", "ipv4": null, "movedAt": "2026-12-26T10:00:00.000Z" }),
    );
    let files = compile();
    let moving = site(&files);
    assert!(
        moving.contains(&format!("root {pages}/moving;")),
        "{moving}"
    );
    assert!(moving.contains("Retry-After 60 "));
    let page = files
        .iter()
        .find(|f| f.path == format!("{pages}/moving/index.html"));
    let page = &page.unwrap().content;
    for words in ["This site is being moved", "يجري نقل هذا الموقع"] {
        assert!(page.contains(words), "{words}");
    }
    // Mail waits for it too, from the programs of this server as well.
    let waits = "\tretry:4.2.1 the account is being moved";
    let transport = |files: &[xpanel_agent::reconciler::RenderedConfigFile]| {
        let map = files
            .iter()
            .find(|f| f.path == "/etc/postfix/xpanel/transport");
        map.expect("the mail routes are rendered").content.clone()
    };
    assert!(transport(&files).contains(waits));

    // The copy is closed until the switch, to everybody but this server.
    fs::remove_file(dir.path().join("accounts/xpa1/edge/moved.json")).unwrap();
    account["status"] = json!("active");
    write_json(dir.path(), "accounts/xpa1/account.json", &account);
    let files = compile();
    let open = site(&files);
    assert!(!transport(&files).contains(waits));
    let mark = "accounts/xpa1/edge/arriving.json";
    write_json(dir.path(), mark, &json!({ "version": 1 }));
    let files = compile();
    let copy = site(&files);
    let sites = copy.matches("server {").count();
    let closed = "if ($realip_remote_addr != 127.0.0.1) {";
    assert_eq!(copy.matches(closed).count(), sites, "{copy}");
    assert!(copy.contains("This site is being moved"));
    assert!(transport(&files).contains(waits));
    fs::remove_file(dir.path().join(mark)).unwrap();
    assert_eq!(site(&compile()), open);
    assert!(!open.contains(closed));
}

#[test]
fn web_template_pages_are_published_per_scope_with_the_owner_contact() {
    use xpanel_agent::executor::HostAction;

    let dir = TempStateDir::new("xpanel-state-web-templates");
    seed_canonical_tree(dir.path());
    let reseller = "33333333-3333-4333-8333-333333333333";
    let mut account = read_json(dir.path(), "accounts/xpa1/account.json");
    account["ownerId"] = json!(reseller);
    write_json(dir.path(), "accounts/xpa1/account.json", &account);
    let mut res = read_json(dir.path(), &paths::reseller_file("res1"));
    res["contactEmail"] = json!("help@res1.example");
    write_json(dir.path(), &paths::reseller_file("res1"), &res);
    write_json(
        dir.path(),
        "server/accounts/web-templates/root.json",
        &json!({ "default": { "html": "<p>Root page %contact%</p>", "updatedAt": "2026-12-16T10:00:00.000Z", "updatedBy": "root" } }),
    );
    write_json(
        dir.path(),
        &format!("server/accounts/web-templates/{reseller}.json"),
        &json!({ "suspended": { "html": "<p>Paused <&> %contact%</p>", "updatedAt": "2026-12-16T10:00:00.000Z", "updatedBy": "res1" } }),
    );
    let store = FileDesiredStateStore::new(dir.path());
    let compiled = xpanel_agent::compiler::compile_full_generation(
        &store.read_snapshot().unwrap(),
        &ubuntu_noble(),
        Some(dir.path()),
        None,
    )
    .expect("compile");
    let page = |path: &str| {
        compiled
            .files
            .iter()
            .find(|f| f.path == path)
            .unwrap_or_else(|| panic!("{path} is rendered"))
            .content
            .clone()
    };
    assert_eq!(
        page("/usr/share/xpanel/default/index.html"),
        "<p>Root page hostmaster@example.net</p>"
    );
    assert!(
        page("/usr/share/xpanel/suspended/index.html").contains("This account has been suspended")
    );
    let scope = format!("r-{reseller}");
    // The reseller's own page wins; root's page fills the kind it did not save.
    assert_eq!(
        page(&format!("/usr/share/xpanel/suspended/{scope}/index.html")),
        "<p>Paused <&> help@res1.example</p>"
    );
    assert_eq!(
        page(&format!("/usr/share/xpanel/default/{scope}/index.html")),
        "<p>Root page help@res1.example</p>"
    );
    assert!(compiled.pre_actions.iter().any(|a| matches!(
        a,
        HostAction::EnsureDir { path, mode: 0o755, owner, .. }
            if *path == format!("/usr/share/xpanel/suspended/{scope}") && owner == "root"
    )));
}

#[test]
fn applied_nfs_shares_render_one_managed_exports_file_and_a_reexport() {
    use xpanel_agent::executor::HostAction;

    let dir = TempStateDir::new("xpanel-state-nfs");
    seed_canonical_tree(dir.path());
    let store = FileDesiredStateStore::new(dir.path());
    let compile = || {
        xpanel_agent::compiler::compile_full_generation(
            &store.read_snapshot().unwrap(),
            &ubuntu_noble(),
            Some(dir.path()),
            None,
        )
    };
    let none = compile().unwrap();
    assert!(
        !none
            .files
            .iter()
            .any(|f| f.path.starts_with("/etc/exports.d/"))
    );
    let nfs_rules = |c: &xpanel_agent::reconciler::CompiledGeneration| -> Vec<String> {
        c.files
            .iter()
            .flat_map(|f| f.content.lines())
            .filter(|l| l.contains("dport 2049"))
            .map(|l| l.trim().to_string())
            .collect()
    };
    assert!(nfs_rules(&none).is_empty());
    write_json(
        dir.path(),
        "server/file-sharing/applied.json",
        &json!({ "shares": [{ "id": "shr_0123456789abcdef", "path": "/home/xpa1/shared", "clients": [{ "host": "10.0.0.0/24", "permission": "ro", "squashRoot": true, "subtreeCheck": false }] }] }),
    );
    let compiled = compile().unwrap();
    let exports = compiled
        .files
        .iter()
        .find(|f| f.path == "/etc/exports.d/xpanel.exports")
        .expect("managed exports file");
    assert_eq!(exports.mode, 0o644);
    assert!(
        exports
            .content
            .ends_with("\"/home/xpa1/shared\" 10.0.0.0/24(ro,no_subtree_check,root_squash,sync)\n")
    );
    assert!(compiled.post_actions.iter().any(|a| matches!(
        a,
        HostAction::Exec { argv, run_as_user: None } if argv == &["/usr/sbin/exportfs", "-ra"]
    )));
    // TCP/2049 opens to the export clients only.
    assert_eq!(
        nfs_rules(&compiled),
        ["ip saddr { 10.0.0.0/24 } tcp dport 2049 accept comment \"xpanel: nfs clients\""]
    );
    assert!(compiled.post_actions.iter().any(|a| matches!(
        a,
        HostAction::Systemd { verb, unit } if verb == "enable" && unit == "nfs-server.service"
    )));
    // A tampered applied file stops the generation instead of exporting an unreviewed path.
    write_json(
        dir.path(),
        "server/file-sharing/applied.json",
        &json!({ "shares": [{ "id": "shr_0123456789abcdef", "path": "/etc", "clients": [{ "host": "*", "permission": "rw", "squashRoot": false, "subtreeCheck": false }] }] }),
    );
    assert!(compile().is_err());
}

#[test]
fn an_addon_document_root_is_created_by_its_account() {
    use xpanel_agent::executor::HostAction;

    let dir = TempStateDir::new("xpanel-state-addon-root");
    seed_canonical_tree(dir.path());
    let rel = "accounts/xpa1/domains/xpanel-a1.example.net.json";
    let mut domain = read_json(dir.path(), rel);
    domain["docRoot"] = json!("/home/xpa1/sites/b1");
    write_json(dir.path(), rel, &domain);
    let compiled = xpanel_agent::compiler::compile_full_generation(
        &FileDesiredStateStore::new(dir.path())
            .read_snapshot()
            .unwrap(),
        &ubuntu_noble(),
        Some(dir.path()),
        None,
    )
    .unwrap();
    assert!(compiled.pre_actions.iter().any(|a| matches!(
        a,
        HostAction::MakeAccountDir { path, user } if user == "xpa1" && path == "/home/xpa1/sites/b1"
    )));
}

#[test]
fn the_folder_of_an_ftp_or_web_disk_login_is_created_by_its_account() {
    use xpanel_agent::executor::HostAction;

    let dir = TempStateDir::new("xpanel-state-login-folder");
    seed_canonical_tree(dir.path());
    let users = dir.path().join("accounts/xpa1/users");
    let file = std::fs::read_dir(&users)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .file_name();
    let rel = format!("accounts/xpa1/users/{}", file.to_string_lossy());
    let compile = || {
        xpanel_agent::compiler::compile_full_generation(
            &FileDesiredStateStore::new(dir.path())
                .read_snapshot()
                .unwrap(),
            &ubuntu_noble(),
            Some(dir.path()),
            None,
        )
        .unwrap()
    };
    let made = |compiled: &xpanel_agent::reconciler::CompiledGeneration, folder: &str| {
        compiled.pre_actions.iter().any(|a| {
            matches!(
                a,
                HostAction::MakeAccountDir { path, user } if user == "xpa1" && path == folder
            )
        })
    };
    let mut login = read_json(dir.path(), &rel);
    login["ftpDir"] = json!("uploads/shared");
    write_json(dir.path(), &rel, &login);
    // A mailbox alone serves no folder.
    assert!(!made(&compile(), "/home/xpa1/uploads/shared"));
    login["services"] = json!({ "email": true, "ftp": false, "webdisk": true });
    write_json(dir.path(), &rel, &login);
    assert!(made(&compile(), "/home/xpa1/uploads/shared"));
    login["services"] = json!({ "email": false, "ftp": true, "webdisk": false });
    write_json(dir.path(), &rel, &login);
    assert!(made(&compile(), "/home/xpa1/uploads/shared"));
    // The home's own folders are made once, with the home.
    login["ftpDir"] = json!("public_html");
    write_json(dir.path(), &rel, &login);
    assert!(!made(&compile(), "/home/xpa1/public_html"));
}

#[test]
fn an_ftp_login_of_a_folder_goes_through_a_view_that_follows_no_links() {
    use xpanel_agent::executor::HostAction;

    let dir = TempStateDir::new("xpanel-state-ftp-view");
    seed_canonical_tree(dir.path());
    let users = dir.path().join("accounts/xpa1/users");
    let file = fs::read_dir(users).unwrap().next().unwrap().unwrap();
    let rel = format!("accounts/xpa1/users/{}", file.file_name().to_string_lossy());
    let mut login = read_json(dir.path(), &rel);
    login["services"] = json!({ "email": false, "ftp": true, "webdisk": false });
    let mut compile = |folder: &str, os: &xpanel_os::SupportedOs| {
        login["ftpDir"] = json!(folder);
        write_json(dir.path(), &rel, &login);
        let store = FileDesiredStateStore::new(dir.path());
        let snapshot = store.read_snapshot().unwrap();
        xpanel_agent::compiler::compile_full_generation(&snapshot, os, Some(dir.path()), None)
            .unwrap()
    };
    let content = |c: &xpanel_agent::reconciler::CompiledGeneration, path: &str| {
        let file = c.files.iter().find(|f| f.path == path)?;
        Some(file.content.clone())
    };
    let passwd = "/etc/pure-ftpd/pureftpd.passwd";
    let unit = "run-xpanelftp-rw-home.mount";
    let unit_file = format!("/etc/systemd/system/{unit}");

    let on = compile("uploads/shared", &ubuntu_noble());
    let lines = content(&on, passwd).unwrap();
    assert!(lines.contains("::/run/xpanelftp/rw/home/xpa1/uploads/shared::"));
    let view = content(&on, &unit_file).expect("bind view");
    assert!(view.contains("What=/home\nWhere=/run/xpanelftp/rw/home\n"));
    assert!(view.contains("Options=bind,rw,nosymfollow,"));
    assert!(view.contains("Before=pure-ftpd.service\n"));
    assert!(view.contains("LazyUnmount=yes\n"));
    // The view is there before the daemon reads the logins that point at it.
    let at = |wanted: &dyn Fn(&HostAction) -> bool| on.post_actions.iter().position(wanted);
    let started =
        at(&|a| matches!(a, HostAction::Systemd { verb, unit: u } if verb == "start" && u == unit));
    let logins = at(
        &|a| matches!(a, HostAction::Exec { argv, .. } if argv.get(1).is_some_and(|v| v == "mkdb")),
    );
    assert!(started.is_some() && started < logins);

    // Only root can change what the path of a home names: the whole home needs no view.
    let home = compile("", &ubuntu_noble());
    assert!(content(&home, passwd).unwrap().contains("::/home/xpa1::"));
    assert!(content(&home, &unit_file).is_none());

    // Enterprise Linux 8 has no such mount: the login opens the folder itself.
    let el8 = xpanel_os::SupportedOs {
        family: xpanel_core::OsFamily::Rhel,
        id: xpanel_os::SupportedOsId::Rocky,
        version_id: "8.10".to_string(),
        major: 8,
        codename: String::new(),
    };
    let el8 = compile("uploads/shared", &el8);
    let lines = content(&el8, passwd).unwrap();
    assert!(lines.contains("::/home/xpa1/uploads/shared::"));
    assert!(content(&el8, &unit_file).is_none());
}

#[test]
fn el_pure_ftpd_conf_daemonizes_for_its_forking_unit() {
    let dir = TempStateDir::new("xpanel-state-ftp-el");
    seed_canonical_tree(dir.path());
    let rocky = xpanel_os::SupportedOs {
        family: xpanel_core::OsFamily::Rhel,
        id: xpanel_os::SupportedOsId::Rocky,
        version_id: "9.7".to_string(),
        major: 9,
        codename: String::new(),
    };
    let compiled = xpanel_agent::compiler::compile_full_generation(
        &FileDesiredStateStore::new(dir.path())
            .read_snapshot()
            .unwrap(),
        &rocky,
        Some(dir.path()),
        None,
    )
    .unwrap();
    let conf = compiled
        .files
        .iter()
        .find(|f| f.path == "/etc/pure-ftpd/pure-ftpd.conf")
        .expect("EL pure-ftpd.conf");
    assert!(
        conf.content
            .starts_with("# Managed by xPanel\nDaemonize yes\n")
    );
}

#[test]
fn pure_ftpd_serves_the_default_certificate_and_restarts_for_new_start_options() {
    use std::os::unix::fs::PermissionsExt;
    use xpanel_agent::executor::HostAction;

    let dir = TempStateDir::new("xpanel-state-ftp-tls");
    seed_canonical_tree(dir.path());
    let settings = paths::server_record(ServerRecord::Settings);
    let mut server = read_json(dir.path(), &settings);
    server["settings"]["ftp"] = json!({
        "enabled": true, "tls": "required", "tlsCipherSuite": "HIGH", "anonymous": false, "anonymousUploads": false,
        "maxIdleMinutes": 15, "maxConnections": 150, "maxConnectionsPerIp": 8,
        "passivePorts": { "min": 30000, "max": 35000 }, "brokenClients": false, "listingLimit": 10000
    });
    write_json(dir.path(), &settings, &server);
    let rocky = xpanel_os::SupportedOs {
        family: xpanel_core::OsFamily::Rhel,
        id: xpanel_os::SupportedOsId::Rocky,
        version_id: "9.7".to_string(),
        major: 9,
        codename: String::new(),
    };
    let snapshot = FileDesiredStateStore::new(dir.path())
        .read_snapshot()
        .unwrap();
    for (os, pem) in [
        (ubuntu_noble(), "/etc/ssl/private/pure-ftpd.pem"),
        (rocky, "/etc/pki/pure-ftpd/pure-ftpd.pem"),
    ] {
        let compiled =
            xpanel_agent::compiler::compile_full_generation(&snapshot, &os, Some(dir.path()), None)
                .unwrap();
        let at = |want: &dyn Fn(&HostAction) -> bool| compiled.post_actions.iter().position(want);
        let writes = at(&|a| matches!(a, HostAction::Exec { argv, .. } if argv.last().map(String::as_str) == Some(pem)))
            .expect("the certificate file is written");
        let starts = at(&|a| matches!(a, HostAction::Systemd { verb, unit } if verb == "start" && unit == "pure-ftpd"))
            .expect("pure-ftpd starts");
        assert!(writes < starts, "{pem}");
        // This test host has no pure-ftpd configuration: what is rendered differs, so the daemon restarts.
        if !std::path::Path::new("/etc/pure-ftpd").exists() {
            assert!(at(&|a| matches!(a, HostAction::Systemd { verb, unit } if verb == "restart" && unit == "pure-ftpd")).is_some());
        }

        let HostAction::Exec { argv, .. } = &compiled.post_actions[writes] else {
            unreachable!()
        };
        assert_eq!(
            argv[4..6],
            [
                "/etc/xpanel/ssl/default/privkey.pem",
                "/etc/xpanel/ssl/default/fullchain.pem"
            ]
        );
        let (key, cert) = (dir.path().join("key.pem"), dir.path().join("cert.pem"));
        std::fs::write(&key, "KEY\n").unwrap();
        std::fs::write(&cert, "CHAIN\n").unwrap();
        let out = dir.path().join("tls/pure-ftpd.pem");
        let status = std::process::Command::new(&argv[0])
            .args(&argv[1..4])
            .args([&key, &cert, &out])
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "KEY\nCHAIN\n");
        assert_eq!(
            std::fs::metadata(&out).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::remove_dir_all(dir.path().join("tls")).unwrap();
    }
}

#[test]
fn anonymous_ftp_renders_the_sign_in_map_views_and_ext_auth_only_when_allowed() {
    use xpanel_agent::executor::HostAction;

    let dir = TempStateDir::new("xpanel-state-ftp-anon");
    seed_canonical_tree(dir.path());
    let settings = paths::server_record(ServerRecord::Settings);
    let mut server = read_json(dir.path(), &settings);
    server["settings"]["ftp"] = json!({
        "enabled": true, "tls": "required", "tlsCipherSuite": "HIGH", "anonymous": true, "anonymousUploads": true,
        "maxIdleMinutes": 15, "maxConnections": 150, "maxConnectionsPerIp": 8,
        "passivePorts": { "min": 30000, "max": 35000 }, "brokenClients": false, "listingLimit": 10000
    });
    write_json(dir.path(), &settings, &server);
    let store = FileDesiredStateStore::new(dir.path());
    let compile = || {
        xpanel_agent::compiler::compile_full_generation(
            &store.read_snapshot().unwrap(),
            &ubuntu_noble(),
            Some(dir.path()),
            None,
        )
        .unwrap()
    };
    let file = |c: &xpanel_agent::reconciler::CompiledGeneration, path: &str| {
        c.files.iter().find(|f| f.path == path).cloned()
    };
    let off = compile();
    assert!(file(&off, "/etc/pure-ftpd/xpanel-anonymous.map").is_none());
    assert!(file(&off, "/etc/pure-ftpd/conf/ExtAuth").is_none());
    assert!(off.post_actions.iter().any(|a| matches!(
        a, HostAction::RemovePath { path } if path == "/etc/pure-ftpd/auth/60extauth"
    )));

    write_json(
        dir.path(),
        "server/panel/ftp-anonymous.json",
        &json!({ "44444444-4444-4444-8444-444444444444": { "enabled": true, "uploads": true } }),
    );
    let on = compile();
    let map = file(&on, "/etc/pure-ftpd/xpanel-anonymous.map").expect("sign-in map");
    assert_eq!(
        map.content,
        "anonymous@xpanel-a1.example.net\t/run/xpanelftp/rw/home/xpa1/public_ftp/./\n"
    );
    assert_eq!(
        file(&on, "/etc/pure-ftpd/conf/ExtAuth").unwrap().content,
        "/run/xpanel-ftp-auth/auth.sock\n"
    );
    let auth = file(&on, "/etc/pure-ftpd/xpanel-anonymous-auth").unwrap();
    assert_eq!(auth.mode, 0o755);
    assert!(auth.content.contains("uid:65534"));
    let view = file(&on, "/etc/systemd/system/run-xpanelftp-rw-home.mount").expect("bind view");
    assert!(
        view.content
            .contains("What=/home\nWhere=/run/xpanelftp/rw/home\n")
    );
    assert!(
        view.content
            .contains("Options=bind,rw,nosymfollow,nosuid,nodev,noexec")
    );
    let unit = file(&on, "/etc/systemd/system/xpanel-ftp-anonymous-auth.service").unwrap();
    assert!(
        unit.content
            .contains("/usr/sbin/pure-authd -s /run/xpanel-ftp-auth/auth.sock")
    );
    for (verb, unit) in [
        ("start", "run-xpanelftp-rw-home.mount"),
        ("start", "xpanel-ftp-anonymous-auth.service"),
    ] {
        assert!(on.post_actions.iter().any(|a| matches!(
            a, HostAction::Systemd { verb: v, unit: u } if v == verb && u == unit
        )));
    }
    assert!(on.post_actions.iter().any(|a| matches!(
        a, HostAction::Exec { argv, .. } if argv.last().map(String::as_str) == Some("/etc/pure-ftpd/auth/60extauth")
    )));

    // The server turning anonymous FTP off closes every login whatever an account saved.
    server["settings"]["ftp"]["anonymous"] = json!(false);
    write_json(dir.path(), &settings, &server);
    assert!(file(&compile(), "/etc/pure-ftpd/xpanel-anonymous.map").is_none());
}

#[test]
fn domain_forwards_and_proxy_rules_reach_the_nginx_configuration() {
    let dir = TempStateDir::new("xpanel-state-fwd");
    seed_canonical_tree(dir.path());
    let store = FileDesiredStateStore::new(dir.path());
    let os = xpanel_os::SupportedOs {
        family: xpanel_core::OsFamily::Debian,
        id: xpanel_os::SupportedOsId::Ubuntu,
        version_id: "24.04".to_string(),
        major: 24,
        codename: "noble".to_string(),
    };
    let compile = || {
        xpanel_agent::compiler::compile_full_generation(
            &store.read_snapshot().unwrap(),
            &os,
            Some(dir.path()),
            None,
        )
    };
    // panel.example.net has a certificate no account owns: its forward is also served on 443.
    write_json(
        dir.path(),
        "server/ops-domain-forwards.json",
        &json!({ "forwards": [
            { "domain": "panel.example.net", "url": "https://www.example.org/landing", "ip": "203.0.113.40", "createdAt": "2026-12-16T00:00:00.000Z" },
            { "domain": "old.example.org", "url": "http://new.example.org", "ip": "203.0.113.41", "createdAt": "2026-12-16T00:00:00.000Z" }
        ] }),
    );
    write_json(
        dir.path(),
        &xpanel_state::paths::account_setting(
            "xpa1",
            xpanel_state::paths::AccountSetting::EdgeProxyRules,
        ),
        &json!({
            "version": 1,
            "rules": [{ "domain": "xpanel-a1.example.net", "path": "/api", "target": "http://203.0.113.50:9080", "options": { "websocket": true, "hostHeader": "client", "headers": [] } }],
            "updatedAt": "2026-12-16T00:00:00.000Z"
        }),
    );
    let compiled = compile().expect("compile");
    let fwd = compiled
        .files
        .iter()
        .find(|f| f.path.ends_with("/001-xpanel-domain-forwards.conf"))
        .expect("domain forwards file");
    assert_eq!(fwd.mode, 0o644);
    assert!(fwd.content.contains("listen 203.0.113.40:80;"));
    assert!(
        fwd.content
            .contains("return 301 \"https://www.example.org/landing\";")
    );
    assert!(fwd.content.contains("alias /var/lib/xpanel/acme/;"));
    assert!(fwd.content.contains("listen 203.0.113.40:443 ssl;"));
    assert!(fwd.content.contains(
        "ssl_certificate /etc/xpanel/ssl/dddddddd-dddd-4ddd-8ddd-dddddddddddd/fullchain.pem;"
    ));
    // A forward without a certificate answers on port 80 only.
    assert!(fwd.content.contains("listen 203.0.113.41:80;"));
    assert!(!fwd.content.contains("203.0.113.41:443"));
    let site = compiled
        .files
        .iter()
        .find(|f| f.content.contains("server_name xpanel-a1.example.net"))
        .expect("nginx site of the account");
    assert!(
        site.content.contains("location ^~ /api/"),
        "{}",
        site.content
    );
    assert!(site.content.contains("http://203.0.113.50:9080"));

    // A saved forward that would escape the return directive refuses the whole generation.
    write_json(
        dir.path(),
        "server/ops-domain-forwards.json",
        &json!({ "forwards": [{ "domain": "old.example.org", "url": "https://x.example.org/$host", "ip": "203.0.113.41", "createdAt": "2026-12-16T00:00:00.000Z" }] }),
    );
    assert!(compile().is_err());
}

#[test]
fn published_zones_carry_their_soa_and_the_catalog_names_their_files() {
    use xpanel_agent::compiler::{ZONE_CATALOG, ZONE_DIR, compile_full_generation, zone_catalog};

    let dir = TempStateDir::new("xpanel-state-zones");
    seed_canonical_tree(dir.path());
    let store = FileDesiredStateStore::new(dir.path());
    let os = xpanel_os::SupportedOs {
        family: xpanel_core::OsFamily::Debian,
        id: xpanel_os::SupportedOsId::Ubuntu,
        version_id: "24.04".to_string(),
        major: 24,
        codename: "noble".to_string(),
    };
    let compiled =
        compile_full_generation(&store.read_snapshot().unwrap(), &os, None, None).expect("compile");
    let file = |path: &str| {
        compiled
            .files
            .iter()
            .find(|f| f.path == path)
            .unwrap_or_else(|| panic!("{path} is rendered"))
            .content
            .clone()
    };
    let zone = file(&format!("{ZONE_DIR}/xpanel-a1.example.net.zone"));
    // The saved zone has no SOA: the published one adds it from the first server nameserver
    // and the saved serial.
    assert!(
        zone.contains(
            "ns1.example.net. hostmaster.xpanel-a1.example.net. 2026121401 3600 1800 1209600 3600"
        ),
        "{zone}"
    );
    assert!(zone.contains("192.0.2.10"), "{zone}");
    assert_eq!(
        file(ZONE_CATALOG),
        zone_catalog(&["xpanel-a1.example.net".to_string()])
    );
}

#[test]
fn saved_proxy_projects_render_pinned_server_blocks_of_their_own_names() {
    let dir = TempStateDir::new("xpanel-state-proxy-projects");
    seed_canonical_tree(dir.path());
    let store = FileDesiredStateStore::new(dir.path());
    let site_of = || {
        xpanel_agent::compiler::compile_full_generation(
            &store.read_snapshot().unwrap(),
            &ubuntu_noble(),
            Some(dir.path()),
            None,
        )
        .map(|c| {
            c.files
                .into_iter()
                .find(|f| f.path == "/etc/xpanel/accounts/xpa1/nginx/site.conf")
                .map(|f| f.content)
        })
    };
    let rule = |id: &str, path: &str, target: &str, pinned: Option<&str>| {
        let mut r = json!({ "id": id, "path": path, "target": target, "websocket": true, "hostHeader": "upstream", "headers": [] });
        if let Some(p) = pinned {
            r["pinnedAddress"] = json!(p);
        }
        r
    };
    let project = |id: &str, name: &str, domains: Value, rules: Value| {
        json!({
            "id": id, "accountId": "44444444-4444-4444-8444-444444444444", "name": name,
            "domains": domains, "note": "", "ssl": { "enabled": false, "certificateId": null },
            "cache": false, "gzip": true, "rules": rules,
            "createdAt": "2026-12-16T10:00:00.000Z", "updatedAt": "2026-12-16T10:00:00.000Z"
        })
    };
    let rel = &xpanel_state::paths::account_setting(
        "xpa1",
        xpanel_state::paths::AccountSetting::EdgeProxyProjects,
    );
    write_json(
        dir.path(),
        rel,
        &json!({ "rulesVersion": 1, "updatedAt": "2026-12-16T10:00:00.000Z", "projects": [
            project(
                "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
                "API",
                json!(["api.example.com", "xpanel-a1.example.net", "www.xpanel-a1.example.net"]),
                json!([
                    rule("bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb1", "/", "https://backend.example.net", Some("203.0.113.7")),
                    rule("bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb2", "/docs", "http://docs.example.net", None),
                ]),
            ),
            project(
                "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa2",
                "Static",
                json!(["static.example.com"]),
                json!([rule("bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb3", "/app", "http://198.51.100.9:8081", None)]),
            ),
        ] }),
    );
    let site = site_of()
        .expect("compile")
        .expect("nginx site of the account");
    // The site keeps its names: the project serves only the names nobody else serves.
    assert!(site.contains("server_name api.example.com;"), "{site}");
    assert!(site.contains("# proxy project API (api.example.com)"));
    assert!(
        site.contains("proxy_pass https://203.0.113.7:443;"),
        "{site}"
    );
    assert!(site.contains("proxy_set_header Host backend.example.net;"));
    assert!(site.contains("proxy_ssl_name backend.example.net;"));
    assert!(site.contains("# proxy rule skipped: /docs (unpinned_hostname)"));
    assert!(
        !site.contains("docs.example.net;"),
        "an unpinned name is never proxied"
    );
    assert!(site.contains("server_name static.example.com;"));
    assert!(site.contains("proxy_pass http://198.51.100.9:8081;"));
    let static_block = &site[site.find("# proxy project Static").unwrap()..];
    assert!(static_block.contains("location = /app {\n        return 308 /app/$is_args$args;"));
    assert!(
        static_block.contains("location / {\n        return 404;"),
        "{static_block}"
    );
    assert!(
        !site.contains("server_name api.example.com xpanel-a1"),
        "a site's names stay with the site"
    );

    // An account without domains still gets its site file for its projects, which now take the
    // names no site serves any more.
    fs::remove_file(
        dir.path()
            .join("accounts/xpa1/domains/xpanel-a1.example.net.json"),
    )
    .unwrap();
    let site = site_of()
        .expect("compile")
        .expect("site file without domains");
    assert!(
        site.contains(
            "server_name api.example.com xpanel-a1.example.net www.xpanel-a1.example.net;"
        )
    );
    assert!(!site.contains("# site "));

    // A record the renderer cannot trust is a problem of its account: its last files stay.
    write_json(
        dir.path(),
        rel,
        &json!({ "rulesVersion": 1, "projects": "x" }),
    );
    assert_eq!(failed_units(&store, Some(dir.path())), [NGINX_SITE]);
}

#[test]
fn a_saved_index_order_renders_the_domain_directory_index() {
    let dir = TempStateDir::new("xpanel-state-index-order");
    seed_canonical_tree(dir.path());
    let rel = "accounts/xpa1/domains/xpanel-a1.example.net.json";
    let store = FileDesiredStateStore::new(dir.path());
    let vhost = || {
        xpanel_agent::compiler::compile_full_generation(
            &store.read_snapshot().unwrap(),
            &ubuntu_noble(),
            Some(dir.path()),
            None,
        )
        .expect("compile")
        .files
        .into_iter()
        .find(|f| {
            f.content.contains("ServerName xpanel-a1.example.net")
                && f.content.contains("DocumentRoot")
        })
        .expect("apache vhost of the domain")
        .content
    };
    // Without a saved order the vhost keeps the server's DirectoryIndex.
    assert!(!vhost().contains("DirectoryIndex home.html"));
    let mut domain = read_json(dir.path(), rel);
    domain["indexFiles"] = json!(["home.html", "index.php"]);
    write_json(dir.path(), rel, &domain);
    let saved = vhost();
    assert!(saved.contains("DirectoryIndex disabled"), "{saved}");
    assert!(
        saved.contains("DirectoryIndex home.html index.php"),
        "{saved}"
    );
    // A name that could leave the directive never reaches a rendered file.
    domain["indexFiles"] = json!(["index.php ../x"]);
    write_json(dir.path(), rel, &domain);
    let leaked = store.read_snapshot().ok().and_then(|snap| {
        xpanel_agent::compiler::compile_full_generation(
            &snap,
            &ubuntu_noble(),
            Some(dir.path()),
            None,
        )
        .ok()
    });
    assert!(
        leaked.is_none_or(|c| c.files.iter().all(|f| !f.content.contains("../x"))),
        "an unsafe index name was rendered"
    );
}

#[test]
fn saved_proxy_projects_never_take_names_or_certificates_of_another_owner() {
    let dir = TempStateDir::new("xpanel-state-proxy-project-owners");
    seed_canonical_tree(dir.path());
    let store = FileDesiredStateStore::new(dir.path());
    let cert = |id: &str, account: Value, names: Value| {
        json!({
            "id": id, "accountId": account, "names": names, "source": "upload", "challenge": null,
            "notBefore": "2026-12-01T00:00:00.000Z", "notAfter": "2027-12-01T00:00:00.000Z",
            "autoRenew": false,
            "certPath": format!("/etc/xpanel/ssl/{id}/fullchain.pem"),
            "keyPath": format!("/etc/xpanel/ssl/{id}/privkey.pem"),
            "chainPath": null, "fingerprintSha256": "c".repeat(64), "lastError": null,
            "renewedAt": null
        })
    };
    // A server certificate (a WHM forward's, say) covers the project names; so does one of the
    // account's own.
    let root_cert = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeee1";
    let own_cert = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeee2";
    write_json(
        dir.path(),
        &paths::certificate(Scope::Server, root_cert),
        &cert(root_cert, Value::Null, json!(["*.example.com"])),
    );
    let project = |id: &str, name: &str, domains: Value, certificate: Value| {
        json!({
            "id": id, "accountId": "44444444-4444-4444-8444-444444444444", "name": name,
            "domains": domains, "note": "", "ssl": { "enabled": true, "certificateId": certificate },
            "cache": false, "gzip": true,
            "rules": [{ "id": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb1", "path": "/", "target": "http://198.51.100.9:8081", "websocket": true, "hostHeader": "client", "headers": [] }],
            "createdAt": "2026-12-16T10:00:00.000Z", "updatedAt": "2026-12-16T10:00:00.000Z"
        })
    };
    write_json(
        dir.path(),
        &xpanel_state::paths::account_setting(
            "xpa1",
            xpanel_state::paths::AccountSetting::EdgeProxyProjects,
        ),
        &json!({ "rulesVersion": 1, "updatedAt": "2026-12-16T10:00:00.000Z", "projects": [
            project("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1", "Picked", json!(["api.example.com"]), Value::Null),
            project("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa2", "Named", json!(["www.example.com"]), json!(root_cert)),
            project("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa3", "Host", json!(["shop.example.org", "x.panel.example.net"]), Value::Null),
        ] }),
    );
    let site_of = || {
        xpanel_agent::compiler::compile_full_generation(
            &store.read_snapshot().unwrap(),
            &ubuntu_noble(),
            Some(dir.path()),
            None,
        )
        .unwrap()
        .files
        .into_iter()
        .find(|f| f.path == "/etc/xpanel/accounts/xpa1/nginx/site.conf")
        .unwrap()
        .content
    };
    let site = site_of();
    // A server certificate never serves a project, picked by name or named by id.
    assert!(site.contains("server_name api.example.com;"), "{site}");
    assert!(site.contains("server_name www.example.com;"), "{site}");
    assert!(!site.contains(root_cert), "{site}");
    // A name under the server hostname leaves the whole project out, with the reason.
    assert!(
        site.contains("# proxy project skipped: x.panel.example.net (name_owned_elsewhere)"),
        "{site}"
    );
    assert!(!site.contains("shop.example.org"), "{site}");

    // The account's own certificate serves its project.
    write_json(
        dir.path(),
        &paths::certificate(Scope::Account("xpa1"), own_cert),
        &cert(
            own_cert,
            json!("44444444-4444-4444-8444-444444444444"),
            json!(["api.example.com"]),
        ),
    );
    let site = site_of();
    assert!(
        site.contains(&format!(
            "ssl_certificate /etc/xpanel/ssl/{own_cert}/fullchain.pem;"
        )),
        "{site}"
    );
    assert!(!site.contains(root_cert), "{site}");
}

#[test]
fn a_plan_template_publishes_its_text_pages_for_the_plans_accounts() {
    let dir = TempStateDir::new("xpanel-state-account-templates");
    seed_canonical_tree(dir.path());
    let template = "abababab-abab-4bab-8bab-abababababab";
    write_json(
        dir.path(),
        "server/account-templates.json",
        &json!({ "templates": [{
            "id": template, "name": "Shop", "records": [],
            "defaultPage": { "title": "A & B", "body": "one\n<two>" },
            "suspendedPage": { "title": "", "body": "" },
            "planIds": ["22222222-2222-4222-8222-222222222222"],
            "updatedAt": "2026-12-16T10:00:00.000Z", "updatedBy": "root",
        }] }),
    );
    let store = FileDesiredStateStore::new(dir.path());
    let compiled = xpanel_agent::compiler::compile_full_generation(
        &store.read_snapshot().unwrap(),
        &ubuntu_noble(),
        Some(dir.path()),
        None,
    )
    .expect("compile");
    let page = |path: &str| {
        compiled
            .files
            .iter()
            .find(|f| f.path == path)
            .unwrap_or_else(|| panic!("{path} is rendered"))
            .content
            .clone()
    };
    let scope = format!("t-{template}");
    let default = page(&format!("/usr/share/xpanel/default/{scope}/index.html"));
    assert!(default.contains("<title>A &amp; B</title>"), "{default}");
    assert!(
        default.contains("<p>one</p><p>&lt;two&gt;</p>"),
        "{default}"
    );
    // An empty template page leaves the shipped one in place.
    assert!(
        page(&format!("/usr/share/xpanel/suspended/{scope}/index.html"))
            .contains("This account has been suspended")
    );
    // The account's site serves its template scope.
    assert!(
        compiled.files.iter().any(|f| f
            .content
            .contains(&format!("/usr/share/xpanel/default/{scope}"))
            && !f.path.starts_with("/usr/share/xpanel")),
        "a vhost points at the template scope"
    );
}

#[test]
fn a_generation_writes_each_accounts_logs_in_its_own_log_folder() {
    use xpanel_agent::executor::HostAction;

    let dir = TempStateDir::new("xpanel-state-account-logs");
    seed_canonical_tree(dir.path());
    let store = FileDesiredStateStore::new(dir.path());
    let compiled = xpanel_agent::compiler::compile_full_generation(
        &store.read_snapshot().unwrap(),
        &ubuntu_noble(),
        Some(dir.path()),
        None,
    )
    .expect("compile");
    let file = |path: &str| {
        compiled
            .files
            .iter()
            .find(|f| f.path == path)
            .unwrap_or_else(|| panic!("{path} is rendered"))
            .content
            .clone()
    };
    let site = file("/etc/xpanel/accounts/xpa1/nginx/site.conf");
    let logs = "/var/log/xpanel/accounts/xpa1/nginx/xpanel-a1.example.net";
    assert!(
        site.contains(&format!("access_log {logs}.access.log xpanel_metrics;")),
        "{site}"
    );
    assert!(
        site.contains(&format!("error_log {logs}.error.log warn;")),
        "{site}"
    );
    assert!(!site.contains("/var/log/xpanel/nginx/xpanel-a1"), "{site}");
    let ensured = |path: &str| {
        compiled.pre_actions.iter().find_map(|a| match a {
            HostAction::EnsureDir {
                path: p,
                mode,
                owner,
                group,
            } if p == path => Some((*mode, owner.clone(), group.clone())),
            _ => None,
        })
    };
    let root = || Some((0o711, "root".to_string(), "root".to_string()));
    assert_eq!(ensured("/var/log/xpanel/accounts"), root());
    assert_eq!(ensured("/var/log/xpanel/accounts/xpa1"), root());
    assert_eq!(
        ensured("/var/log/xpanel/accounts/xpa1/nginx"),
        Some((0o750, "root".to_string(), "nginx".to_string()))
    );
    let rotate = file("/etc/logrotate.d/xpanel");
    assert!(
        rotate.contains("/var/log/xpanel/accounts/*/nginx/*.error.log "),
        "{rotate}"
    );
}
