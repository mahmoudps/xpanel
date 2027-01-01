//! A server whose settings and sites have every option set, each text as long as the save allows
//! and in the characters that grow most when it is written into a configuration.

use std::path::PathBuf;

use serde_json::{Value, json};
use xpanel_agent::compiler::compile_full_generation;
use xpanel_agent::reconciler::CompiledGeneration;
use xpanel_agent::state_store::FileDesiredStateStore;
use xpanel_os::SupportedOs;
use xpanel_state::paths::AccountSetting;
use xpanel_state::{DomainPatch, MutationOptions, StateStore};

/// As many names of one site as nginx has to read in one block.
pub const ALIASES: usize = 200;

/// The certificate of `secure.example.com`, the site that answers on HTTPS only.
pub const SECURE_CERTIFICATE: &str = "22222222-2222-4222-8222-222222222222";

/// `main-of-alice`, the password of each of her mailboxes, in the form the panel writes: the Dovecot of
/// Enterprise Linux reads no Argon2.
const MAIN_PASSWORD: &str = "{SHA512-CRYPT}$6$mainofalice$M34/ojFmq8BaDi8qqieHVd4.TCv.w54CbYHaKck/1y9Uipd6NWh09oPE1z.35xO4ypElQLtlBWREfkBtUbBYY1";
/// The digests of `phone-of-info` and `phone-of-team`.
const PHONE_OF_INFO: &str = "f62dc90f78cd72dd85e2271c36d2036ef9c0df9b490d0770d06bac524ae95511";
const PHONE_OF_TEAM: &str = "68cc43e8b29eb576a67ed189e183703eb191e78b0137efca4d30c1ae4b44954f";

pub struct Server {
    root: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn typed<T: serde::de::DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

fn php(version: &str) -> Value {
    json!({
        "version": version, "handler": "fpm",
        "fpm": {
            "mode": "ondemand", "maxChildren": 4, "startServers": 1, "minSpareServers": 1,
            "maxSpareServers": 2, "maxRequests": 500, "processIdleTimeoutSec": 10,
        },
        "ini": { "memory_limit": "256M", "upload_max_filesize": "32M", "date.timezone": "Asia/Hebron" },
    })
}

impl Server {
    /// Every value goes through the store's own save, so a limit used here is one it accepts.
    pub fn with_php(version: &str) -> Self {
        let name = format!("xpanel-every-option-{}", uuid::Uuid::new_v4());
        let server = Self {
            root: std::env::temp_dir().join(name),
        };
        std::fs::create_dir_all(&server.root).unwrap();
        let store = StateStore::from_root(&server.root);
        let opts = MutationOptions::default();
        let settings = json!({
            "hostname": "srv.example.com",
            "nameservers": ["ns1.example.com", "ns2.example.com"],
            "adminEmail": "root@example.com", "engine": "apache", "apacheMpm": "itk",
            "panelPort": 2087, "sshPort": 22, "backendPort": 8080, "backendTlsPort": 8443,
            "nginx": {
                "workerProcesses": "auto", "workerConnections": 4096, "workerRlimitNofile": 16384,
                "multiAccept": true, "keepaliveTimeoutSec": 30,
            },
            "apache": {
                "startServers": 4, "minSpareServers": 2, "maxSpareServers": 8,
                "maxRequestWorkers": 64, "maxConnectionsPerChild": 1000, "serverLimit": 64,
            },
            "web": {
                "timeoutSec": 77, "clientMaxBodyMb": 321, "tlsProtocols": ["TLSv1.3"],
                "tlsCiphers": "HIGH:!aNULL:!SHA1", "gzip": { "enabled": true, "level": 3 },
                "directoryIndex": ["start.php", "start.html"],
                "rlimitMemMb": 4096, "rlimitCpuSec": 240,
                "includes": {
                    "apachePreMain": "ListenBacklog 1024",
                    "apachePreVhost": "FileETag None",
                    "apachePostVhost": "TraceEnable Off",
                    "nginxHttp": "large_client_header_buffers 4 16k;",
                },
            },
            "hostTuning": { "somaxconn": 2048, "swappiness": 20 },
        });
        store
            .save_server_settings(&typed(settings), None, &opts)
            .unwrap();
        let address = json!([{
            "id": "11111111-1111-4111-8111-111111111111", "address": "192.0.2.10", "version": 4,
            "prefixLength": 24, "interfaceName": "eth0", "role": "shared", "ownerKind": "root",
            "ownerId": null, "ptrHostname": "srv.example.com", "isPrimary": true, "notes": "",
        }]);
        store
            .save_ip_pool(&typed::<Vec<_>>(address), &opts)
            .unwrap();
        let features = json!({ "name": "All", "ownerId": null, "disabled": [] });
        let features = store.create_feature_list(&typed(features), &opts).unwrap();
        let any = "unlimited";
        let plan = json!({
            "name": "Large", "ownerId": null, "featureListId": features.id, "dedicatedIp": false,
            "shell": "jailed", "defaultMailboxQuotaMb": 512,
            "resources": {
                "diskMb": any, "bandwidthMbMonth": any, "ioReadBps": 50_000_000,
                "ioWriteBps": 50_000_000, "ioReadIops": 2000, "ioWriteIops": 2000,
                "memoryMb": 1024, "maxProcesses": 64, "cpuPercent": 200,
            },
            "caps": {
                "addonDomains": any, "aliasDomains": any, "subdomains": any, "mailboxes": any,
                "forwarders": any, "mailingLists": any, "ftpAccounts": any, "databases": any,
                "phpWorkers": 8,
            },
        });
        let plan = store.create_plan(&typed(plan), &opts).unwrap();
        for user in ["alice", "bob"] {
            let account = json!({
                "username": user, "primaryDomain": format!("{user}.example.com"),
                "planId": plan.id, "ownerId": null, "contactEmail": format!("{user}@example.com"),
                "ipv4": "192.0.2.10", "shell": "jailed", "php": php(version),
            });
            store.create_account(&typed(account), &opts).unwrap();
        }
        server.fill_the_sites_of_alice(&store, version);
        save_responses(
            &store,
            "bob.example.com",
            json!({
                "customHeaders": { "X-Frame-Options": "DENY" },
                "cacheBypassPaths": ["/never"],
            }),
        );
        server.add_the_services_of_alice(&store);
        server
    }

    fn fill_the_sites_of_alice(&self, store: &StateStore, version: &str) {
        let opts = MutationOptions::default();
        let primary = store.get_domain("alice.example.com").unwrap().unwrap();
        let alice = &primary.account_id;
        let site = |name: &str, more: Value| {
            let mut input = json!({
                "accountId": alice, "name": name, "kind": "addon", "parentId": null,
                "docRoot": format!("/home/alice/{name}"), "siteType": "php", "upstream": null,
                "redirect": null, "php": php(version), "wildcard": false, "certificateId": null,
                "suspended": false, "expiresAt": null, "pathQuotaMb": "unlimited",
            });
            for (key, value) in more.as_object().unwrap() {
                input[key] = value.clone();
            }
            store.create_domain(&typed(input), &opts).unwrap()
        };
        let deny: Vec<Value> = (0..20)
            .map(|n| {
                let extension = |e: usize| format!("{e:0>16}");
                json!({
                    "name": format!("{n:0>32}"),
                    "directory": format!("/{n:0>3}{}", ".~".repeat(126)),
                    "extensions": (0..16).map(extension).collect::<Vec<_>>(),
                })
            })
            .collect();
        let options = json!({
            "indexFiles": (0..16).map(|n| format!("{n:0>64}")).collect::<Vec<_>>(),
            "site": {
                "runDirectory": "r".repeat(128),
                "openBasedir": true,
                "denyRules": deny,
                "traffic": {
                    "siteConnections": 65_535, "ipConnections": 65_535,
                    "rateKbPerConnection": 10_485_760,
                },
            },
        });
        let options: DomainPatch = typed(options);
        store.update_domain(&primary.id, &options, &opts).unwrap();
        let header = |n: usize| (format!("X{n:0>63}"), json!("'".repeat(1024)));
        save_responses(
            store,
            "alice.example.com",
            json!({
                "customHeaders": (0..32).map(header).collect::<serde_json::Map<_, _>>(),
                "cacheBypassPaths": (0..64)
                    .map(|n| format!("/{n:0>3}{}", ".".repeat(252)))
                    .collect::<Vec<_>>(),
            }),
        );

        let (cert, key) = xpanel_os::web::cert_paths(SECURE_CERTIFICATE).unwrap();
        let certificate = json!({
            "id": SECURE_CERTIFICATE, "accountId": alice, "names": ["secure.example.com"],
            "source": "upload", "notAfter": "2099-01-01T00:00:00.000Z",
            "certPath": cert, "keyPath": key,
        });
        store
            .upsert_certificate(&typed(certificate), &opts)
            .unwrap();
        site(
            "secure.example.com",
            json!({ "certificateId": SECURE_CERTIFICATE, "forceHttps": true }),
        );
        site(
            "quiet.example.com",
            json!({ "site": { "visitorLogOff": true } }),
        );
        site(
            "wild.example.com",
            json!({ "wildcard": true, "wildcardDocRoot": "/home/alice/other" }),
        );
        site(
            "app.example.com",
            json!({ "siteType": "node", "upstream": "http://127.0.0.1:3000" }),
        );
        // One of bob's, in a folder of his first site.
        let bob = store.get_domain("bob.example.com").unwrap().unwrap();
        site(
            "inner.example.com",
            json!({ "accountId": bob.account_id, "docRoot": "/home/bob/public_html/partner/site" }),
        );
        let headers: Vec<Value> = (0..32)
            .map(|n| json!({ "name": format!("X{n:0>63}"), "value": "\"".repeat(512) }))
            .collect();
        site(
            "proxy.example.com",
            json!({
                "siteType": "proxy", "upstream": "https://9.9.9.9:8443/app",
                "proxy": { "websocket": true, "hostHeader": "upstream", "headers": headers },
            }),
        );
        let long = |start: &str| format!("{start}{}", "'".repeat(2048 - start.len()));
        site(
            "moved.example.com",
            json!({ "redirect": { "to": long("https://example.org/?"), "code": 302, "keepPath": false } }),
        );
        site(
            "kept.example.com",
            json!({ "redirect": { "to": long("https://example.org/"), "code": 301, "keepPath": true } }),
        );
        site(
            "stopped.example.com",
            json!({ "suspended": true, "site": { "stoppedMessage": "&".repeat(600) } }),
        );
        let alias = site(
            &alias_name(0),
            json!({ "kind": "alias", "parentId": primary.id, "docRoot": primary.doc_root }),
        );
        // The rest are the same record under other names: a save each would take seconds.
        let folder = self.root.join("accounts/alice/domains");
        let first = folder.join(format!("{}.json", alias.name));
        let first = std::fs::read_to_string(first).unwrap();
        for n in 1..ALIASES {
            let name = alias_name(n);
            let id = uuid::Uuid::new_v4().to_string();
            let record = first.replace(&alias.name, &name).replace(&alias.id, &id);
            std::fs::write(folder.join(format!("{name}.json")), record).unwrap();
        }
    }

    /// A login of each service, a scheduled command, a DNS zone and a firewall rule of each kind.
    fn add_the_services_of_alice(&self, store: &StateStore) {
        let opts = MutationOptions::default();
        let site = store.get_domain("alice.example.com").unwrap().unwrap();
        let alice = &site.account_id;
        for (name, service, folder) in [
            ("info", "email", ""),
            ("team", "email", ""),
            ("boss", "email", ""),
            ("files", "ftp", "public_html"),
            ("disk", "webdisk", "public_html"),
        ] {
            let on = |one: &str| one == service;
            let login = json!({
                "accountId": alice, "login": format!("{name}@{}", site.name),
                "passwordHash": MAIN_PASSWORD,
                "services": { "email": on("email"), "ftp": on("ftp"), "webdisk": on("webdisk") },
                "mailboxQuotaMb": 256, "ftpDir": folder,
            });
            store.create_service_user(&typed(login), &opts).unwrap();
        }
        self.add_the_mail_tools_of_alice(store);
        let schedule = "*/5 0-6 1,15 * 1-5";
        let command = "/usr/bin/php /home/alice/job.php '100%' > /dev/null";
        store
            .create_cron_job(
                alice,
                schedule,
                command,
                "Every option",
                true,
                Some(600),
                &opts,
            )
            .unwrap();
        let record = |name: &str, kind: &str, content: &str, priority: Option<u16>| {
            json!({
                "id": uuid::Uuid::new_v4().to_string(), "zone": site.name, "name": name,
                "type": kind, "ttl": 3600, "content": content, "priority": priority,
            })
        };
        let zone = json!({
            "id": uuid::Uuid::new_v4().to_string(), "accountId": alice, "name": site.name,
            "serial": 2026010101,
            "records": [
                record("@", "NS", "ns1.example.com", None),
                record("@", "A", "192.0.2.10", None),
                record("@", "AAAA", "2001:db8::10", None),
                record("www", "CNAME", &site.name, None),
                record("@", "MX", &site.name, Some(10)),
                record("long", "TXT", &"\"".repeat(600), None),
                record("@", "CAA", "0 issue \"letsencrypt.org\"", None),
                record("_sip._tcp", "SRV", "10 5060 sip.example.com", Some(5)),
            ],
        });
        store.upsert_zone(&typed(zone), &opts).unwrap();
        let rule = |id: &str, more: Value| {
            let mut rule = json!({
                "id": id, "kind": "port", "action": "accept", "protocol": null, "port": null,
                "source": null, "forwardTo": null, "list": null,
                "comment": "'".repeat(128), "enabled": true,
            });
            for (key, value) in more.as_object().unwrap() {
                rule[key] = value.clone();
            }
            rule
        };
        let firewall = json!({
            "rules": [
                rule("ports", json!({ "protocol": "both", "port": "8000-8010" })),
                rule("refuse", json!({ "action": "reject", "protocol": "tcp", "port": "25", "source": "198.51.100.0/24" })),
                rule("address", json!({ "kind": "ip", "action": "drop", "source": "2001:db8:1::/48" })),
                rule("list", json!({ "kind": "prefix-list", "action": "drop", "list": "office" })),
                rule("ping", json!({ "kind": "icmp", "action": "drop", "source": "203.0.113.0/24" })),
                rule("forward", json!({ "kind": "forward", "protocol": "tcp", "port": "9000", "forwardTo": "192.0.2.20:9001" })),
            ],
            "prefixLists": [{ "name": "office", "entries": ["198.51.100.7", "2001:db8:2::/64"] }],
            "enabled": true, "blockPing": true,
        });
        store.save_firewall_state(&typed(firewall), &opts).unwrap();
    }

    /// A password for one device of each mailbox, a mailbox that is shared whole, one that shares a
    /// folder for reading, and a domain with a footer, reports and a policy for incoming mail.
    fn add_the_mail_tools_of_alice(&self, store: &StateStore) {
        let opts = MutationOptions::default();
        let of = |name: &str| format!("{name}@alice.example.com");
        let device = |digest: &str| {
            json!([{ "id": uuid::Uuid::new_v4().to_string(), "label": "Phone",
                "digest": digest, "createdAt": "2026-01-01T00:00:00Z" }])
        };
        let share = |folder: Option<&str>, rights: &str, send_as: bool| {
            json!([{ "id": uuid::Uuid::new_v4().to_string(), "with": of("info"),
                "folder": folder, "rights": rights, "sendAs": send_as }])
        };
        for (name, access) in [
            (
                "info",
                json!({ "appPasswords": device(PHONE_OF_INFO), "appPasswordsOnly": true }),
            ),
            (
                "team",
                json!({ "appPasswords": device(PHONE_OF_TEAM), "shares": share(None, "write", true) }),
            ),
            (
                "boss",
                json!({ "shares": share(Some("Contracts"), "read", false) }),
            ),
        ] {
            let users = store.list_stored_service_users(None).unwrap();
            let user = users.iter().find(|u| u.login == of(name)).unwrap();
            store
                .change_mail_access(&user.id, &opts, |saved| {
                    *saved = typed(access);
                    Ok(())
                })
                .unwrap();
        }
        let domains = json!({ "domains": { "alice.example.com": {
            "tls": { "mode": "testing", "mx": [], "maxAge": 86_400 },
            "reports": true,
            "footer": { "enabled": true, "text": "Alice <Ltd> & Sons\nشركة أليس" },
        } } });
        let path = xpanel_state::paths::account_setting("alice", AccountSetting::MailDomains);
        store.write_setting_json(&path, &domains, 0o600).unwrap();
        let ask = json!({ "policy": { "mtaSts": true } });
        let path = xpanel_os::mail_policy::section_path("delivery");
        let path = xpanel_state::paths::server_file(&path);
        store.write_setting_json(&path, &ask, 0o600).unwrap();
    }

    /// Puts a message no save accepts into the record of the stopped site.
    #[allow(dead_code)] // The example that shares this module only reads the server.
    pub fn write_stopped_message(&self, message: &str) {
        let path = "accounts/alice/domains/stopped.example.com.json";
        let path = self.root.join(path);
        let mut site: Value =
            typed(serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap());
        site["site"]["stoppedMessage"] = json!(message);
        std::fs::write(path, site.to_string()).unwrap();
    }

    pub fn compile(&self, os: &SupportedOs) -> CompiledGeneration {
        let state = FileDesiredStateStore::new(&self.root);
        let snapshot = state.read_snapshot().unwrap();
        compile_full_generation(&snapshot, os, Some(&self.root), None).unwrap()
    }
}

fn save_responses(store: &StateStore, site: &str, mut input: Value) {
    let site = store.get_domain(site).unwrap().unwrap();
    input["domainId"] = json!(site.id);
    store
        .upsert_domain_custom_config(&typed(input), &MutationOptions::default())
        .unwrap();
}

/// The longest name a site can have beside its `www.` name.
pub fn alias_name(n: usize) -> String {
    let label = "n".repeat(60);
    format!(
        "{n:0>3}{label}.{label}abc.{label}abc.{}.example.net",
        "n".repeat(45)
    )
}
