use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use xpanel_agent::ports::StateSnapshot;
use xpanel_agent::state_store::FileDesiredStateStore;
use xpanel_core::ErrorCode;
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
        "server.json",
        &json!({
            "settings": {
                "hostname": "panel.captives.net",
                "nameservers": ["ns1.captives.net", "ns2.captives.net"],
                "adminEmail": "hostmaster@captives.net",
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
        "firewall.json",
        &json!({
            "rules": [],
            "prefixLists": [],
            "enabled": false,
            "blockPing": false
        }),
    );

    write_json(
        root,
        "ip-pool.json",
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
                "ptrHostname": "panel.captives.net",
                "isPrimary": true,
                "notes": ""
            }
        ]),
    );

    write_json(
        root,
        &format!("feature-lists/{fl_id}.json"),
        &json!({
            "id": fl_id,
            "name": "Standard",
            "ownerId": null,
            "disabled": []
        }),
    );

    write_json(
        root,
        &format!("plans/{plan_id}.json"),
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
        &format!("resellers/{reseller_id}.json"),
        &json!({
            "id": reseller_id,
            "username": "res1",
            "acl": ["accounts.create"],
            "maxAccounts": 20,
            "totalDiskMb": 50000,
            "totalBandwidthMb": 500000,
            "oversell": { "disk": false, "bandwidth": false },
            "nameservers": ["ns1.captives.net", "ns2.captives.net"],
            "delegatedIps": ["192.0.2.10"]
        }),
    );

    write_json(
        root,
        &format!("certificates/{cert_acc_id}.json"),
        &json!({
            "id": cert_acc_id,
            "accountId": account_id,
            "names": ["xpanel-a1.captives.net"],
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
        &format!("certificates/{cert_srv_id}.json"),
        &json!({
            "id": cert_srv_id,
            "accountId": null,
            "names": ["panel.captives.net"],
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
        "zones/xpanel-a1.captives.net.json",
        &json!({
            "id": zone_id,
            "accountId": account_id,
            "name": "xpanel-a1.captives.net",
            "serial": 2026121401,
            "records": [
                {
                    "id": "12121212-1212-4121-8121-121212121212",
                    "zone": "xpanel-a1.captives.net",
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
            "primaryDomain": "xpanel-a1.captives.net",
            "planId": plan_id,
            "ownerId": null,
            "status": "active",
            "suspendReason": null,
            "suspendedAt": null,
            "contactEmail": "xpa1@captives.net",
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
        "accounts/xpa1/domains/xpanel-a1.captives.net.json",
        &json!({
            "id": domain_id,
            "accountId": account_id,
            "name": "xpanel-a1.captives.net",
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
            "login": "info@xpanel-a1.captives.net",
            "passwordHash": "{ARGON2ID}$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2hoYXNoaGFzaGhhc2g",
            "services": { "email": true, "ftp": false, "webdisk": false },
            "mailboxQuotaMb": 512,
            "ftpDir": "public_html"
        }),
    );

    write_json(
        root,
        "accounts/xpa1/databases/xpa1_app.json",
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
        "accounts/xpa1/db-users/xpa1_usr.json",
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
        "accounts/xpa1/postgresql/databases/xpa1_pg.json",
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
        "accounts/xpa1/postgresql/users/xpa1_pguser.json",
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
        "extended/mail/forwarders.json",
        &json!([
            {
                "id": "f1111111-1111-4111-8111-111111111111",
                "accountId": account_id,
                "source": "sales@xpanel-a1.captives.net",
                "destinations": ["info@xpanel-a1.captives.net"]
            }
        ]),
    );
    write_json(
        root,
        "extended/webmail/vacation/info%40xpanel-a1.captives.net.json",
        &json!({
            "mailbox": "info@xpanel-a1.captives.net",
            "subject": "OOO",
            "body": "Back soon"
        }),
    );

    // Hidden and non-json entries should be ignored by directory scanners.
    write_json(root, "plans/.ignored.json", &json!({ "broken": true }));
    fs::write(root.join("plans/README.txt"), "ignore\n").expect("write non-json");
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
        "xpanel-a1.captives.net"
    );
    assert_eq!(snap.plans.len(), 1);
    assert!(snap.plans[0].enforce_bandwidth);
    assert_eq!(snap.resellers.len(), 1);
    assert_eq!(snap.feature_lists.len(), 1);
    assert_eq!(snap.domains.len(), 1);
    assert_eq!(snap.domains[0].name, "xpanel-a1.captives.net");
    assert_eq!(snap.service_users.len(), 1);
    assert_eq!(snap.service_users[0].login, "info@xpanel-a1.captives.net");
    assert_eq!(
        snap.service_users[0].mail_quota_mb,
        Some(xpanel_core::Limit::Bounded(512))
    );
    assert_eq!(snap.databases.len(), 2);
    assert_eq!(snap.database_users.len(), 2);
    assert_eq!(snap.zones.len(), 1);
    assert_eq!(snap.zones[0].name, "xpanel-a1.captives.net");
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
            .get_service_user_by_login("INFO@XPANEL-A1.CAPTIVES.NET")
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
        "panel.captives.net"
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
fn generation_snapshot_and_rollback_use_canonical_layout() {
    let dir = TempStateDir::new("xpanel-state-gen");
    seed_canonical_tree(dir.path());
    let store = FileDesiredStateStore::new(dir.path());

    store.snapshot_generation("4").expect("save generation 4");
    assert!(dir.path().join("generations/4.json").is_file());
    assert!(!dir.path().join("generations/snapshots/gen-4.json").exists());

    let loaded_gen = store
        .read_generation_snapshot(4)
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
            "primaryDomain": "xpanel-b2.captives.net",
            "planId": "22222222-2222-4222-8222-222222222222",
            "ownerId": null,
            "status": "active",
            "suspendReason": null,
            "suspendedAt": null,
            "contactEmail": "xpb2@captives.net",
            "ipv4": "192.0.2.10",
            "shell": "none",
            "createdAt": "2026-12-14T13:00:00.000Z"
        }),
    );
    write_json(
        dir.path(),
        "zones/xpanel-b2.captives.net.json",
        &json!({
            "id": "f2222222-2222-4222-8222-222222222222",
            "accountId": second_acc_id,
            "name": "xpanel-b2.captives.net",
            "serial": 2026121401,
            "records": []
        }),
    );
    fs::remove_file(dir.path().join("ip-pool.json")).expect("remove ip-pool");
    assert_eq!(store.list_account_records().unwrap().len(), 2);

    store
        .rollback_generation(
            "4",
            &MutationOptions {
                expected_revision: Some(42),
                fencing_token: None,
            },
        )
        .expect("rollback to gen 4");

    assert_eq!(store.get_revision().unwrap(), 43);
    assert!(!dir.path().join("accounts/xpb2").exists());
    assert!(
        !dir.path()
            .join("zones/xpanel-b2.captives.net.json")
            .exists()
    );
    assert!(dir.path().join("ip-pool.json").is_file());
    assert!(!dir.path().join("accounts.json").exists());

    let restored = store.read_snapshot().expect("read restored snapshot");
    assert_eq!(restored.accounts.len(), 1);
    assert_eq!(restored.accounts[0].account.username, "xpa1");
    assert_eq!(restored.domains.len(), 1);
    assert_eq!(restored.zones.len(), 1);
    assert_eq!(restored.ip_pool.len(), 1);
}

#[test]
fn rollback_preserves_full_ts_generation_snapshot_fields() {
    let dir = TempStateDir::new("xpanel-state-ts-gen");
    seed_canonical_tree(dir.path());
    write_json(
        dir.path(),
        "uid-allocator.json",
        &json!({
            "nextUid": 20002,
            "allocated": [
                { "uid": 20000, "username": "xpa1", "allocatedAt": "2026-12-01T00:00:00.000Z" },
                { "uid": 20001, "username": "burntuser", "allocatedAt": "2026-12-10T00:00:00.000Z" }
            ]
        }),
    );

    let store = FileDesiredStateStore::new(dir.path());
    let mut snap: StateSnapshot = store.read_snapshot().expect("read snapshot");
    snap.checksum = "0".repeat(64);
    let mut ts_val = serde_json::to_value(&snap).expect("to value");
    ts_val["uidAllocator"] = json!({
        "nextUid": 20001,
        "allocated": [
            { "uid": 20000, "username": "xpa1", "allocatedAt": "2026-12-01T00:00:00.000Z" }
        ]
    });
    ts_val["server"] = read_json(dir.path(), "server.json");
    write_json(dir.path(), "generations/5.json", &ts_val);

    store
        .rollback_generation(
            "5",
            &MutationOptions {
                expected_revision: Some(42),
                fencing_token: None,
            },
        )
        .expect("rollback gen 5");

    let srv = read_json(dir.path(), "server.json");
    assert_eq!(srv["setupCompletedAt"], "2026-12-01T00:00:00.000Z");
    assert_eq!(srv["settings"]["panelPort"], 2087);

    let uids = read_json(dir.path(), "uid-allocator.json");
    assert_eq!(uids["nextUid"], 20002);
    assert_eq!(uids["allocated"].as_array().unwrap().len(), 2);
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
            "primaryDomain": "xpanel-a1.captives.net",
            "planId": "22222222-2222-4222-8222-222222222222",
            "ownerId": null,
            "status": "active",
            "suspendReason": null,
            "suspendedAt": null,
            "contactEmail": "xpa1@captives.net",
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
