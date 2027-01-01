use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use xpanel_core::{
    AccountStatus, ApacheMpm, DomainKind, Engine, FpmMode, Limit, PhpHandler, PlanCaps,
    ResourceLimits, ShellAccess, SiteType,
};
use xpanel_state::paths::{self, AccountSetting, Preference, Scope, ServerRecord};
use xpanel_state::{
    AcmeChallenge, ApacheWorkers, CertificateSource, DnsRecord, DnsRecordType, DnsZoneState,
    DomainPatch, FpmSettings, GenerationStatus, IpOwnerKind, IpRole, Ipv6Range, MailIpConfig,
    MailOutboundMode, MailRoutingState, MutationOptions, NewAccount, NewCertificate,
    NewDatabaseUser, NewDomain, NewDomainCustomConfig, NewFeatureList, NewPlan, NewReseller,
    NewServiceUser, NginxWorkers, PhpSettings, ResellerAclList, ResellerOversell, ServerIpEntry,
    ServerSettings, ServerWebSettings, ServiceUserPatch, ServiceUserServices, SnapshotInterval,
    SnapshotSchedule, StateStore, StoredFirewallState, TeamFile,
};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

/// Every file a generation answers for, with what it holds.
fn generation_files(root: &Path) -> BTreeMap<String, serde_json::Value> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, serde_json::Value>) {
        // A scope without a record yet has no folder.
        for entry in fs::read_dir(dir).into_iter().flatten() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
                continue;
            }
            let rel = path.strip_prefix(root).unwrap().to_str().unwrap();
            if paths::is_generation_managed_server_file(rel)
                || paths::is_generation_managed_reseller_file(rel)
                || paths::is_generation_managed_account_file(rel)
            {
                let held = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                out.insert(rel.to_owned(), held);
            }
        }
    }
    let mut out = BTreeMap::new();
    for scope in [paths::SERVER_DIR, paths::RESELLERS_DIR, paths::ACCOUNTS_DIR] {
        walk(root, &root.join(scope), &mut out);
    }
    out
}

struct TempStateDir {
    path: PathBuf,
}

impl TempStateDir {
    fn new() -> Self {
        loop {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "xpanel-state-canonical-{}-{seq}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self { path },
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("failed to create temp dir {}: {e}", path.display()),
            }
        }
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

fn default_php() -> PhpSettings {
    PhpSettings {
        version: "8.3".to_owned(),
        handler: PhpHandler::Fpm,
        fpm: FpmSettings {
            mode: FpmMode::Ondemand,
            max_children: 4,
            start_servers: 1,
            min_spare_servers: 1,
            max_spare_servers: 2,
            max_requests: 500,
            process_idle_timeout_sec: 10,
        },
        ini: BTreeMap::new(),
        disabled_functions: Vec::new(),
        slow_log_seconds: None,
    }
}

fn default_plan_resources() -> ResourceLimits {
    ResourceLimits {
        disk_mb: Limit::Bounded(10_240),
        bandwidth_mb_month: Limit::Bounded(102_400),
        io_read_bps: Limit::Bounded(10 * 1024 * 1024),
        io_write_bps: Limit::Bounded(10 * 1024 * 1024),
        io_read_iops: Limit::Bounded(1000),
        io_write_iops: Limit::Bounded(1000),
        memory_mb: Limit::Bounded(1024),
        max_processes: Limit::Bounded(64),
        cpu_percent: Limit::Bounded(100),
    }
}

fn default_plan_caps() -> PlanCaps {
    PlanCaps {
        addon_domains: Limit::Bounded(5),
        alias_domains: Limit::Bounded(5),
        subdomains: Limit::Bounded(10),
        mailboxes: Limit::Bounded(20),
        forwarders: Limit::Bounded(20),
        mailing_lists: Limit::Bounded(5),
        ftp_accounts: Limit::Bounded(5),
        databases: Limit::Bounded(10),
        php_workers: Limit::Bounded(8),
    }
}

fn sample_server_settings() -> ServerSettings {
    ServerSettings {
        hostname: "panel.example.com".to_owned(),
        nameservers: vec!["ns1.example.com".to_owned(), "ns2.example.com".to_owned()],
        admin_email: "admin@example.com".to_owned(),
        engine: Engine::Apache,
        apache_mpm: ApacheMpm::Itk,
        panel_port: 2083,
        ssh_port: 22,
        nginx: NginxWorkers {
            worker_processes: serde_json::json!("auto"),
            worker_connections: 1024,
            worker_rlimit_nofile: 65_535,
            multi_accept: true,
            keepalive_timeout_sec: 65,
        },
        apache: ApacheWorkers {
            start_servers: 2,
            min_spare_servers: 2,
            max_spare_servers: 5,
            max_request_workers: 150,
            max_connections_per_child: 1000,
            server_limit: 150,
        },
        backend_port: 8080,
        backend_tls_port: 8443,
        default_site: None,
        default_php_version: None,
        php_function_exceptions: None,
        php_ini: None,
        php_pool_defaults: None,
        web: None,
        ftp: None,
        ssh: None,
        default_ttl: None,
        host_tuning: None,
    }
}

fn sample_scram() -> String {
    format!(
        "SCRAM-SHA-256$4096:{}${}:{}",
        "AAAAAAAAAAAAAAAAAAAAAA==",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB="
    )
}

#[test]
fn a_failed_batch_restores_existing_settings_and_removes_new_ones() {
    let dir = TempStateDir::new();
    let store = StateStore::from_root(dir.path());
    let [first, second, third] = ["alice", "bob", "carol"]
        .map(|name| paths::account_setting(name, AccountSetting::EdgeCache));
    let old = serde_json::json!({ "enabled": true });
    store.write_setting_json(&first, &old, 0o600).unwrap();
    let before = store.authority().unwrap().revision;
    // JSON can encode the empty map, but the third setting has an array as an object key.
    let valid = BTreeMap::new();
    let invalid = BTreeMap::from([(vec![1, 2], 3)]);
    let writes = [
        (first.as_str(), &valid),
        (&second, &valid),
        (&third, &invalid),
    ];
    {
        let mut lease = store.acquire_writer_lease().unwrap();
        assert!(xpanel_state::lock::write_settings_under(&mut lease, &writes, 0o600).is_err());
    }
    assert_eq!(store.read_json_value(&first).unwrap(), Some(old));
    assert_eq!(store.read_json_value(&second).unwrap(), None);
    assert_eq!(store.read_json_value(&third).unwrap(), None);
    assert_eq!(store.authority().unwrap().revision, before);
    let mut lease = store.acquire_writer_lease().unwrap();
    xpanel_state::lock::write_settings_under(&mut lease, &writes[..2], 0o600).unwrap();
    for path in [first, second] {
        assert_eq!(
            store.read_json_value(&path).unwrap(),
            Some(serde_json::json!({}))
        );
    }
    assert_eq!(store.authority().unwrap().revision, before);
}

/// With no shared IPv4 in the pool an account without an address is refused, never given one.
#[test]
fn an_account_is_refused_before_the_server_settings_and_without_an_address() {
    let tmp = TempStateDir::new();
    let store = StateStore::from_root(tmp.path());
    let opts = MutationOptions::default();
    let fl = store
        .create_feature_list(
            &NewFeatureList {
                name: "default".to_owned(),
                owner_id: None,
                disabled: Vec::new(),
            },
            &opts,
        )
        .expect("create feature list");
    let plan = store
        .create_plan(
            &NewPlan {
                name: "starter".to_owned(),
                owner_id: None,
                feature_list_id: fl.id.clone(),
                resources: default_plan_resources(),
                caps: default_plan_caps(),
                dedicated_ip: false,
                shell: ShellAccess::None,
                default_mailbox_quota_mb: Limit::Bounded(1024),
                enforce_bandwidth: None,
                updated_at: None,
                updated_by: None,
            },
            &opts,
        )
        .expect("create plan");
    let refused = |ipv4: Option<&str>| {
        let refused = store
            .create_account(
                &NewAccount {
                    username: "early".to_owned(),
                    primary_domain: "early.example.com".to_owned(),
                    plan_id: plan.id.clone(),
                    owner_id: None,
                    contact_email: "early@example.com".to_owned(),
                    ipv4: ipv4.map(str::to_owned),
                    ipv6: None,
                    extra_ips: None,
                    shell: ShellAccess::None,
                    home_base: None,
                    php: default_php(),
                },
                &opts,
            )
            .expect_err("a server not ready for accounts");
        assert_eq!(refused.code, xpanel_core::ErrorCode::PreconditionFailed);
        assert!(!tmp.path().join("accounts/early").exists());
        refused.message
    };
    // The host makes no system user before the settings exist, even with an address at hand.
    assert!(refused(Some("192.0.2.10")).contains("server settings are not saved"));
    store
        .save_server_settings(&sample_server_settings(), None, &opts)
        .unwrap();
    assert!(refused(None).contains("no shared IPv4 address"));
}

#[test]
fn canonical_paths_and_arrays_roundtrip_and_generation_rollback() {
    let tmp = TempStateDir::new();
    let store = StateStore::from_root(tmp.path());
    let opts = MutationOptions::default();

    store
        .save_server_settings(&sample_server_settings(), None, &opts)
        .expect("save server settings");
    assert!(
        tmp.path()
            .join(paths::server_record(ServerRecord::Settings))
            .is_file()
    );

    let ip_entry = ServerIpEntry {
        id: "11111111-1111-4111-8111-111111111111".to_owned(),
        address: "192.0.2.10".to_owned(),
        version: 4,
        prefix_length: 24,
        interface_name: "eth0".to_owned(),
        role: IpRole::Shared,
        owner_kind: IpOwnerKind::Root,
        owner_id: None,
        ptr_hostname: Some("panel.example.com".to_owned()),
        is_primary: true,
        notes: "primary".to_owned(),
        reserved: None,
        public_address: None,
        releasing: None,
    };
    store
        .save_ip_pool(&[ip_entry], &opts)
        .expect("save ip pool");
    let raw_pool: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join(paths::server_record(ServerRecord::IpPool)))
            .expect("read ip-pool.json"),
    )
    .expect("parse ip-pool.json");
    assert!(raw_pool.is_array(), "ip-pool.json must be a JSON array");

    let range = Ipv6Range {
        id: "22222222-2222-4222-8222-222222222222".to_owned(),
        cidr: "2001:db8:1::/48".to_owned(),
        owner_kind: IpOwnerKind::Root,
        owner_id: None,
        notes: "v6".to_owned(),
    };
    store
        .save_ipv6_ranges(&[range], &opts)
        .expect("save ip ranges");
    assert!(!tmp.path().join("ipv6-ranges.json").exists());
    let raw_ranges: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(
            tmp.path()
                .join(paths::server_record(ServerRecord::Ipv6Ranges)),
        )
        .expect("read ip-ranges.json"),
    )
    .expect("parse ip-ranges.json");
    assert!(raw_ranges.is_array(), "ip-ranges.json must be a JSON array");

    let mail_ip = MailIpConfig {
        mode: MailOutboundMode::ServerDefault,
        default_ipv4: Some("192.0.2.10".to_owned()),
        default_ipv6: None,
        default_helo: Some("mail.example.com".to_owned()),
        domain_overrides: Vec::new(),
    };
    store
        .save_mail_ip_config(&mail_ip, &opts)
        .expect("save mail-ips.json");
    assert!(
        tmp.path()
            .join(paths::server_record(ServerRecord::MailIps))
            .is_file()
    );
    assert!(!tmp.path().join("mail-ip-config.json").exists());

    let acl = ResellerAclList {
        name: "standard".to_owned(),
        acl: vec!["create-account".to_owned(), "list-accounts".to_owned()],
    };
    store
        .upsert_reseller_acl_list(&acl, &opts)
        .expect("save acl list");
    assert!(tmp.path().join(paths::acl_list("standard")).is_file());
    assert!(!tmp.path().join("reseller-acls").exists());

    let fl = store
        .create_feature_list(
            &NewFeatureList {
                name: "default".to_owned(),
                owner_id: None,
                disabled: Vec::new(),
            },
            &opts,
        )
        .expect("create feature list");
    let plan = store
        .create_plan(
            &NewPlan {
                name: "starter".to_owned(),
                owner_id: None,
                feature_list_id: fl.id.clone(),
                resources: default_plan_resources(),
                caps: default_plan_caps(),
                dedicated_ip: false,
                shell: ShellAccess::None,
                default_mailbox_quota_mb: Limit::Bounded(1024),
                enforce_bandwidth: None,
                updated_at: None,
                updated_by: None,
            },
            &opts,
        )
        .expect("create plan");

    let (acc, primary) = store
        .create_account(
            &NewAccount {
                username: "alice".to_owned(),
                primary_domain: "alice.example.com".to_owned(),
                plan_id: plan.id.clone(),
                owner_id: None,
                contact_email: "alice@example.com".to_owned(),
                ipv4: Some("192.0.2.10".to_owned()),
                ipv6: None,
                extra_ips: None,
                shell: ShellAccess::None,
                home_base: None,
                php: default_php(),
            },
            &opts,
        )
        .expect("create account");
    assert!(tmp.path().join("accounts/alice/account.json").is_file());
    assert!(
        tmp.path()
            .join("accounts/alice/domains/alice.example.com.json")
            .is_file()
    );
    assert!(!tmp.path().join("domains").exists());

    let addon = store
        .create_domain(
            &NewDomain {
                account_id: acc.id.clone(),
                name: "addon.example.com".to_owned(),
                kind: DomainKind::Addon,
                parent_id: None,
                doc_root: "/home/alice/addon.example.com".to_owned(),
                site_type: SiteType::Php,
                upstream: None,
                redirect: None,
                php: default_php(),
                wildcard: false,
                wildcard_doc_root: None,
                certificate_id: None,
                suspended: false,
                expires_at: None,
                path_quota_mb: Limit::Unlimited,
                index_files: None,
                ipv4: None,
                ipv6: None,
                proxy: None,
                force_https: None,
                site: None,
            },
            &opts,
        )
        .expect("create addon domain");
    assert!(
        tmp.path()
            .join("accounts/alice/domains/addon.example.com.json")
            .is_file()
    );

    store
        .upsert_domain_custom_config(
            &NewDomainCustomConfig {
                domain_id: primary.id.clone(),
                account_id: Some(acc.id.clone()),
                domain_name: Some(primary.name.clone()),
                responses: Default::default(),
                updated_by: Some("user".to_owned()),
                updated_at: None,
            },
            &opts,
        )
        .expect("upsert userdata");
    assert!(
        tmp.path()
            .join(format!("accounts/alice/userdata/{}.json", primary.id))
            .is_file()
    );
    assert!(!tmp.path().join("userdata").exists());

    let su = store
        .create_service_user(
            &NewServiceUser {
                id: None,
                account_id: acc.id.clone(),
                login: "info@alice.example.com".to_owned(),
                password_hash: "{ARGON2ID}$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHQ$hashvalue"
                    .to_owned(),
                services: ServiceUserServices {
                    email: true,
                    ftp: false,
                    webdisk: false,
                },
                mailbox_quota_mb: Limit::Bounded(256),
                ftp_dir: String::new(),
                webdisk_read_only: None,
                ftp_login: None,
            },
            &opts,
        )
        .expect("create service user");
    assert!(
        tmp.path()
            .join(format!("accounts/alice/users/{}.json", su.id))
            .is_file()
    );
    assert!(!tmp.path().join("service-users").exists());

    // An MD5-crypt password opens mail only: FTP and Web Disk wait for a new one.
    let old = |services: ServiceUserServices, hash: &str| ServiceUserPatch {
        services: Some(services),
        password_hash: Some(hash.to_owned()),
        ..Default::default()
    };
    let mail = ServiceUserServices {
        email: true,
        ftp: false,
        webdisk: false,
    };
    let md5 = "{MD5-CRYPT}$1$abcdefgh$0123456789012345678901";
    store
        .update_service_user(&su.id, &old(mail, md5), &opts)
        .expect("a mailbox keeps an MD5-crypt hash");
    for more in [
        ServiceUserServices { ftp: true, ..mail },
        ServiceUserServices {
            webdisk: true,
            ..mail
        },
    ] {
        let refused = store
            .update_service_user(&su.id, &old(more, md5), &opts)
            .unwrap_err();
        assert!(refused.message.contains("set a new password"), "{refused}");
        store
            .update_service_user(&su.id, &old(more, "{SHA512-CRYPT}$6$salt$hash"), &opts)
            .expect("a new password opens them");
    }

    let db = store
        .create_database(&acc.id, "alice_app", &opts)
        .expect("create mariadb database");
    assert!(
        tmp.path()
            .join("accounts/alice/databases/mariadb/alice_app.json")
            .is_file()
    );
    assert!(!tmp.path().join("databases").exists());

    let dbu = store
        .create_database_user(
            &NewDatabaseUser {
                account_id: acc.id.clone(),
                name: "alice_usr".to_owned(),
                auth_string: "*AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_owned(),
                auth_plugin: None,
                initial_grant: Some(xpanel_state::DatabaseGrant {
                    database_id: db.id.clone(),
                    privileges: vec!["SELECT".to_owned()],
                }),
            },
            &opts,
        )
        .expect("create db user");
    assert!(
        tmp.path()
            .join("accounts/alice/databases/mariadb/users/alice_usr.json")
            .is_file()
    );
    assert!(!tmp.path().join("database-users").exists());

    let pgu = store
        .create_postgresql_user(&acc.id, "alice_pg", &sample_scram(), &opts)
        .expect("create pg user");
    assert!(
        tmp.path()
            .join("accounts/alice/databases/postgresql/users/alice_pg.json")
            .is_file()
    );
    let pgdb = store
        .create_postgresql_database(&acc.id, "alice_pgdb", Some(&pgu.name), &opts)
        .expect("create pg db");
    assert!(
        tmp.path()
            .join("accounts/alice/databases/postgresql/alice_pgdb.json")
            .is_file()
    );
    assert!(!tmp.path().join("postgresql").exists());

    // Either engine keeps its snapshot schedule in the database's own record.
    let daily = |keep| {
        Some(SnapshotSchedule {
            every: SnapshotInterval::Daily,
            keep,
        })
    };
    for id in [&db.id, &pgdb.id] {
        let set = |schedule| store.set_snapshot_schedule(id, schedule, &opts);
        assert!(set(daily(0)).is_err() && set(daily(11)).is_err());
        assert_eq!(set(daily(10)).unwrap().snapshot_schedule, daily(10));
    }
    let saved = store.get_postgresql_database(&pgdb.id).unwrap().unwrap();
    assert_eq!(saved.snapshot_schedule, daily(10));
    let saved = store.set_snapshot_schedule(&db.id, None, &opts).unwrap();
    assert_eq!(saved.snapshot_schedule, None);

    let cj1 = store
        .create_cron_job(
            &acc.id,
            "0 * * * *",
            "/usr/bin/true",
            "hourly",
            true,
            Some(60),
            &opts,
        )
        .expect("create cron job 1");
    let cj2 = store
        .create_cron_job(
            &acc.id,
            "0 0 * * *",
            "/usr/bin/false",
            "daily",
            true,
            None,
            &opts,
        )
        .expect("create cron job 2");
    assert!(tmp.path().join("accounts/alice/cron.json").is_file());
    assert!(!tmp.path().join("cron").exists());
    let raw_cron: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join("accounts/alice/cron.json")).expect("read cron.json"),
    )
    .expect("parse cron.json");
    assert_eq!(raw_cron.as_array().map(Vec::len), Some(2));

    store
        .update_cron_job(
            &cj1.id,
            None,
            None,
            Some("updated".to_owned()),
            Some(false),
            None,
            &opts,
        )
        .expect("update cron job");
    assert_eq!(
        store.get_cron_job(&cj1.id).unwrap().unwrap().comment,
        "updated"
    );
    store
        .delete_cron_job(&cj2.id, &opts)
        .expect("delete cron job");
    assert_eq!(store.list_cron_jobs(Some(&acc.id)).unwrap().len(), 1);

    let routing = MailRoutingState {
        forwarders: vec![
            serde_json::json!({ "accountId": acc.id, "sourceAddress": "a@alice.example.com", "destinations": ["b@alice.example.com"] }),
        ],
        domain_forwarders: Vec::new(),
        default_addresses: Vec::new(),
        filters: Vec::new(),
        vacations: vec![
            serde_json::json!({ "mailbox": "info@alice.example.com", "enabled": true }),
        ],
        autoresponders: None,
        mailing_lists: None,
        spam_policies: None,
    };
    store
        .update_mail_routing(&opts, |r| {
            *r = routing.clone();
            Ok(())
        })
        .expect("save mail routing");
    assert!(
        tmp.path()
            .join("accounts/alice/mail/alice.example.com/vacations/info%40alice.example.com.json")
            .is_file()
    );
    assert!(
        tmp.path()
            .join("accounts/alice/mail/alice.example.com/forwarders.json")
            .is_file()
    );
    assert_eq!(store.get_mail_routing().unwrap(), Some(routing.clone()));
    // A new record must name an existing owner; a saved one whose domain is gone is dropped.
    let err = store
        .update_mail_routing(&opts, |r| {
            r.forwarders.push(serde_json::json!({
                "accountId": "99999999-9999-4999-8999-999999999999",
                "sourceAddress": "x@gone.example.com",
            }));
            Ok(())
        })
        .unwrap_err();
    assert_eq!(err.code, xpanel_core::ErrorCode::Validation);
    let stale = tmp
        .path()
        .join("accounts/alice/mail/gone.example.com/vacations/old%40gone.example.com.json");
    fs::create_dir_all(stale.parent().unwrap()).unwrap();
    fs::write(&stale, r#"{"mailbox":"old@gone.example.com"}"#).unwrap();
    store
        .update_mail_routing(&opts, |r| {
            let alice = r
                .vacations
                .iter_mut()
                .find(|v| v["mailbox"] == "info@alice.example.com")
                .expect("alice's vacation");
            alice["enabled"] = serde_json::json!(false);
            Ok(())
        })
        .expect("a change beside a stale record saves");
    assert!(!stale.exists(), "the record of a removed domain is dropped");
    // The archive policy and a mailbox's own settings are not mail routing: a routing change
    // leaves them alone.
    let kept = [
        paths::account_setting("alice", AccountSetting::MailArchive),
        paths::account_mailbox_boxtrapper("alice", "alice.example.com", "info@alice.example.com"),
    ];
    for rel in &kept {
        let path = tmp.path().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{}").unwrap();
    }
    store
        .update_mail_routing(&opts, |r| {
            r.forwarders.clear();
            Ok(())
        })
        .expect("a routing change saves");
    for rel in &kept {
        assert!(tmp.path().join(rel).is_file(), "{rel} stays");
    }

    // A server without a firewall record reads as one with no rules, and a rollback writes that.
    store
        .save_firewall_state(&StoredFirewallState::default(), &opts)
        .expect("save the firewall");

    // Snapshot generation 1
    let gen1 = store.snapshot_generation_u64(1).expect("snapshot gen 1");
    let files = generation_files(tmp.path());
    assert!(files.len() > 12, "{:?}", files.keys());
    assert_eq!(gen1.accounts.len(), 1);
    assert_eq!(gen1.domains.len(), 2);
    assert_eq!(gen1.service_users.len(), 1);
    assert_eq!(gen1.databases.len(), 1);
    assert_eq!(gen1.database_users.len(), 1);
    assert_eq!(gen1.postgresql_databases.as_ref().map(Vec::len), Some(1));
    assert_eq!(gen1.postgresql_users.as_ref().map(Vec::len), Some(1));
    assert_eq!(gen1.cron_jobs.len(), 1);

    // Mutate state: add a second account + owned cert/zone, then delete first account
    let _cert = store
        .upsert_certificate(
            &NewCertificate {
                id: None,
                account_id: Some(acc.id.clone()),
                names: vec!["alice.example.com".to_owned()],
                source: CertificateSource::SelfSigned,
                challenge: None,
                not_before: None,
                not_after: "2030-01-01T00:00:00.000Z".to_owned(),
                auto_renew: false,
                cert_path: "/etc/ssl/alice.crt".to_owned(),
                key_path: "/etc/ssl/alice.key".to_owned(),
                chain_path: None,
                fingerprint_sha256: None,
            },
            &opts,
        )
        .expect("upsert cert");
    store
        .upsert_zone(
            &DnsZoneState {
                id: "33333333-3333-4333-8333-333333333333".to_owned(),
                account_id: Some(acc.id.clone()),
                name: "alice.example.com".to_owned(),
                serial: 1,
                records: vec![DnsRecord {
                    id: "44444444-4444-4444-8444-444444444444".to_owned(),
                    zone: "alice.example.com".to_owned(),
                    name: "@".to_owned(),
                    r#type: DnsRecordType::A,
                    ttl: 3600,
                    content: "192.0.2.10".to_owned(),
                    priority: None,
                }],
                replica: None,
            },
            &opts,
        )
        .expect("upsert zone");

    let (bob, _) = store
        .create_account(
            &NewAccount {
                username: "bob".to_owned(),
                primary_domain: "bob.example.com".to_owned(),
                plan_id: plan.id.clone(),
                owner_id: None,
                contact_email: "bob@example.com".to_owned(),
                ipv4: Some("192.0.2.10".to_owned()),
                ipv6: None,
                extra_ips: None,
                shell: ShellAccess::None,
                home_base: None,
                php: default_php(),
            },
            &opts,
        )
        .expect("create bob");
    assert!(tmp.path().join("accounts/bob/account.json").is_file());
    store
        .save_account_team(&bob.id, &TeamFile::default())
        .expect("save bob's team");

    // Remove what alice holds, one record at a time; the rollback brings each back.
    store
        .delete_postgresql_database(&pgdb.id, &opts)
        .expect("delete pg db");
    store
        .delete_postgresql_user(&pgu.id, &opts)
        .expect("delete pg user");
    store
        .delete_database_user(&dbu.id, &opts)
        .expect("delete db user");
    store.delete_database(&db.id, &opts).expect("delete db");
    store
        .delete_service_user(&su.id, &opts)
        .expect("delete service user");
    store
        .delete_domain(&addon.id, &opts)
        .expect("delete addon domain");
    store.delete_cron_job(&cj1.id, &opts).expect("delete cron");

    store
        .rollback_generation_u64(1, &opts)
        .expect("rollback to gen 1");
    assert!(tmp.path().join("accounts/alice/account.json").is_file());
    assert!(
        tmp.path()
            .join("accounts/alice/domains/addon.example.com.json")
            .is_file()
    );
    assert!(
        tmp.path()
            .join("accounts/alice/databases/mariadb/alice_app.json")
            .is_file()
    );
    assert!(
        tmp.path()
            .join("accounts/alice/databases/mariadb/users/alice_usr.json")
            .is_file()
    );
    assert!(
        tmp.path()
            .join("accounts/alice/databases/postgresql/users/alice_pg.json")
            .is_file()
    );
    assert!(
        tmp.path()
            .join("accounts/alice/databases/postgresql/alice_pgdb.json")
            .is_file()
    );
    assert!(tmp.path().join("accounts/alice/cron.json").is_file());
    assert!(!tmp.path().join("accounts/bob").exists());
    assert_eq!(
        generation_files(tmp.path()),
        files,
        "every record comes back whole"
    );
    let snap_after = store.read_snapshot().expect("read snapshot after rollback");
    assert_eq!(snap_after.checksum, gen1.checksum);
    assert_eq!(snap_after.accounts.len(), 1);
    assert_eq!(snap_after.accounts[0].id, acc.id);
    assert!(store.get_account_by_id(&bob.id).unwrap().is_none());
    // The rollback removed bob with his settings; it leaves those of an account it keeps alone.
    store
        .save_account_team(&acc.id, &TeamFile::default())
        .expect("save alice's team");
    let team = tmp
        .path()
        .join(paths::account_setting("alice", AccountSetting::Team));
    assert!(team.is_file());
    store
        .rollback_generation_u64(1, &opts)
        .expect("rollback to gen 1 again");
    assert!(team.is_file(), "a kept account keeps its settings");

    // Deleting alice removes her folder, certificate and zone. Her system user, files and
    // databases are gone with her, so no rollback brings back her records alone.
    store.delete_account(&acc.id, &opts).expect("delete alice");
    assert!(!tmp.path().join("accounts/alice").exists());
    assert!(store.list_zones(Some(&acc.id)).unwrap().is_empty());
    assert!(store.list_certificates(Some(&acc.id)).unwrap().is_empty());
    let left = generation_files(tmp.path());
    let refused = store.rollback_generation_u64(1, &opts).unwrap_err();
    assert_eq!(
        refused.message,
        "this generation holds a permanently deleted account and cannot be restored"
    );
    assert_eq!(generation_files(tmp.path()), left, "nothing changed");
}

#[test]
fn accounts_dir_ignores_non_dirs_and_enforces_username_match() {
    let tmp = TempStateDir::new();
    let store = StateStore::from_root(tmp.path());
    let opts = MutationOptions::default();
    store
        .save_server_settings(&sample_server_settings(), None, &opts)
        .unwrap();

    let fl = store
        .create_feature_list(
            &NewFeatureList {
                name: "default".to_owned(),
                owner_id: None,
                disabled: Vec::new(),
            },
            &opts,
        )
        .expect("create fl");
    let plan = store
        .create_plan(
            &NewPlan {
                name: "basic".to_owned(),
                owner_id: None,
                feature_list_id: fl.id.clone(),
                resources: default_plan_resources(),
                caps: default_plan_caps(),
                dedicated_ip: false,
                shell: ShellAccess::None,
                default_mailbox_quota_mb: Limit::Bounded(1024),
                enforce_bandwidth: None,
                updated_at: None,
                updated_by: None,
            },
            &opts,
        )
        .expect("create plan");
    let (acc, _) = store
        .create_account(
            &NewAccount {
                username: "charlie".to_owned(),
                primary_domain: "charlie.example.com".to_owned(),
                plan_id: plan.id.clone(),
                owner_id: None,
                contact_email: "charlie@example.com".to_owned(),
                ipv4: Some("192.0.2.10".to_owned()),
                ipv6: None,
                extra_ips: None,
                shell: ShellAccess::None,
                home_base: None,
                php: default_php(),
            },
            &opts,
        )
        .expect("create account");

    // Stray file and .lock directory inside accounts/ must be ignored
    fs::write(tmp.path().join("accounts/stray.json"), "{}").expect("write stray");
    fs::create_dir_all(tmp.path().join("accounts/.lock")).expect("create .lock");
    fs::write(tmp.path().join("accounts/.lock/owner.json"), "{}").expect("write .lock/owner");
    let listed = store.list_stored_accounts(None).expect("list accounts");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].status, AccountStatus::Active);

    // Mismatched directory name vs account.username must fail validation
    let bad_dir = tmp.path().join("accounts/wrongname");
    fs::create_dir_all(&bad_dir).expect("create bad dir");
    fs::write(
        bad_dir.join("account.json"),
        serde_json::to_string_pretty(&acc).unwrap(),
    )
    .expect("write mismatched account");
    let err = store.list_stored_accounts(None).unwrap_err();
    assert!(err.to_string().contains("does not match"));
}

#[test]
fn an_adopted_account_keeps_the_uid_it_was_given() {
    let tmp = TempStateDir::new();
    let store = StateStore::from_root(tmp.path());
    let opts = MutationOptions::default();
    store
        .save_server_settings(&sample_server_settings(), None, &opts)
        .unwrap();
    let fl = store
        .create_feature_list(
            &NewFeatureList {
                name: "default".to_owned(),
                owner_id: None,
                disabled: Vec::new(),
            },
            &opts,
        )
        .expect("create feature list");
    let plan = store
        .create_plan(
            &NewPlan {
                name: "basic".to_owned(),
                owner_id: None,
                feature_list_id: fl.id.clone(),
                resources: default_plan_resources(),
                caps: default_plan_caps(),
                dedicated_ip: false,
                shell: ShellAccess::None,
                default_mailbox_quota_mb: Limit::Bounded(1024),
                enforce_bandwidth: None,
                updated_at: None,
                updated_by: None,
            },
            &opts,
        )
        .expect("create plan");
    let account = |name: &str| NewAccount {
        username: name.to_owned(),
        primary_domain: format!("{name}.example.com"),
        plan_id: plan.id.clone(),
        owner_id: None,
        contact_email: format!("{name}@example.com"),
        ipv4: Some("192.0.2.10".to_owned()),
        ipv6: None,
        extra_ips: None,
        shell: ShellAccess::None,
        home_base: Some("/srv/home".to_owned()),
        php: default_php(),
    };
    // No system user holds this number on a test machine.
    let (adopted, _) = store
        .create_account_with_uid(&account("adopted"), 45_678, &opts)
        .expect("create the adopted account");
    assert_eq!((adopted.uid, adopted.gid), (45_678, 45_678));
    assert_eq!(adopted.home, "/srv/home/adopted");
    let allocator = store.get_uid_allocator().expect("read the allocator");
    assert_eq!(allocator.next_uid, 45_679);
    assert!(
        allocator
            .allocated
            .iter()
            .any(|a| a.uid == 45_678 && a.username == "adopted")
    );
    let refused = store
        .create_account_with_uid(&account("other"), 45_678, &opts)
        .expect_err("the number is the adopted account's");
    assert_eq!(refused.code, xpanel_core::ErrorCode::Conflict);
    assert!(!tmp.path().join("accounts/other").exists());
    let (next, _) = store
        .create_account(&account("next"), &opts)
        .expect("create the next account");
    assert!(next.uid > 45_678, "{}", next.uid);
}

#[test]
fn a_wildcards_folder_lives_only_while_the_wildcard_is_on() {
    let (tmp, store, _) = with_alice_in_the_trash();
    let opts = MutationOptions::default();
    let bob = store.get_account("bob").unwrap().unwrap().id;
    let site = store.get_domain("bob.example.com").unwrap().unwrap();
    let file = tmp.path().join("accounts/bob/domains/bob.example.com.json");
    let saved =
        || -> serde_json::Value { serde_json::from_slice(&fs::read(&file).unwrap()).unwrap() };
    let change = |patch: serde_json::Value| {
        let patch: DomainPatch = serde_json::from_value(patch).unwrap();
        store.update_domain(&site.id, &patch, &opts)
    };
    // A file without the field is read, and a site without a folder of the kind writes none.
    assert_eq!(site.wildcard_doc_root, None);
    assert!(saved().get("wildcardDocRoot").is_none());

    let wild = serde_json::json!({ "wildcardDocRoot": "wild" });
    assert!(change(wild.clone()).is_err(), "the wildcard is off");
    let on = serde_json::json!({ "wildcard": true, "wildcardDocRoot": "wild" });
    let there = change(on).unwrap().wildcard_doc_root;
    assert_eq!(there.as_deref(), Some("/home/bob/wild"));
    assert_eq!(saved()["wildcardDocRoot"], "/home/bob/wild");
    for outside in ["/home/alice/wild", "../alice", ".ssh"] {
        let patch = serde_json::json!({ "wildcardDocRoot": outside });
        assert!(change(patch).is_err(), "{outside}");
    }

    // It follows the home as the site's own folder does.
    store.begin_home_move(&bob, "/home2/bob").unwrap();
    store.end_home_move(&bob, true).unwrap();
    let moved = store.get_domain("bob.example.com").unwrap().unwrap();
    assert_eq!(moved.doc_root, "/home2/bob/public_html");
    assert_eq!(moved.wildcard_doc_root.as_deref(), Some("/home2/bob/wild"));

    // Another change leaves it, null clears it, and so does the wildcard going off.
    let kept = change(serde_json::json!({ "forceHttps": true })).unwrap();
    assert!(kept.wildcard_doc_root.is_some());
    let none = change(serde_json::json!({ "wildcardDocRoot": null })).unwrap();
    assert_eq!((none.wildcard, none.wildcard_doc_root), (true, None));
    change(wild).unwrap();
    let off = change(serde_json::json!({ "wildcard": false })).unwrap();
    assert_eq!((off.wildcard, off.wildcard_doc_root), (false, None));
    assert!(saved().get("wildcardDocRoot").is_none());
}

#[test]
fn feature_list_cutover_keeps_originals_and_changes_each_scope_once() {
    let tmp = TempStateDir::new();
    let store = StateStore::from_root(tmp.path());
    let opts = MutationOptions::default();
    let reseller = store
        .create_reseller(
            &NewReseller {
                id: None,
                username: "res1".to_owned(),
                acl: Vec::new(),
                max_accounts: Limit::Unlimited,
                total_disk_mb: Limit::Unlimited,
                total_bandwidth_mb: Limit::Unlimited,
                oversell: ResellerOversell {
                    disk: false,
                    bandwidth: false,
                },
                nameservers: Vec::new(),
                delegated_ips: Vec::new(),
                package_limits: None,
                shared_ip: None,
                contact_email: None,
                suspended: None,
            },
            &opts,
        )
        .unwrap();
    let mut ids = Vec::new();
    for (scope, owner_id) in [
        (Scope::Server, None),
        (Scope::Reseller("res1"), Some(reseller.id)),
    ] {
        let mut list = store
            .create_feature_list(
                &NewFeatureList {
                    name: "Restricted".into(),
                    owner_id,
                    disabled: Vec::new(),
                },
                &opts,
            )
            .unwrap();
        list.disabled = [
            "filemanager",
            "mysql",
            "mysql-users",
            "SSH Access & Terminal",
            "email_accounts",
            "Forwarder Manager",
            "plugin:store",
            "gitweb",
            "setlang",
        ]
        .map(str::to_owned)
        .to_vec();
        ids.push((paths::feature_list(scope, &list.id), list));
    }
    for (rel, list) in &ids {
        store.write_json(rel, list, 0o600, &opts).unwrap();
    }
    assert_eq!(store.migrate_feature_lists().unwrap(), 2);
    let revision = store.authority().unwrap().revision;
    assert_eq!(store.migrate_feature_lists().unwrap(), 0);
    assert_eq!(store.authority().unwrap().revision, revision);
    for (_, list) in ids {
        assert_eq!(
            store.get_feature_list(&list.id).unwrap().unwrap().disabled,
            [
                "email-accounts",
                "file-manager",
                "forwarders",
                "gitweb",
                "mysql-databases",
                "plugin:store",
                "ssh-access",
                "terminal"
            ]
        );
    }
    let backups = fs::read_dir(tmp.path().join(paths::feature_list_backups_dir()))
        .unwrap()
        .collect::<std::io::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(backups.len(), 1);
    let prior: Vec<xpanel_state::FeatureList> =
        serde_json::from_slice(&fs::read(backups[0].path()).unwrap()).unwrap();
    assert_eq!(prior.len(), 2);
    assert!(
        prior
            .iter()
            .all(|l| l.disabled.contains(&"setlang".to_owned()))
    );
    for key in [
        "filemanager",
        "Forwarder Manager",
        "unknown-control",
        "plugin:",
    ] {
        assert!(xpanel_state::validate::validate_feature_keys(&[key.to_owned()]).is_err());
    }
}

fn web_settings(client_max_body_mb: u64) -> ServerWebSettings {
    serde_json::from_value(serde_json::json!({
        "timeoutSec": 300, "clientMaxBodyMb": client_max_body_mb, "tlsProtocols": ["TLSv1.3"],
        "tlsCiphers": "HIGH", "gzip": { "enabled": true, "level": 1 },
        "directoryIndex": ["index.php"], "rlimitMemMb": null, "rlimitCpuSec": null,
        "includes": { "apachePreMain": "", "apachePreVhost": "", "apachePostVhost": "", "nginxHttp": "" },
    }))
    .unwrap()
}

/// The firewall's file as releases before the one upload limit wrote it.
fn write_firewall(root: &Path, limit: serde_json::Value) {
    fs::create_dir_all(root.join("server")).unwrap();
    let record = serde_json::json!({ "version": 1, "updatedAt": "2026-12-01T00:00:00.000Z",
        "policy": { "requestsPerSecond": 20, "burst": 5, "maxBodyMb": limit, "deniedResponse": 403,
            "denyIps": [], "denyPaths": [], "denyUserAgents": [], "modsecurity": true } });
    fs::write(root.join("server/sec-waf.json"), record.to_string()).unwrap();
}

#[test]
fn the_firewalls_body_limit_becomes_the_web_servers_largest_upload_once() {
    for (limit, saved_web, expected) in [
        (serde_json::json!(64), Some(web_settings(512)), 64),
        (serde_json::json!(64), None, 64),
        (serde_json::Value::Null, Some(web_settings(512)), 10_240),
        (serde_json::json!(40_000), None, 10_240),
    ] {
        let tmp = TempStateDir::new();
        let store = StateStore::from_root(tmp.path());
        let opts = MutationOptions::default();
        // Written as an earlier release did: the server's php.ini still holds the two sizes.
        let mut settings = sample_server_settings();
        settings.web = saved_web.clone();
        store.save_server_settings(&settings, None, &opts).unwrap();
        let rel = paths::server_record(ServerRecord::Settings);
        let mut record: serde_json::Value =
            serde_json::from_slice(&fs::read(tmp.path().join(&rel)).unwrap()).unwrap();
        record["settings"]["phpIni"] = serde_json::json!({ "8.3": {
            "memory_limit": "256M", "upload_max_filesize": "2M", "post_max_size": "8M" } });
        store.write_json(&rel, &record, 0o600, &opts).unwrap();
        write_firewall(tmp.path(), limit.clone());

        assert!(store.migrate_upload_limit(&web_settings(128)).unwrap());
        let after = store.get_server_settings().unwrap().unwrap().settings;
        assert_eq!(after.web.unwrap().client_max_body_mb, expected, "{limit}");
        assert_eq!(
            after.php_ini.unwrap()["8.3"],
            BTreeMap::from([("memory_limit".to_owned(), "256M".to_owned())])
        );
        let firewall = fs::read_to_string(tmp.path().join("server/sec-waf.json")).unwrap();
        assert!(!firewall.contains("maxBodyMb"));
        assert_eq!(store.get_sec_waf().unwrap().unwrap().policy.burst, Some(5));

        // The replaced values stay in a backup, and a later start changes nothing.
        let backups: Vec<_> = fs::read_dir(tmp.path().join("server/upload-limit-backups"))
            .unwrap()
            .collect::<std::io::Result<_>>()
            .unwrap();
        assert_eq!(backups.len(), 1);
        let kept: serde_json::Value =
            serde_json::from_slice(&fs::read(backups[0].path()).unwrap()).unwrap();
        assert_eq!(kept["maxBodyMb"], limit);
        assert_eq!(
            kept["clientMaxBodyMb"],
            serde_json::json!(saved_web.map(|w| w.client_max_body_mb))
        );
        assert_eq!(kept["phpIni"]["8.3"]["post_max_size"], "8M");
        let revision = store.authority().unwrap().revision;
        assert!(!store.migrate_upload_limit(&web_settings(128)).unwrap());
        assert_eq!(store.authority().unwrap().revision, revision);
    }
}

#[test]
fn the_firewalls_body_limit_waits_for_the_server_settings_and_then_moves() {
    let tmp = TempStateDir::new();
    let store = StateStore::from_root(tmp.path());
    write_firewall(tmp.path(), serde_json::json!(64));
    assert!(!store.migrate_upload_limit(&web_settings(128)).unwrap());
    let firewall = fs::read_to_string(tmp.path().join("server/sec-waf.json")).unwrap();
    assert!(firewall.contains("\"maxBodyMb\":64"));
    assert!(store.get_sec_waf().unwrap().is_some(), "still readable");

    store
        .save_server_settings(&sample_server_settings(), None, &MutationOptions::default())
        .unwrap();
    assert!(store.migrate_upload_limit(&web_settings(128)).unwrap());
    let web = store.get_server_settings().unwrap().unwrap().settings.web;
    assert_eq!(web.unwrap().client_max_body_mb, 64);
}

#[test]
fn a_saved_site_isolation_becomes_the_open_basedir_limit_once() {
    let tmp = TempStateDir::new();
    let store = StateStore::from_root(tmp.path());
    let rel = paths::account_domain("alice", "example.com");
    let other = paths::account_domain("alice", "example.net");
    let file = |site: serde_json::Value| serde_json::json!({ "name": "example.com", "site": site });
    let opts = MutationOptions::default();
    let old = file(serde_json::json!({ "isolated": true, "runDirectory": "public" }));
    store.write_json(&rel, &old, 0o600, &opts).unwrap();
    let plain = file(serde_json::Value::Null);
    store.write_json(&other, &plain, 0o600, &opts).unwrap();
    assert_eq!(store.migrate_site_isolation().unwrap(), 1);
    let saved = |rel: &str| -> serde_json::Value {
        serde_json::from_slice(&fs::read(tmp.path().join(rel)).unwrap()).unwrap()
    };
    let site = serde_json::json!({ "openBasedir": true, "runDirectory": "public" });
    assert_eq!(saved(&rel), file(site));
    assert_eq!(saved(&other), plain);
    let revision = store.authority().unwrap().revision;
    assert_eq!(store.migrate_site_isolation().unwrap(), 0);
    assert_eq!(store.authority().unwrap().revision, revision);
}

#[test]
fn the_servers_php_ini_takes_no_upload_size_of_its_own() {
    let tmp = TempStateDir::new();
    let store = StateStore::from_root(tmp.path());
    let mut settings = sample_server_settings();
    settings.php_ini = Some(BTreeMap::from([(
        "8.3".to_owned(),
        BTreeMap::from([("post_max_size".to_owned(), "8M".to_owned())]),
    )]));
    let refused = store
        .save_server_settings(&settings, None, &MutationOptions::default())
        .unwrap_err();
    assert!(refused.message.contains("Web server page"), "{refused:?}");
}

#[test]
fn reads_stage_json_shapes_directly() {
    let tmp = TempStateDir::new();
    let root = tmp.path();
    fs::create_dir_all(root.join(paths::feature_lists_dir(Scope::Server))).unwrap();
    fs::create_dir_all(root.join(paths::plans_dir(Scope::Server))).unwrap();
    fs::create_dir_all(root.join(paths::certificates_dir(Scope::Account("stageuser")))).unwrap();
    fs::create_dir_all(root.join("accounts/stageuser/domains")).unwrap();

    fs::write(
        root.join(paths::server_record(ServerRecord::Settings)),
        serde_json::to_string_pretty(&serde_json::json!({
            "settings": sample_server_settings(),
            "setupCompletedAt": "2026-12-01T00:00:00.000Z",
            "updatedAt": "2026-12-01T00:00:00.000Z"
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        root.join(paths::UID_ALLOCATOR_FILE),
        r#"{"nextUid":20001,"allocated":[{"uid":20000,"username":"stageuser","allocatedAt":"2026-12-01T00:00:00.000Z"}]}"#,
    )
    .unwrap();
    fs::write(
        root.join(paths::server_record(ServerRecord::IpPool)),
        r#"[{"id":"11111111-1111-4111-8111-111111111111","address":"192.0.2.20","version":4,"prefixLength":24,"interfaceName":"eth0","role":"shared","ownerKind":"root","ownerId":null,"ptrHostname":null,"isPrimary":true,"notes":""}]"#,
    )
    .unwrap();
    fs::write(
        root.join(paths::feature_list(Scope::Server, "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa")),
        r#"{"id":"aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa","name":"default","ownerId":null,"disabled":[]}"#,
    )
    .unwrap();
    fs::write(
        root.join(paths::plan(
            Scope::Server,
            "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
        )),
        serde_json::to_string_pretty(&serde_json::json!({
            "id": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
            "name": "starter",
            "ownerId": null,
            "featureListId": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
            "resources": default_plan_resources(),
            "caps": default_plan_caps(),
            "dedicatedIp": false,
            "shell": "none",
            "defaultMailboxQuotaMb": 1024
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("accounts/stageuser/account.json"),
        r#"{"id":"cccccccc-cccc-4ccc-8ccc-cccccccccccc","username":"stageuser","uid":20000,"gid":20000,"home":"/home/stageuser","primaryDomain":"stage.example.com","planId":"bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb","ownerId":null,"status":"active","suspendReason":null,"suspendedAt":null,"contactEmail":"stage@example.com","ipv4":"192.0.2.20","shell":"none","createdAt":"2026-12-01T00:00:00.000Z"}"#,
    )
    .unwrap();
    fs::write(
        root.join("accounts/stageuser/domains/stage.example.com.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "id": "dddddddd-dddd-4ddd-8ddd-dddddddddddd",
            "accountId": "cccccccc-cccc-4ccc-8ccc-cccccccccccc",
            "name": "stage.example.com",
            "kind": "primary",
            "parentId": null,
            "docRoot": "/home/stageuser/public_html",
            "siteType": "php",
            "upstream": null,
            "redirect": null,
            "php": default_php(),
            "wildcard": false,
            "certificateId": null,
            "suspended": false,
            "expiresAt": null,
            "pathQuotaMb": "unlimited"
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        root.join(paths::certificate(
            Scope::Account("stageuser"),
            "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee",
        )),
        serde_json::to_string_pretty(&serde_json::json!({
            "id": "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee",
            "accountId": "cccccccc-cccc-4ccc-8ccc-cccccccccccc",
            "names": ["stage.example.com"],
            "source": "acme",
            "challenge": "http-01",
            "notBefore": null,
            "notAfter": "2030-01-01T00:00:00.000Z",
            "autoRenew": true,
            "certPath": "/etc/ssl/stage.crt",
            "keyPath": "/etc/ssl/stage.key",
            "chainPath": null,
            "fingerprintSha256": null,
            "lastError": null,
            "renewedAt": null
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        root.join(paths::certificate(
            Scope::Account("stageuser"),
            "ffffffff-ffff-4fff-8fff-ffffffffffff",
        )),
        serde_json::to_string_pretty(&serde_json::json!({
            "id": "ffffffff-ffff-4fff-8fff-ffffffffffff",
            "accountId": "cccccccc-cccc-4ccc-8ccc-cccccccccccc",
            "names": ["*.stage.example.com"],
            "source": "acme",
            "challenge": "dns-01",
            "notBefore": null,
            "notAfter": "2030-01-01T00:00:00.000Z",
            "autoRenew": true,
            "certPath": "/etc/ssl/stage-wild.crt",
            "keyPath": "/etc/ssl/stage-wild.key",
            "chainPath": null,
            "fingerprintSha256": null,
            "lastError": null,
            "renewedAt": null
        }))
        .unwrap(),
    )
    .unwrap();

    let store = StateStore::from_root(root);
    let snap = store.read_snapshot().expect("read stage snapshot");
    assert_eq!(snap.accounts.len(), 1);
    assert_eq!(snap.accounts[0].username, "stageuser");
    assert_eq!(snap.domains.len(), 1);
    assert_eq!(snap.certificates.len(), 2);
    assert_eq!(snap.certificates[0].challenge, Some(AcmeChallenge::Http01));
    assert_eq!(snap.certificates[1].challenge, Some(AcmeChallenge::Dns01));
    assert_eq!(
        serde_json::to_string(&AcmeChallenge::Http01).unwrap(),
        "\"http-01\""
    );
    assert_eq!(
        serde_json::to_string(&AcmeChallenge::Dns01).unwrap(),
        "\"dns-01\""
    );
    assert_eq!(
        serde_json::from_str::<GenerationStatus>("\"rolled_back\"").unwrap(),
        GenerationStatus::RolledBack
    );
    assert_eq!(
        serde_json::to_string(&GenerationStatus::RolledBack).unwrap(),
        "\"rolled_back\""
    );
    assert_eq!(snap.ip_pool.as_ref().map(Vec::len), Some(1));
    assert_eq!(snap.uid_allocator.next_uid, 20_001);
}

/// The agent writes generation files in its own snapshot shape (plans without `dedicatedIp`,
/// for one); the mail routing they carried must still be readable.
#[test]
fn generation_mail_routing_reads_an_agent_written_snapshot() {
    let tmp = TempStateDir::new();
    let store = StateStore::from_root(tmp.path());
    fs::create_dir_all(tmp.path().join("generations")).unwrap();
    fs::write(
        tmp.path().join("generations/7.json"),
        serde_json::json!({
            "revision": 3,
            "plans": [{ "id": "p1", "name": "Standard", "shell": "jailed" }],
            "mailRouting": {
                "forwarders": [], "domainForwarders": [], "defaultAddresses": [], "filters": [],
                "vacations": [{ "mailbox": "box@a.test", "enabled": true }],
            },
        })
        .to_string(),
    )
    .unwrap();
    let routing = store.read_generation_mail_routing(7).unwrap().unwrap();
    assert_eq!(routing.vacations.len(), 1);
    assert!(store.read_generation_mail_routing(8).unwrap().is_none());
    fs::write(tmp.path().join("generations/9.json"), r#"{"plans":[]}"#).unwrap();
    assert!(
        store
            .read_generation_mail_routing(9)
            .unwrap()
            .unwrap()
            .vacations
            .is_empty()
    );
}

fn zone(id: &str, account_id: Option<&str>, name: &str) -> DnsZoneState {
    DnsZoneState {
        id: id.to_owned(),
        account_id: account_id.map(str::to_owned),
        name: name.to_owned(),
        serial: 1,
        records: Vec::new(),
        replica: None,
    }
}

#[test]
fn records_live_in_the_scope_of_their_owner_and_go_with_it() {
    let tmp = TempStateDir::new();
    let store = StateStore::from_root(tmp.path());
    let opts = MutationOptions::default();
    store
        .save_server_settings(&sample_server_settings(), None, &opts)
        .unwrap();
    let root = tmp.path();

    let reseller = store
        .create_reseller(
            &NewReseller {
                id: None,
                username: "res1".to_owned(),
                acl: Vec::new(),
                max_accounts: Limit::Unlimited,
                total_disk_mb: Limit::Unlimited,
                total_bandwidth_mb: Limit::Unlimited,
                oversell: ResellerOversell {
                    disk: false,
                    bandwidth: false,
                },
                nameservers: Vec::new(),
                delegated_ips: Vec::new(),
                package_limits: None,
                shared_ip: None,
                contact_email: None,
                suspended: None,
            },
            &opts,
        )
        .expect("create reseller");
    assert!(root.join(paths::reseller_file("res1")).is_file());

    let new_list = |owner: Option<&str>| NewFeatureList {
        name: "standard".to_owned(),
        owner_id: owner.map(str::to_owned),
        disabled: Vec::new(),
    };
    let root_list = store.create_feature_list(&new_list(None), &opts).unwrap();
    let res_list = store
        .create_feature_list(&new_list(Some(&reseller.id)), &opts)
        .unwrap();
    let new_plan = |owner: Option<&str>, list: &str| NewPlan {
        name: "starter".to_owned(),
        owner_id: owner.map(str::to_owned),
        feature_list_id: list.to_owned(),
        resources: default_plan_resources(),
        caps: default_plan_caps(),
        dedicated_ip: false,
        shell: ShellAccess::None,
        default_mailbox_quota_mb: Limit::Bounded(1024),
        enforce_bandwidth: None,
        updated_at: None,
        updated_by: None,
    };
    let root_plan = store
        .create_plan(&new_plan(None, &root_list.id), &opts)
        .unwrap();
    let res_plan = store
        .create_plan(&new_plan(Some(&reseller.id), &res_list.id), &opts)
        .unwrap();
    for rel in [
        paths::feature_list(Scope::Server, &root_list.id),
        paths::feature_list(Scope::Reseller("res1"), &res_list.id),
        paths::plan(Scope::Server, &root_plan.id),
        paths::plan(Scope::Reseller("res1"), &res_plan.id),
    ] {
        assert!(root.join(&rel).is_file(), "{rel}");
    }
    assert_eq!(store.list_plans(None).unwrap().len(), 2);
    assert_eq!(
        store.list_plans(Some(Some(&reseller.id))).unwrap()[0].id,
        res_plan.id
    );
    assert_eq!(
        store.list_feature_lists(Some(None)).unwrap()[0].id,
        root_list.id
    );

    // A zone moves with its owner; the old file goes in the same write.
    let (acc, _) = store
        .create_account(
            &NewAccount {
                username: "alice".to_owned(),
                primary_domain: "alice.example.com".to_owned(),
                plan_id: root_plan.id.clone(),
                owner_id: None,
                contact_email: "alice@example.com".to_owned(),
                ipv4: Some("192.0.2.10".to_owned()),
                ipv6: None,
                extra_ips: None,
                shell: ShellAccess::None,
                home_base: None,
                php: default_php(),
            },
            &opts,
        )
        .expect("create account");
    let zone_id = "55555555-5555-4555-8555-555555555555";
    let owned = paths::zone(Scope::Account("alice"), "alice.example.com");
    let unowned = paths::zone(Scope::Server, "alice.example.com");
    store
        .upsert_zone(&zone(zone_id, Some(&acc.id), "alice.example.com"), &opts)
        .unwrap();
    assert!(root.join(&owned).is_file() && !root.join(&unowned).exists());
    store
        .upsert_zone(&zone(zone_id, None, "alice.example.com"), &opts)
        .unwrap();
    assert!(root.join(&unowned).is_file() && !root.join(&owned).exists());
    assert_eq!(
        store
            .get_zone("alice.example.com")
            .unwrap()
            .unwrap()
            .account_id,
        None
    );

    // Preferences sit with their owner and go with its folder.
    let account_pref = paths::preference(Scope::Account("alice"), Preference::Ui, "u1");
    let reseller_pref = paths::preference(Scope::Reseller("res1"), Preference::Admin, &reseller.id);
    store
        .write_setting_json(
            &account_pref,
            &serde_json::json!({ "uiTheme": "default" }),
            0o600,
        )
        .unwrap();
    store
        .write_setting_json(
            &reseller_pref,
            &serde_json::json!({ "theme": "dark" }),
            0o600,
        )
        .unwrap();
    store
        .delete_account(&acc.id, &opts)
        .expect("delete account");
    assert!(!root.join(paths::account_dir("alice")).exists());

    // A reseller that still owns a plan stays; once it owns none, its folder goes whole.
    assert!(store.delete_reseller(&reseller.id, &opts).is_err());
    store.delete_plan(&res_plan.id, &opts).unwrap();
    // It owns its own account, which goes to root; another account of it would stop this.
    let own = |name: &str| NewAccount {
        username: name.to_owned(),
        primary_domain: format!("{name}.example.com"),
        plan_id: root_plan.id.clone(),
        owner_id: Some(reseller.id.clone()),
        contact_email: "res1@example.com".to_owned(),
        ipv4: Some("192.0.2.10".to_owned()),
        ipv6: None,
        extra_ips: None,
        shell: ShellAccess::None,
        home_base: None,
        php: default_php(),
    };
    store.create_account(&own("res1"), &opts).unwrap();
    let (other, _) = store.create_account(&own("bob"), &opts).unwrap();
    let refused = store.delete_reseller(&reseller.id, &opts).unwrap_err();
    assert!(refused.to_string().contains("hosting accounts: bob"));
    store.delete_account(&other.id, &opts).unwrap();
    store
        .delete_reseller(&reseller.id, &opts)
        .expect("delete reseller");
    assert!(!root.join(paths::reseller_dir("res1")).exists());
    let accounts = store.list_stored_accounts(None).unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(
        (accounts[0].username.as_str(), &accounts[0].owner_id),
        ("res1", &None)
    );
    assert!(
        root.join(paths::plan(Scope::Server, &root_plan.id))
            .is_file()
    );
}

#[test]
fn a_kept_database_name_stays_as_written_outside_other_accounts_names() {
    let tmp = TempStateDir::new();
    let store = StateStore::from_root(tmp.path());
    let opts = MutationOptions::default();
    store
        .save_server_settings(&sample_server_settings(), None, &opts)
        .unwrap();
    let list = store
        .create_feature_list(
            &NewFeatureList {
                name: "default".to_owned(),
                owner_id: None,
                disabled: Vec::new(),
            },
            &opts,
        )
        .unwrap();
    let plan = store
        .create_plan(
            &NewPlan {
                name: "starter".to_owned(),
                owner_id: None,
                feature_list_id: list.id.clone(),
                resources: default_plan_resources(),
                caps: default_plan_caps(),
                dedicated_ip: false,
                shell: ShellAccess::None,
                default_mailbox_quota_mb: Limit::Bounded(1024),
                enforce_bandwidth: None,
                updated_at: None,
                updated_by: None,
            },
            &opts,
        )
        .unwrap();
    let try_account = |username: &str| {
        store
            .create_account(
                &NewAccount {
                    username: username.to_owned(),
                    primary_domain: format!("{username}.example.com"),
                    plan_id: plan.id.clone(),
                    owner_id: None,
                    contact_email: format!("{username}@example.com"),
                    ipv4: Some("192.0.2.10".to_owned()),
                    ipv6: None,
                    extra_ips: None,
                    shell: ShellAccess::None,
                    home_base: None,
                    php: default_php(),
                },
                &opts,
            )
            .map(|(account, _)| account)
    };
    let account = |username: &str| try_account(username).unwrap();
    let (alice, bob) = (account("alice"), account("bob"));

    // The panel's own names carry the prefix; a name from a source is held as it was written.
    assert!(
        store
            .create_database(&alice.id, "wordpress", &opts)
            .is_err()
    );
    let kept = store.keep_database(&alice.id, "psrc1_Shop", &opts).unwrap();
    assert!(
        tmp.path()
            .join("accounts/alice/databases/mariadb/psrc1_Shop.json")
            .is_file()
    );
    assert_eq!(
        store.list_databases(Some(&alice.id)).unwrap()[0].name,
        "psrc1_Shop"
    );
    store.keep_database(&alice.id, "alice_own", &opts).unwrap();
    // One name is one database on the server, whoever asks and however it is made.
    for (who, name) in [(&bob.id, "psrc1_Shop"), (&alice.id, "psrc1_Shop")] {
        let err = store.keep_database(who, name, &opts).unwrap_err();
        assert_eq!(err.code, xpanel_core::ErrorCode::Conflict, "{name}");
    }
    // Another account's username and its `<username>_` names are that account's alone.
    for name in ["bob", "bob_shop", "mysql", "shop..db", "_x"] {
        assert!(
            store.keep_database(&alice.id, name, &opts).is_err(),
            "{name}"
        );
    }
    store.keep_database(&bob.id, "bob_shop", &opts).unwrap();
    // A dash or a dot stays in a name, as the source's sites write it.
    store
        .keep_database(&alice.id, "shop-db.old", &opts)
        .unwrap();
    // Capitals make no other name: not beside a saved name, and not beside an account.
    for (who, name) in [
        (&alice.id, "PSRC1_shop"),
        (&alice.id, "Bob_Shop"),
        (&alice.id, "BOB"),
        (&bob.id, "Alice_new"),
    ] {
        assert!(store.keep_database(who, name, &opts).is_err(), "{name}");
    }
    assert!(store.create_database(&bob.id, "bob_SHOP", &opts).is_err());
    // A default MariaDB opens `test` and `test_...` to everyone, and no account may take the
    // head of the others: such a name is the panel's to prefix.
    for name in ["test", "Test_shop", "xpanel_data", "root_db"] {
        let err = store.keep_database(&alice.id, name, &opts).unwrap_err();
        assert!(
            err.message.contains("rename it to start with alice_"),
            "{name}: {}",
            err.message
        );
    }
    // `<username>_...` would be a new account's names, so a username that is the head of a
    // name another account holds is not free.
    let taken = try_account("psrc1").unwrap_err();
    assert_eq!(taken.code, xpanel_core::ErrorCode::Conflict);
    assert!(taken.message.contains("psrc1_Shop"), "{}", taken.message);

    let user = |account_id: &str, name: &str| NewDatabaseUser {
        account_id: account_id.to_owned(),
        name: name.to_owned(),
        auth_string: "*AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_owned(),
        auth_plugin: None,
        initial_grant: None,
    };
    let kept_user = store
        .keep_database_user(&user(&alice.id, "psrc1_shopuser"), &opts)
        .unwrap();
    assert_eq!(kept_user.name, "psrc1_shopuser");
    assert!(
        tmp.path()
            .join("accounts/alice/databases/mariadb/users/psrc1_shopuser.json")
            .is_file()
    );
    assert_eq!(
        store
            .create_database_user(&user(&alice.id, "wp"), &opts)
            .unwrap()
            .name,
        "alice_wp"
    );
    for (who, name) in [
        (&bob.id, "psrc1_shopuser"),
        (&alice.id, "root"),
        (&alice.id, "bob_app"),
        (&alice.id, "BOB_app"),
        (&alice.id, "PSRC1_ShopUser"),
        (&alice.id, "test_user"),
        (&alice.id, "event_scheduler"),
        (&alice.id, "xpsso-0000001800-0a0a"),
    ] {
        assert!(
            store.keep_database_user(&user(who, name), &opts).is_err(),
            "{name}"
        );
    }
    assert_eq!(store.list_database_users(Some(&alice.id)).unwrap().len(), 2);

    // No new user takes the event scheduler's name; one saved before that rule still reads,
    // and so does every user beside it.
    let event = account("event");
    assert!(
        store
            .create_database_user(&user(&event.id, "scheduler"), &opts)
            .is_err()
    );
    store
        .create_database_user(&user(&event.id, "app"), &opts)
        .unwrap();
    let users = tmp.path().join("accounts/event/databases/mariadb/users");
    let saved = fs::read_to_string(users.join("event_app.json")).unwrap();
    fs::write(
        users.join("event_scheduler.json"),
        saved.replace("event_app", "event_scheduler"),
    )
    .unwrap();
    let names: Vec<String> = store
        .list_database_users(Some(&event.id))
        .unwrap()
        .into_iter()
        .map(|u| u.name)
        .collect();
    assert_eq!(names, ["event_app", "event_scheduler"]);

    // A rename is the panel's: the new name carries the prefix.
    assert!(store.rename_database(&kept.id, "shop2", &opts).is_err());
    let weekly = Some(SnapshotSchedule {
        every: SnapshotInterval::Weekly,
        keep: 4,
    });
    store
        .set_snapshot_schedule(&kept.id, weekly, &opts)
        .unwrap();
    let renamed = store
        .rename_database(&kept.id, "alice_shop", &opts)
        .unwrap();
    assert_eq!(
        (renamed.name.as_str(), renamed.snapshot_schedule),
        ("alice_shop", weekly)
    );
    // Capitals make no other name, its own included: the host could not drop the old copy
    // beside a saved name that differs from it only in them.
    for name in ["alice_Shop", "alice_OWN"] {
        let err = store.rename_database(&kept.id, name, &opts).unwrap_err();
        assert_eq!(err.code, xpanel_core::ErrorCode::Conflict, "{name}");
    }
}

/// Two accounts on one plan, alice with one of everything an account owns, then in the Trash.
fn with_alice_in_the_trash() -> (TempStateDir, StateStore, String) {
    let tmp = TempStateDir::new();
    let store = StateStore::from_root(tmp.path());
    let opts = MutationOptions::default();
    store
        .save_server_settings(&sample_server_settings(), None, &opts)
        .unwrap();
    let list = store
        .create_feature_list(
            &NewFeatureList {
                name: "default".to_owned(),
                owner_id: None,
                disabled: Vec::new(),
            },
            &opts,
        )
        .unwrap();
    let plan = store
        .create_plan(
            &NewPlan {
                name: "Starter".to_owned(),
                owner_id: None,
                feature_list_id: list.id,
                resources: default_plan_resources(),
                caps: default_plan_caps(),
                dedicated_ip: false,
                shell: ShellAccess::None,
                default_mailbox_quota_mb: Limit::Bounded(1024),
                enforce_bandwidth: None,
                updated_at: None,
                updated_by: None,
            },
            &opts,
        )
        .unwrap();
    for username in ["alice", "bob"] {
        store
            .create_account(&new_account(username, &plan.id), &opts)
            .unwrap();
    }
    let alice = store.get_account("alice").unwrap().unwrap().id;
    store
        .create_service_user(
            &NewServiceUser {
                id: None,
                account_id: alice.clone(),
                login: "info@alice.example.com".to_owned(),
                password_hash: "{ARGON2ID}$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHQ$hashvalue"
                    .to_owned(),
                services: ServiceUserServices {
                    email: true,
                    ftp: false,
                    webdisk: false,
                },
                mailbox_quota_mb: Limit::Bounded(256),
                ftp_dir: String::new(),
                webdisk_read_only: None,
                ftp_login: None,
            },
            &opts,
        )
        .unwrap();
    store.create_database(&alice, "alice_app", &opts).unwrap();
    store
        .create_database_user(
            &NewDatabaseUser {
                account_id: alice.clone(),
                name: "alice_usr".to_owned(),
                auth_string: "*AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_owned(),
                auth_plugin: None,
                initial_grant: None,
            },
            &opts,
        )
        .unwrap();
    store
        .create_postgresql_user(&alice, "alice_pg", &sample_scram(), &opts)
        .unwrap();
    store
        .create_cron_job(&alice, "0 * * * *", "true", "", true, None, &opts)
        .unwrap();
    store
        .upsert_zone(
            &zone(
                "55555555-5555-4555-8555-555555555555",
                Some(&alice),
                "alice.example.com",
            ),
            &opts,
        )
        .unwrap();
    store
        .upsert_certificate(
            &NewCertificate {
                id: None,
                account_id: Some(alice.clone()),
                names: vec!["alice.example.com".to_owned()],
                source: CertificateSource::SelfSigned,
                challenge: None,
                not_before: None,
                not_after: "2030-01-01T00:00:00.000Z".to_owned(),
                auto_renew: false,
                cert_path: "/etc/ssl/alice.crt".to_owned(),
                key_path: "/etc/ssl/alice.key".to_owned(),
                chain_path: None,
                fingerprint_sha256: None,
            },
            &opts,
        )
        .unwrap();
    store
        .update_mail_routing(&opts, |r| {
            r.forwarders.push(serde_json::json!({
                "accountId": alice, "sourceAddress": "sales@alice.example.com",
            }));
            Ok(())
        })
        .unwrap();
    let revision = store.authority().unwrap().revision;
    store
        .set_account_trash(
            &alice,
            false,
            &MutationOptions {
                expected_revision: Some(revision),
                ..MutationOptions::default()
            },
        )
        .unwrap();
    (tmp, store, alice)
}

fn new_account(username: &str, plan_id: &str) -> NewAccount {
    NewAccount {
        username: username.to_owned(),
        primary_domain: format!("{username}.example.com"),
        plan_id: plan_id.to_owned(),
        owner_id: None,
        contact_email: format!("{username}@example.com"),
        ipv4: Some("192.0.2.10".to_owned()),
        ipv6: None,
        extra_ips: None,
        shell: ShellAccess::None,
        home_base: None,
        php: default_php(),
    }
}

#[test]
fn a_second_ftp_name_signs_in_to_one_login_of_the_server() {
    let (_tmp, store, _alice) = with_alice_in_the_trash();
    let opts = MutationOptions::default();
    let bob = store.get_account("bob").unwrap().unwrap().id;
    let make = |local: &str, name: Option<&str>| {
        store.create_service_user(
            &NewServiceUser {
                id: None,
                account_id: bob.clone(),
                login: format!("{local}@bob.example.com"),
                password_hash: format!("{{SHA512-CRYPT}}$6$salt${}", "a".repeat(86)),
                services: ServiceUserServices {
                    email: false,
                    ftp: true,
                    webdisk: false,
                },
                mailbox_quota_mb: Limit::Bounded(256),
                ftp_dir: String::new(),
                webdisk_read_only: None,
                ftp_login: name.map(str::to_owned),
            },
            &opts,
        )
    };
    let refused = |name: &str| {
        let e = make("up", Some(name)).unwrap_err();
        assert_eq!(e.detail["field"], "ftpLogin", "{name}: {}", e.message);
        e.message
    };
    let own = make("bob", Some("bob")).unwrap();
    // Another login's name in any capitals, and the name of another account, in the Trash too.
    for name in ["BOB", "alice"] {
        assert!(refused(name).contains(&format!("\"{name}\" belongs to another login here")));
    }
    for name in ["root", "www-data", "Mysql"] {
        assert!(refused(name).ends_with("is reserved"), "{name}");
    }
    for name in [
        "",
        "a:b",
        "a@bob.example.com",
        "-a",
        "a b",
        "a\nb",
        "\u{e9}",
    ] {
        assert!(refused(name).starts_with("invalid FTP name"), "{name:?}");
    }
    // The plan allows five FTP accounts, and the account's own login is none of them.
    for n in 0..5 {
        make(&format!("u{n}"), Some(&format!("bob_u{n}"))).unwrap();
    }
    assert_eq!(
        make("u5", None).unwrap_err().code,
        xpanel_core::ErrorCode::LimitExceeded
    );
    let held = |id: &str| store.get_service_user(id).unwrap().unwrap().ftp_login;
    assert_eq!(held(&own.id).as_deref(), Some("bob"));
    let taken = store
        .get_service_user_by_login("u0@bob.example.com")
        .unwrap()
        .unwrap();
    let patch = ServiceUserPatch {
        remove_ftp_login: true,
        ..ServiceUserPatch::default()
    };
    store.update_service_user(&taken.id, &patch, &opts).unwrap();
    assert_eq!(held(&taken.id), None);
    store.delete_service_user(&taken.id, &opts).unwrap();
    make("again", Some("bob_u0")).unwrap();
}

#[test]
fn the_live_view_leaves_out_an_account_in_the_trash_with_everything_it_owns() {
    let (_tmp, store, alice) = with_alice_in_the_trash();
    let live = store.live();
    // The same readers, whole and live: what the Trash holds is in the first count only.
    let counts = |s: &StateStore| {
        [
            s.list_stored_accounts(None).unwrap().len(),
            s.list_domains(None).unwrap().len(),
            s.list_zones(None).unwrap().len(),
            s.list_certificates(None).unwrap().len(),
            s.list_databases(None).unwrap().len(),
            s.list_database_users(None).unwrap().len(),
            s.list_postgresql_users(None).unwrap().len(),
            s.list_service_users(None).unwrap().len(),
            s.list_cron_jobs(None).unwrap().len(),
            s.get_mail_routing()
                .unwrap()
                .map_or(0, |r| r.forwarders.len()),
        ]
    };
    assert_eq!(counts(&store), [2, 2, 1, 1, 1, 1, 1, 1, 1, 1]);
    assert_eq!(counts(&live), [1, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
    let snapshot = live.read_snapshot().unwrap();
    assert_eq!(snapshot.accounts[0].username, "bob");
    assert_eq!((snapshot.domains.len(), snapshot.zones.len()), (1, 0));
    assert!(live.get_account("alice").unwrap().is_none());
    assert!(live.get_account_by_id(&alice).unwrap().is_none());
    assert!(live.get_domain("alice.example.com").unwrap().is_none());
    assert!(live.get_zone("alice.example.com").unwrap().is_none());
    // A change must see the names the Trash holds, so the view saves nothing.
    assert!(
        live.create_account(
            &new_account("carol", &snapshot.plans[0].id),
            &MutationOptions::default()
        )
        .is_err()
    );
    assert!(store.get_account("carol").unwrap().is_none());
}

#[test]
fn names_held_in_the_trash_are_refused_by_name_until_the_account_is_purged() {
    let (tmp, store, alice) = with_alice_in_the_trash();
    let opts = MutationOptions::default();
    let bob = store.get_account("bob").unwrap().unwrap();
    let plan = bob.plan_id.clone();
    let message = |e: xpanel_core::XpanelError| {
        assert_eq!(e.code, xpanel_core::ErrorCode::Conflict);
        e.message
    };
    let taken = |username: &str, domain: &str| {
        let mut input = new_account(username, &plan);
        input.primary_domain = domain.to_owned();
        message(store.create_account(&input, &opts).unwrap_err())
    };
    assert!(taken("alice", "new.example.com").contains("\"alice\" is in the Trash"));
    assert!(taken("carol", "alice.example.com").contains("an account in the Trash"));
    assert!(taken("carol", "bob.example.com").ends_with("already exists"));

    // Bob still uses the plan, so he is named; once he is gone, only the Trash holds it.
    let used = message(store.delete_plan(&plan, &opts).unwrap_err());
    assert!(used.contains("\"Starter\"") && used.ends_with("accounts: bob"));
    // The purge takes only an account in the Trash, and nothing else removes one there.
    assert!(store.purge_account(&bob.id, &opts).is_err());
    assert!(store.delete_account(&alice, &opts).is_err());
    store.delete_account(&bob.id, &opts).unwrap();
    let held = message(store.delete_plan(&plan, &opts).unwrap_err());
    assert!(held.contains("\"Starter\"") && held.contains("in the Trash: alice;"));
    assert!(!held.contains(&plan) && !held.contains(&alice), "{held}");

    // A restore the host has not confirmed is finished first.
    let revision = MutationOptions {
        expected_revision: Some(store.authority().unwrap().revision),
        ..MutationOptions::default()
    };
    store.set_account_trash(&alice, true, &revision).unwrap();
    assert!(store.purge_account(&alice, &opts).is_err());
    store
        .finish_account_restore(&alice, revision.expected_revision.unwrap(), false)
        .unwrap();

    let old_uid = store.get_account("alice").unwrap().unwrap().uid;
    store.purge_account(&alice, &opts).unwrap();
    assert!(!tmp.path().join("accounts/alice").exists());
    // Both deletions stay on record for the generations that hold the accounts.
    let mut removed = xpanel_state::removed_accounts(tmp.path()).unwrap();
    assert!(removed.remove(&alice) && removed.remove(&bob.id) && removed.is_empty());
    store
        .create_account(&new_account("alice", &plan), &opts)
        .unwrap();
    let again = store.get_account("alice").unwrap().unwrap();
    assert!(again.trash.is_none() && again.uid != old_uid);
}

/// Bob's only site, with a way to change it, to read its file and to write one into it.
fn bobs_site() -> (TempStateDir, StateStore, PathBuf) {
    let (tmp, store, _) = with_alice_in_the_trash();
    let file = tmp.path().join("accounts/bob/domains/bob.example.com.json");
    (tmp, store, file)
}

fn change_bobs_site(
    store: &StateStore,
    patch: serde_json::Value,
) -> xpanel_core::Result<xpanel_state::Domain> {
    let site = store.get_domain("bob.example.com").unwrap().unwrap();
    let patch: DomainPatch = serde_json::from_value(patch).unwrap();
    store.update_domain(&site.id, &patch, &MutationOptions::default())
}

#[test]
fn a_site_value_its_web_configuration_cannot_hold_is_refused_and_named() {
    let (_tmp, store, _) = bobs_site();
    let rule = |name: &str, directory: &str| {
        serde_json::json!({ "site": { "denyRules": [
            { "name": name, "directory": directory, "extensions": ["php"] },
        ] } })
    };
    let proxy = |upstream: &str| serde_json::json!({ "siteType": "proxy", "upstream": upstream });
    let traffic = |t: serde_json::Value| serde_json::json!({ "site": { "traffic": t } });
    for (patch, field) in [
        (rule("block php", "/uploads"), "denyRules"),
        (rule("php", "uploads"), "denyRules"),
        (rule("php", "/uploads/"), "denyRules"),
        (traffic(serde_json::json!({})), "traffic"),
        (
            traffic(serde_json::json!({ "siteConnections": 0 })),
            "traffic",
        ),
        (
            traffic(serde_json::json!({ "ipConnections": 4_294_967_297u64 })),
            "traffic",
        ),
        (
            serde_json::json!({ "site": { "runDirectory": "../alice" } }),
            "runDirectory",
        ),
        (
            serde_json::json!({ "site": { "stoppedMessage": "one\ntwo" } }),
            "stoppedMessage",
        ),
        (
            serde_json::json!({ "site": { "expiryReminder": { "address": "nobody", "days": 7 } } }),
            "expiryReminder",
        ),
        (
            serde_json::json!({ "indexFiles": ["../index.php"] }),
            "indexFiles",
        ),
        (
            serde_json::json!({ "redirect": { "to": "ftp://example.org", "code": 301 } }),
            "redirect",
        ),
        (
            serde_json::json!({ "siteType": "proxy", "upstream": "http://127.0.0.1:3000", "proxy": {
                "websocket": true, "hostHeader": "visitor",
                "headers": [{ "name": "X A", "value": "1" }],
            } }),
            "proxy",
        ),
        (proxy("http://127.0.0.1:12083"), "upstream"),
        (proxy("http://127.0.0.1:3306"), "upstream"),
        (proxy("http://localhost:8080"), "upstream"),
        (proxy("http://169.254.169.254:80"), "upstream"),
    ] {
        let refused = change_bobs_site(&store, patch.clone()).expect_err(&patch.to_string());
        assert_eq!(refused.detail["field"], field, "{patch}: {refused}");
    }
    let site = store.get_domain("bob.example.com").unwrap().unwrap();
    assert_eq!((site.site, site.upstream), (None, None), "nothing is saved");
    change_bobs_site(&store, rule("block-php", "/uploads")).unwrap();
    change_bobs_site(&store, proxy("http://127.0.0.1:3000")).unwrap();
}

#[test]
fn a_site_that_already_holds_such_a_value_is_read_and_changed_one_value_at_a_time() {
    let (tmp, store, file) = bobs_site();
    let mut saved: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let rule =
        serde_json::json!({ "name": "block php", "directory": "uploads/", "extensions": [] });
    saved["site"] = serde_json::json!({
        "denyRules": [rule],
        "stoppedMessage": "&".repeat(1000),
        "traffic": { "siteConnections": 0 },
    });
    saved["redirect"] = serde_json::json!({ "to": "https://example.org/$1", "code": 307 });
    saved["proxy"] =
        serde_json::json!({ "websocket": true, "hostHeader": "visitor", "headers": [] });
    fs::write(&file, serde_json::to_vec(&saved).unwrap()).unwrap();

    let read = StateStore::from_root(tmp.path()).read_snapshot().unwrap();
    assert_eq!(read.accounts.len(), 2);
    change_bobs_site(&store, serde_json::json!({ "suspended": true })).unwrap();
    let held = |patch: serde_json::Value| change_bobs_site(&store, patch).unwrap();
    let good = serde_json::json!([
        { "name": "php", "directory": "/uploads", "extensions": ["php"] },
    ]);
    let site = held(serde_json::json!({ "site": {
        "denyRules": good, "stoppedMessage": "&".repeat(1000),
        "traffic": { "siteConnections": 0 },
    } }));
    assert_eq!(site.site.unwrap().deny_rules.unwrap()[0].name, "php");
    let id = store.get_domain("bob.example.com").unwrap().unwrap().id;
    let cleared = DomainPatch {
        redirect: Some(None),
        ..Default::default()
    };
    let site = store.update_domain(&id, &cleared, &MutationOptions::default());
    assert_eq!(site.unwrap().redirect, None);
    let other = serde_json::json!({ "to": "https://example.org/$2", "code": 301 });
    assert!(change_bobs_site(&store, serde_json::json!({ "redirect": other })).is_err());
}

#[test]
fn a_header_or_cache_path_the_web_server_cannot_hold_is_refused_and_named() {
    let (_tmp, store, _) = bobs_site();
    let site = store.get_domain("bob.example.com").unwrap().unwrap();
    let save = |mut input: serde_json::Value| {
        input["domainId"] = site.id.clone().into();
        let input: NewDomainCustomConfig = serde_json::from_value(input).unwrap();
        store.upsert_domain_custom_config(&input, &MutationOptions::default())
    };
    let header = |name: &str, value: &str| {
        let headers = serde_json::Map::from_iter([(name.to_owned(), value.into())]);
        serde_json::json!({ "customHeaders": headers })
    };
    let twice = serde_json::json!({ "customHeaders": { "X-One": "1", "x-one": "2" } });
    for input in [
        header("X One", "1"),
        header("", "1"),
        header("Set-Cookie", "a=b"),
        header("content-type", "text/plain"),
        header("X-One", ""),
        header("X-One", "one\ntwo"),
        header("X-One", "$host"),
        header("X-One", &"1".repeat(1025)),
        twice,
    ] {
        let refused = save(input.clone()).expect_err(&input.to_string());
        assert_eq!(refused.detail["field"], "customHeaders", "{input}");
    }
    for path in ["shop", "/a b", "/a;b", "/a$b", "/a\"b"] {
        let refused = save(serde_json::json!({ "cacheBypassPaths": [path] })).unwrap_err();
        assert_eq!(refused.detail["field"], "cacheBypassPaths", "{path}");
    }
    assert_eq!(store.get_domain_custom_config(&site.id).unwrap(), None);
    save(header("X-Frame-Options", "SAMEORIGIN")).unwrap();
}

#[test]
fn a_saved_site_file_with_web_server_text_is_read_without_it() {
    let (tmp, store, _) = bobs_site();
    let site = store.get_domain("bob.example.com").unwrap().unwrap();
    let saved = serde_json::json!({
        "domainId": site.id, "accountId": site.account_id, "domainName": site.name,
        "nginxInclude": "location /old { return 410; }", "apacheInclude": "", "userIni": {},
        "customHeaders": { "Set-Cookie": "a=b" }, "cacheBypassPaths": ["/shop"],
        "updatedAt": "2026-01-01T00:00:00.000Z", "updatedBy": "user",
    });
    let path = tmp
        .path()
        .join(xpanel_state::paths::account_userdata("bob", &site.id));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, saved.to_string()).unwrap();
    let read = store.get_domain_custom_config(&site.id).unwrap().unwrap();
    assert_eq!(read.responses.cache_bypass_paths, ["/shop"]);
    let shown = serde_json::to_value(&read).unwrap();
    assert_eq!(shown.get("nginxInclude"), None);
}

#[test]
fn a_smaller_plan_leaves_every_account_readable() {
    let (_tmp, store, _) = bobs_site();
    let opts = MutationOptions::default();
    let mut php = serde_json::to_value(default_php()).unwrap();
    php["fpm"]["maxChildren"] = 8.into();
    change_bobs_site(
        &store,
        serde_json::json!({ "php": php, "pathQuotaMb": 5000 }),
    )
    .unwrap();
    let plan = store.get_account("bob").unwrap().unwrap().plan_id;
    let smaller =
        serde_json::json!({ "resources": { "diskMb": 2000 }, "caps": { "phpWorkers": 2 } });
    let smaller: xpanel_state::PlanPatch = serde_json::from_value(smaller).unwrap();
    store.update_plan(&plan, &smaller, &opts).unwrap();

    assert_eq!(store.read_snapshot().unwrap().domains.len(), 2);
    change_bobs_site(&store, serde_json::json!({ "forceHttps": true })).unwrap();
    let mut more = php.clone();
    more["fpm"]["maxChildren"] = 9.into();
    let refused = change_bobs_site(&store, serde_json::json!({ "php": more })).unwrap_err();
    assert_eq!(refused.detail["field"], "php", "{refused}");
}

#[test]
fn a_name_beside_one_of_another_holder_takes_the_administrator() {
    let (tmp, store, alice) = with_alice_in_the_trash();
    let owner = MutationOptions::default();
    let administrator = MutationOptions::by_administrator();
    let bob = store.get_account("bob").unwrap().unwrap();
    let room = serde_json::json!({ "caps": { "addonDomains": "unlimited" } });
    store
        .update_plan(
            &bob.plan_id,
            &serde_json::from_value(room).unwrap(),
            &administrator,
        )
        .unwrap();
    let site = |account: &str, name: &str| -> NewDomain {
        serde_json::from_value(serde_json::json!({
            "accountId": account, "name": name, "kind": "addon",
            "docRoot": format!("{}/{name}", bob.home), "siteType": "php",
            "php": default_php(), "wildcard": false, "suspended": false,
            "pathQuotaMb": "unlimited",
        }))
        .unwrap()
    };
    let refused = |name: &str, opts: &MutationOptions, why: &str| {
        let e = store.create_domain(&site(&bob.id, name), opts).unwrap_err();
        assert_eq!(e.code, xpanel_core::ErrorCode::Conflict, "{name}");
        assert!(e.message.contains(why), "{name}: {}", e.message);
        // The same name is refused to an account that is still to be made.
        let mut account = new_account("carol", &bob.plan_id);
        account.primary_domain = name.to_owned();
        let e = store.create_account(&account, opts).unwrap_err();
        assert!(e.message.contains(why), "{name}: {}", e.message);
    };
    let held = zone(
        "77777777-7777-4777-8777-777777777777",
        Some(&alice),
        "zone.example.org",
    );
    let file = tmp
        .path()
        .join(paths::zone(Scope::Account("alice"), &held.name));
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, serde_json::to_string(&held).unwrap()).unwrap();
    let (account, server) = ("name of another account", "name of this server");
    for (name, why) in [
        ("shop.alice.example.com", account),
        ("a.zone.example.org", account),
        ("zone.example.org", account),
        ("example.org", account),
        ("panel.example.com", server),
        ("a.panel.example.com", server),
        ("www.panel.example.com", server),
    ] {
        refused(name, &owner, why);
    }
    // A name every site of the other account answers for stays that account's.
    for opts in [&owner, &administrator] {
        refused("www.alice.example.com", opts, "shares its www name");
        refused("alice.example.com", opts, "Trash");
    }
    // Below its own name an account takes any name that is free.
    for name in ["blog.bob.example.com", "bob-shop.net", "x.bob-shop.net"] {
        store.create_domain(&site(&bob.id, name), &owner).unwrap();
    }
    for name in ["shop.alice.example.com", "panel.example.com", "example.com"] {
        store
            .create_domain(&site(&bob.id, name), &administrator)
            .unwrap();
    }
    // The saved names load, and below the one the administrator gave the account goes on.
    let below = site(&bob.id, "x.shop.alice.example.com");
    store.create_domain(&below, &owner).unwrap();
    assert_eq!(store.read_snapshot().unwrap().domains.len(), 9);

    // Its wildcard would answer for alice's names too.
    let wide = store.get_domain("example.com").unwrap().unwrap().id;
    let on: DomainPatch = serde_json::from_value(serde_json::json!({ "wildcard": true })).unwrap();
    let e = store.update_domain(&wide, &on, &owner).unwrap_err();
    assert!(e.message.contains("*.example.com"), "{}", e.message);
    store.update_domain(&wide, &on, &administrator).unwrap();
    let ttl: DomainPatch =
        serde_json::from_value(serde_json::json!({ "wildcard": true, "forceHttps": true }))
            .unwrap();
    store.update_domain(&wide, &ttl, &owner).unwrap();

    // A rename takes a name as a new site does.
    let renamed = |name: &str, opts: &MutationOptions| {
        let plan = store.plan_primary_rename(&bob.id, name).unwrap();
        store.rename_primary_domain(&plan, opts)
    };
    assert!(renamed("a.zone.example.org", &owner).is_err());
    assert_eq!(
        store.get_account("bob").unwrap().unwrap().primary_domain,
        "bob.example.com"
    );
    renamed("a.zone.example.org", &administrator).unwrap();

    // A proxy project holds its names as well.
    let projects = paths::account_setting("alice", AccountSetting::EdgeProxyProjects);
    let file = tmp.path().join(projects);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, r#"{"projects":[{"domains":["api.proxied.net"]}]}"#).unwrap();
    refused("proxied.net", &owner, account);
}

#[test]
fn a_site_starts_with_its_mail_here_and_takes_its_route_along_when_renamed() {
    let (tmp, store, _) = with_alice_in_the_trash();
    let bob = store.get_account("bob").unwrap().unwrap();
    let opts = MutationOptions::by_administrator();
    let room = serde_json::json!({ "caps": { "addonDomains": "unlimited" } });
    let room = serde_json::from_value(room).unwrap();
    store.update_plan(&bob.plan_id, &room, &opts).unwrap();
    let file = tmp.path().join(paths::MAIL_ROUTES_FILE);
    assert!(paths::MAIL_ROUTES_FILE.ends_with(&xpanel_os::mail_policy::section_path("routing")));
    let save = |names: &[&str]| {
        let rows: Vec<_> = names
            .iter()
            .map(|n| serde_json::json!({ "domain": n, "mode": "remote", "auto": false }))
            .collect();
        let saved = serde_json::json!({ "section": "routing", "policy": { "domains": rows } });
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, saved.to_string()).unwrap();
    };
    let routed = || -> Vec<String> {
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let rows = saved["policy"]["domains"].as_array().unwrap();
        rows.iter()
            .map(|r| r["domain"].as_str().unwrap().to_owned())
            .collect()
    };
    // Rows an earlier site of the same name left.
    save(&["carol.test", "shop.test", "other.test"]);
    let mut carol = new_account("carol", &bob.plan_id);
    carol.primary_domain = "carol.test".to_owned();
    store.create_account(&carol, &opts).unwrap();
    assert_eq!(routed(), ["shop.test", "other.test"]);
    let site = serde_json::json!({
        "accountId": bob.id, "name": "shop.test", "kind": "addon",
        "docRoot": format!("{}/shop.test", bob.home), "siteType": "php",
        "php": default_php(), "wildcard": false, "suspended": false,
        "pathQuotaMb": "unlimited",
    });
    let site: NewDomain = serde_json::from_value(site).unwrap();
    store.create_domain(&site, &opts).unwrap();
    assert_eq!(routed(), ["other.test"]);

    save(&["bob.example.com", "bob.test", "other.test"]);
    let plan = store.plan_primary_rename(&bob.id, "bob.test").unwrap();
    store.rename_primary_domain(&plan, &opts).unwrap();
    assert_eq!(routed(), ["bob.test", "other.test"]);
}

#[test]
fn shares_and_application_passwords_follow_their_mailbox() {
    use xpanel_state::mail_access::{AppPassword, MailShare, ShareRights};
    let (_tmp, store, _) = bobs_site();
    let opts = MutationOptions::default();
    let bob = store.get_account("bob").unwrap().unwrap();
    let hash = "{ARGON2ID}$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHQ$hashvalue";
    let mailbox = |name: &str| {
        let new = serde_json::json!({
            "accountId": bob.id, "login": format!("{name}@{}", bob.primary_domain),
            "passwordHash": hash, "mailboxQuotaMb": 64, "ftpDir": "",
            "services": { "email": true, "ftp": false, "webdisk": false },
        });
        let new: NewServiceUser = serde_json::from_value(new).unwrap();
        store.create_service_user(&new, &opts).unwrap()
    };
    let (sales, ann) = (mailbox("sales"), mailbox("ann"));
    let share = |with: &str| MailShare {
        id: "s1".to_owned(),
        with: with.to_owned(),
        folder: None,
        rights: ShareRights::Write,
        send_as: true,
    };
    let shared = |id: &str| store.get_service_user(id).unwrap().unwrap().mail_access;

    let unknown = store.change_mail_access(&sales.id, &opts, |a| {
        a.shares.push(share("eve@elsewhere.test"));
        Ok(())
    });
    assert_eq!(unknown.unwrap_err().code, xpanel_core::ErrorCode::NotFound);
    store
        .change_mail_access(&sales.id, &opts, |a| {
            a.shares.push(share(&ann.login));
            a.app_passwords.push(AppPassword {
                id: "p1".to_owned(),
                label: "Phone".to_owned(),
                digest: "0".repeat(64),
                created_at: "2026-01-01T00:00:00.000Z".to_owned(),
            });
            a.app_passwords_only = true;
            Ok(())
        })
        .unwrap();

    let plan = store.plan_primary_rename(&bob.id, "bob.test").unwrap();
    store.rename_primary_domain(&plan, &opts).unwrap();
    assert_eq!(shared(&sales.id).shares[0].with, "ann@bob.test");

    let patch = |hash: &str| ServiceUserPatch {
        password_hash: Some(hash.to_owned()),
        ..Default::default()
    };
    let same = store
        .update_service_user(&sales.id, &patch(hash), &opts)
        .unwrap();
    assert_eq!(same.mail_access.app_passwords.len(), 1);
    let patch = patch(&hash.replace("hashvalue", "othervalue"));
    let after = store.update_service_user(&sales.id, &patch, &opts).unwrap();
    assert!(after.mail_access.app_passwords.is_empty() && !after.mail_access.app_passwords_only);
    assert_eq!(
        after.mail_access.shares.len(),
        1,
        "a new password ends no share"
    );

    // Another person at the same address starts with nothing of the first one's.
    store.delete_service_user(&ann.id, &opts).unwrap();
    let new = serde_json::json!({
        "accountId": bob.id, "login": "ann@bob.test", "passwordHash": hash,
        "mailboxQuotaMb": 64, "ftpDir": "",
        "services": { "email": true, "ftp": false, "webdisk": false },
    });
    let new: NewServiceUser = serde_json::from_value(new).unwrap();
    store.create_service_user(&new, &opts).unwrap();
    assert!(shared(&sales.id).is_empty());
}

/// Every file below `dir` with what it holds.
fn files_of(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(at) = dirs.pop() {
        for entry in fs::read_dir(&at).into_iter().flatten() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            let rel = path.strip_prefix(dir).unwrap().to_str().unwrap();
            out.insert(rel.to_owned(), fs::read(&path).unwrap());
        }
    }
    out
}

/// bob with a database and a database user of each engine, a scheduled task and settings of the
/// server that name him.
fn with_bobs_names() -> (TempStateDir, StateStore, String) {
    let (tmp, store, _) = with_alice_in_the_trash();
    let opts = MutationOptions::default();
    let bob = store.get_account("bob").unwrap().unwrap().id;
    let shop = store.create_database(&bob, "bob_shop", &opts).unwrap();
    store
        .create_database_user(
            &NewDatabaseUser {
                account_id: bob.clone(),
                name: "bob_app".to_owned(),
                auth_string: "*AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_owned(),
                auth_plugin: None,
                initial_grant: Some(xpanel_state::DatabaseGrant {
                    database_id: shop.id,
                    privileges: vec!["SELECT".to_owned()],
                }),
            },
            &opts,
        )
        .unwrap();
    // A name of an import that does not carry the account's.
    store.keep_database(&bob, "oldshop", &opts).unwrap();
    let write = |rel: &str, value: serde_json::Value| {
        let path = tmp.path().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    };
    let verifier = format!(
        "SCRAM-SHA-256$4096:{}==${}=:{}=",
        "A".repeat(22),
        "A".repeat(43),
        "A".repeat(43)
    );
    store
        .create_postgresql_user(&bob, "bob_pg", &verifier, &opts)
        .unwrap();
    store
        .create_postgresql_database(&bob, "bob_docs", Some("bob_pg"), &opts)
        .unwrap();
    // Earlier releases allowed one name in both servers, so a saved state can hold it.
    let pg = |name: &str| {
        tmp.path()
            .join(format!("accounts/bob/databases/postgresql/{name}.json"))
    };
    let saved = fs::read_to_string(pg("bob_docs")).unwrap();
    fs::write(pg("bob_shop"), saved.replace("bob_docs", "bob_shop")).unwrap();
    fs::remove_file(pg("bob_docs")).unwrap();
    write(
        &paths::account_file("bob").replace("account.json", "notes.json"),
        serde_json::json!({ "command": "dump bob_shop > /home/bob/x; /home/bobby/y", "bob": "bob" }),
    );
    write(
        &paths::server_file("security-tools/process-killer.json"),
        serde_json::json!({ "trustedUsers": ["alice", "bob"] }),
    );
    write(
        &paths::server_file("panel/db-quotas.json"),
        serde_json::json!({ "limits": { "bob_shop": 100, "alice_app": 5 } }),
    );
    write(
        &paths::server_file("panel/db-use.json"),
        serde_json::json!({ "accounts": { "bob": { "connections": 5 } } }),
    );
    write(
        &paths::server_file("mail/outbound-usage.json"),
        serde_json::json!({ "holds": [{ "key": "bob", "scope": "account" }] }),
    );
    write(
        &paths::server_file("security-tools/outbound-spam.json"),
        serde_json::json!({ "rules": [
            { "scope": "account", "target": "bob" },
            { "scope": "plan", "target": "bob" },
        ] }),
    );
    (tmp, store, bob)
}

#[test]
fn a_new_user_name_moves_everything_that_carries_it_and_the_way_back_restores_every_byte() {
    let (tmp, store, bob) = with_bobs_names();
    let before = files_of(tmp.path());
    let change = store.plan_account_rename(&bob, "robert", false).unwrap();
    assert_eq!(change.to.home, "/home/robert");
    let names: Vec<&str> = change.databases.iter().map(|d| d.to.as_str()).collect();
    assert_eq!(
        names,
        ["robert_shop", "robert_app", "robert_shop", "robert_pg"]
    );

    store.begin_account_rename(&change).unwrap();
    // Neither name can go to a new account while it changes.
    for name in ["bob", "robert"] {
        assert!(
            store.assert_username_free(name, None, false).is_err(),
            "{name}"
        );
    }
    let renamed = store.rename_account(&change).unwrap();
    assert_eq!(
        (renamed.username.as_str(), renamed.status),
        ("robert", AccountStatus::Suspended)
    );
    assert!(store.get_account("bob").unwrap().is_none());
    assert!(!tmp.path().join(paths::account_dir("bob")).exists());
    assert!(store.assert_username_free("bob", None, false).is_err());
    // Asked again after it was cut off, it changes nothing.
    assert_eq!(store.rename_account(&change).unwrap(), renamed);

    let open = store.end_home_move(&bob, false).unwrap();
    assert_eq!(
        (open.home.as_str(), open.status),
        ("/home/robert", AccountStatus::Active)
    );
    // The way back needs the name until the change is known to stand.
    assert!(store.assert_username_free("bob", None, false).is_err());
    store.release_username(&bob).unwrap();
    assert!(store.assert_username_free("bob", None, false).is_ok());
    let site = store.get_domain("bob.example.com").unwrap().unwrap();
    assert_eq!(site.doc_root, "/home/robert/public_html");
    let users = store.list_stored_database_users(Some(&bob)).unwrap();
    assert_eq!(
        (users[0].name.as_str(), users[0].grants.len()),
        ("robert_app", 1)
    );
    let owned = store.list_postgresql_databases(Some(&bob)).unwrap();
    assert_eq!(owned[0].owner.as_deref(), Some("robert_pg"));
    let read = |rel: &str| -> serde_json::Value {
        serde_json::from_slice(&fs::read(tmp.path().join(rel)).unwrap()).unwrap()
    };
    let notes = read(&paths::account_file("robert").replace("account.json", "notes.json"));
    assert_eq!(
        notes,
        serde_json::json!({ "command": "dump robert_shop > /home/robert/x; /home/bobby/y", "bob": "bob" })
    );
    let trusted = read(&paths::server_file("security-tools/process-killer.json"));
    assert_eq!(
        trusted["trustedUsers"],
        serde_json::json!(["alice", "robert"])
    );
    let quotas = read(&paths::server_file("panel/db-quotas.json"));
    assert_eq!(
        quotas["limits"],
        serde_json::json!({ "robert_shop": 100, "alice_app": 5 })
    );
    let limits = read(&paths::server_file("panel/db-use.json"));
    assert_eq!(limits["accounts"]["robert"]["connections"], 5);
    let sent = read(&paths::server_file("mail/outbound-usage.json"));
    assert_eq!(sent["holds"][0]["key"], "robert");
    // A plan that happens to be called as the account keeps its limit.
    let mail = read(&paths::server_file("security-tools/outbound-spam.json"));
    assert_eq!(mail["rules"][0]["target"], "robert");
    assert_eq!(mail["rules"][1]["target"], "bob");
    let uids = store.get_uid_allocator().unwrap();
    assert!(
        uids.allocated
            .iter()
            .any(|a| a.uid == open.uid && a.username == "robert")
    );

    let back = change.back();
    store.begin_account_rename(&back).unwrap();
    store.rename_account(&back).unwrap();
    store.end_home_move(&bob, false).unwrap();
    store.release_username(&bob).unwrap();
    let mut after = files_of(tmp.path());
    let mut before = before;
    for files in [&mut after, &mut before] {
        files.retain(|rel, _| rel.starts_with("accounts/") || rel.starts_with("server/"));
    }
    for (rel, bytes) in &before {
        let (was, is): (serde_json::Value, serde_json::Value) = (
            serde_json::from_slice(bytes).unwrap(),
            serde_json::from_slice(&after[rel]).unwrap(),
        );
        assert_eq!(was, is, "{rel}");
    }
    assert_eq!(before.len(), after.len());
}

#[test]
fn a_user_name_that_cannot_be_given_is_refused_before_anything_changes() {
    let (tmp, store, bob) = with_bobs_names();
    let opts = MutationOptions::default();
    let before = files_of(tmp.path());
    let refused = |name: &str| store.plan_account_rename(&bob, name, false).unwrap_err();
    for name in ["bob", "alice", "Bob", "bob_x", "root"] {
        refused(name);
    }
    assert_eq!(files_of(tmp.path()), before);

    // Only MariaDB names can stay.
    let kept = store.plan_account_rename(&bob, "robert", true).unwrap();
    assert!(
        kept.databases
            .iter()
            .all(|d| d.engine == xpanel_state::DatabaseEngine::Postgresql)
    );
    // The PostgreSQL database of that name moves and the MariaDB one stays: a text that says
    // `bob_shop` can mean either.
    let left = store.kept_database_names(&kept).unwrap();
    assert!(!kept.names(None, &left).contains_key("bob_shop"));

    let long = format!("bob_{}", "x".repeat(26));
    store
        .create_postgresql_user(
            &bob,
            &long,
            &format!(
                "SCRAM-SHA-256$4096:{}==${}=:{}=",
                "A".repeat(22),
                "A".repeat(43),
                "A".repeat(43)
            ),
            &opts,
        )
        .unwrap();
    assert!(store.plan_account_rename(&bob, "rob", false).is_ok());
    let refused = refused("robertthefirst");
    assert_eq!(refused.detail["reason"], "database_name");
    assert!(refused.message.starts_with(&long), "{}", refused.message);
}

#[test]
fn names_in_a_text_are_replaced_only_as_whole_words() {
    use xpanel_state::account_rename::replace_names;
    let names = [("bob_shop".to_owned(), "robert_shop".to_owned())].into();
    let new = |text: &str| replace_names(text, &names);
    assert_eq!(new("'bob_shop'").as_deref(), Some("'robert_shop'"));
    assert_eq!(
        new("mysql://u:p@db/bob_shop?x bob_shop.orders").as_deref(),
        Some("mysql://u:p@db/robert_shop?x robert_shop.orders")
    );
    for other in ["bob_shop2", "x_bob_shop", "bob_shop-old", "/b/bob_shop.sql"] {
        assert_eq!(new(other), None, "{other}");
    }
}
