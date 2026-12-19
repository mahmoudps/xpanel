use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;
use uuid::Uuid;
use xpanel_agent::ssl_store;
use xpanel_api::auth::{random_token_b64url, seal_totp_secret};
use xpanel_api::config::MfaRuntimeMode;
use xpanel_api::csrf::derive_csrf_token;
use xpanel_api::session::{format_session_cookie, session_token_hash};
use xpanel_api::ws::{LiveEvent, LiveEventScope, SequencedLiveEvent};
use xpanel_api::{
    AgentClient, ApiConfig, AppState, ListenerBinding, XMAIL_BACKEND_PORT, XPANEL_BACKEND_PORT,
    XWHM_BACKEND_PORT, build_router,
};
use xpanel_core::{EntryPoint, FpmMode, Limit, PhpHandler, PlanCaps, ResourceLimits, ShellAccess};
use xpanel_db::Db;
use xpanel_db::repos::principals::{
    complete_totp_enrollment, create_reseller_principal, create_root_principal,
    create_user_principal, find_principal_by_username, start_totp_enrollment,
};
use xpanel_db::repos::sessions::{NewSession, create_session};
use xpanel_db::repos::team::save_team_password_link;
use xpanel_state::paths::{self, Scope, ServerRecord};
use xpanel_state::{
    FpmSettings, IpOwnerKind, IpRole, MutationOptions, NewAccount, NewFeatureList, NewPlan,
    NewReseller, NewServiceUser, PhpSettings, ResellerOversell, ServerIpEntry, ServiceUserServices,
    StateStore, StateStoreConfig,
};

const SERVER_SECRET: &str = "phase4b-contract-server-secret-32-bytes!";
const INGRESS_SECRET: &str = "phase4b-contract-ingress-secret-32-bytes";
const TEST_PASSWORD: &str = "CorrectHorseBatteryStaple1!";
static TEST_PASSWORD_HASH: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();

const ORIGIN_XPANEL: &str = "https://panel.example.test:2083";
const ORIGIN_XWHM: &str = "https://panel.example.test:2087";
const ORIGIN_XMAIL: &str = "https://panel.example.test:2096";

struct TempStateRoot {
    root: PathBuf,
}

impl TempStateRoot {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("xpanel-api-rbac-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).expect("create temp state root");
        Self { root }
    }
}

impl Drop for TempStateRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct TestFixture {
    _sandbox: TempStateRoot,
    base_state: AppState,
    global_fl_id: String,
    global_plan_id: String,
    reseller_b_id: String,
    reseller_b_fl_id: String,
    reseller_b_plan_id: String,
    root_id: String,
    root_pw_hash: String,
}

/// The cheapest Argon2id hash the sign-in path accepts (64 MiB, one pass). Every login of a
/// fixture principal verifies it behind the API's single derivation permit, so the binary's wall
/// time is the sum of all verifications; production hashes keep three passes.
fn fixture_password_hash(password: &str) -> String {
    use argon2::{Algorithm, Argon2, Params, Version};
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD_NO_PAD as B64;
    let salt: [u8; 16] = *Uuid::new_v4().as_bytes();
    let params = Params::new(65_536, 1, 1, Some(32)).expect("argon2 params");
    let mut digest = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), &salt, &mut digest)
        .expect("hash fixture password");
    format!(
        "$argon2id$v=19$m=65536,t=1,p=1${}${}",
        B64.encode(salt),
        B64.encode(digest)
    )
}

fn default_limits() -> ResourceLimits {
    ResourceLimits {
        disk_mb: Limit::Bounded(1024),
        bandwidth_mb_month: Limit::Bounded(10240),
        io_read_bps: Limit::Bounded(10_000_000),
        io_write_bps: Limit::Bounded(10_000_000),
        io_read_iops: Limit::Bounded(1000),
        io_write_iops: Limit::Bounded(1000),
        memory_mb: Limit::Bounded(512),
        max_processes: Limit::Bounded(32),
        cpu_percent: Limit::Bounded(100),
    }
}

fn default_caps() -> PlanCaps {
    PlanCaps {
        addon_domains: Limit::Bounded(5),
        alias_domains: Limit::Bounded(5),
        subdomains: Limit::Bounded(5),
        mailboxes: Limit::Bounded(5),
        forwarders: Limit::Bounded(5),
        mailing_lists: Limit::Bounded(2),
        ftp_accounts: Limit::Bounded(5),
        databases: Limit::Bounded(5),
        php_workers: Limit::Bounded(8),
    }
}

fn default_php() -> PhpSettings {
    PhpSettings {
        version: "8.3".into(),
        handler: PhpHandler::Fpm,
        fpm: FpmSettings {
            mode: FpmMode::Ondemand,
            max_children: 4,
            start_servers: 2,
            min_spare_servers: 1,
            max_spare_servers: 3,
            max_requests: 500,
            process_idle_timeout_sec: 10,
        },
        ini: BTreeMap::new(),
    }
}

/// Stands in for the host agent: answers `POST /state/apply` (the apply that follows every
/// host-affecting state change) and closes any other request unanswered, as an absent agent would.
/// A MongoDB database named `taken` already exists on the host: the agent refuses its creation.
fn taken_mongodb_database_answer(head: &str) -> Option<(u16, String)> {
    if !head.starts_with("POST /host/databases/services/mongodb/database ")
        || !head.contains(r#""name":"taken""#)
    {
        return None;
    }
    Some((
        409,
        json!({ "code": "CONFLICT", "detail": "the database taken already exists",
            "details": { "reason": "database_exists" } })
        .to_string(),
    ))
}

/// The agent's live quota read: user quotas enforced on /home.
fn quota_answer(head: &str) -> Option<(u16, String)> {
    if head.starts_with("GET /host/quota ") || head.starts_with("GET /host/quota?") {
        let users = json!([{ "username": "alice", "usedBytes": 4096 }]);
        return Some((
            200,
            json!({ "state": "read", "reason": null,
            "observedAt": "2026-12-17T00:00:00Z", "users": users })
            .to_string(),
        ));
    }
    if head.starts_with("GET /host/monitoring/bandwidth ") {
        return Some((
            200,
            json!({ "state": "unavailable", "month": "2026-12", "since": null,
            "updatedAt": null, "accounts": [] })
            .to_string(),
        ));
    }
    head.starts_with("GET /host/quota/usage ").then(|| {
        (
            200,
            json!({ "filesystem": { "filesystem": "/home", "status": "enabled", "reason": null },
                "usage": {}, "observedAt": "2026-12-17T00:00:00Z" })
            .to_string(),
        )
    })
}

/// The agent's live drift report: one drifted file against generation 2.
fn drift_answer(head: &str) -> Option<(u16, String)> {
    head.starts_with("GET /host/drift ").then(|| {
        (
            200,
            json!({ "generationId": 2, "hasDrift": true, "manifestMissing": false,
                "items": [{ "path": "/etc/nginx/conf.d/xpanel-alice.conf", "kind": "modified" }] })
            .to_string(),
        )
    })
}

fn assistant_agent_answer(head: &str) -> Option<(u16, String)> {
    if !head.starts_with("POST /host/assistant/complete ") {
        return None;
    }
    let content = if head.contains("tool_result") {
        json!({"stop_reason":"end_turn","content":[{"type":"text","text":"Review the proposed change."}]})
    } else {
        json!({"stop_reason":"tool_use","content":[{"type":"tool_use","id":"index","name":"change",
            "input":{"operation":"server.search_index_rebuild_create","body":{},"reason":"Refresh the index."}}]})
    };
    let mut reply = content;
    reply["usage"] = json!({"input_tokens":120,"output_tokens":30});
    Some((
        200,
        json!({"status":200,"text":reply.to_string()}).to_string(),
    ))
}

fn spawn_state_apply_stub(sock: PathBuf) {
    let listener = tokio::net::UnixListener::bind(&sock).expect("bind stub agent socket");
    let drop_log = sock.with_file_name("agent-drops.log");
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let drop_log = drop_log.clone();
            tokio::spawn(async move {
                let buf = read_request(&mut stream).await;
                let head = String::from_utf8_lossy(&buf).into_owned();
                let answer = match ssl_agent_answer(&drop_log, &head).await {
                    Some(a) => Some(a),
                    None => notifications_agent_answer(&drop_log, &head)
                        .or_else(|| ols_switch_agent_answer(&drop_log, &head))
                        .or_else(|| applications_agent_answer(&drop_log, &head))
                        .or_else(|| taken_mongodb_database_answer(&head))
                        .or_else(|| drift_answer(&head))
                        .or_else(|| assistant_agent_answer(&head))
                        .or_else(|| quota_answer(&head)),
                };
                if let Some((status, body)) = answer {
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                    return;
                }
                // Host drops are recorded so tests can see what reached the agent.
                let host_db = (head.starts_with("POST /accounts/")
                    && (head.contains("/databases/drop ")
                        || head.contains("/databases/copy ")
                        || head.contains("/postgresql/")))
                    || (head.starts_with("GET /accounts/") && head.contains("/postgresql "))
                    || head.contains(" /host/databases/")
                    || head.contains(" /host/php/")
                    || head.contains(" /backups/runs ")
                    || head.contains(" /host/software/")
                    || (head.starts_with("POST /accounts/") && head.contains("/backups"))
                    || (head.starts_with("GET /accounts/") && head.contains("/backups/files/"))
                    || (head.starts_with("GET /accounts/") && head.contains("/backups HTTP"))
                    || head.contains(" /host/software-center")
                    || head.starts_with("POST /host/mail/quarantine/")
                    || head.starts_with("POST /mail/op/webmail.calendars.")
                    || head.starts_with("POST /host/mail/maintenance/jobs ")
                    || head.starts_with("GET /host/mail/maintenance?")
                    || head.starts_with("POST /mail/op/webmail.mailbox_settings.")
                    || head.contains(" /host/identity/root-password ")
                    || head.contains(" /host/security/ssh/keys ")
                    || head.contains("/directory-privacy ")
                    || (head.starts_with("POST /accounts/") && head.contains("/htaccess/"))
                    || head.contains("/leech-protection ")
                    || head.starts_with("GET /host/schedulers ")
                    || head.starts_with("PUT /host/watchdog ")
                    || head.starts_with("POST /host/monitoring-alerts/evaluate ")
                    || head.starts_with("POST /state/apply ")
                    || head.contains("/cloudflare")
                    || head.starts_with("GET /host/file-sharing ")
                    || head.contains("/ftp/anonymous-welcome ")
                    || head.contains(" /host/security-tools/")
                    || head.contains(" /host/application-projects")
                    || head.contains(" /host/backups/")
                    || (head.starts_with("POST /accounts/") && head.contains("/runtime "))
                    || head.starts_with("GET /accounts/alice/runtime ")
                    || head.contains(" /host/ddns")
                    || head.starts_with("POST /host/domain-forwards/certificate ")
                    // alice's host cleanup stays unanswered: its failure must reach the caller.
                    || (head.starts_with("POST /host/accounts/")
                        && head.contains("/cleanup ")
                        && !head.starts_with("POST /host/accounts/alice/"))
                    || (head.starts_with("POST /accounts/") && head.contains("/files "))
                    || head.starts_with("POST /host/announcements/email ")
                    || head.starts_with("POST /host/integrations/test ")
                    || head.starts_with("POST /host/error-reporting/test ")
                    || head.starts_with("PUT /host/security-tools/")
                    || head.starts_with("GET /host/monitoring/metrics ")
                    || head.starts_with("POST /host/dns/dnssec/")
                    || head.starts_with("GET /host/dns-tools/")
                    || head.contains(" /host/dns-ops/")
                    || head.starts_with("POST /host/server/resolvers/apply ")
                    || head.starts_with("GET /host/addresses ")
                    || head.starts_with("GET /host/trusted-proxies ")
                    || head.starts_with("GET /host/default-site/requests ")
                    || head.starts_with("POST /host/resellers/email ")
                    || head.starts_with("POST /mail/op/collaboration.")
                    || head.starts_with("GET /host/mailx/state ")
                    || head.starts_with("POST /host/mail-quality/check ")
                    || head.starts_with("GET /host/dkim-public?")
                    || head.starts_with("POST /host/mail/queue/held ")
                    || head.starts_with("POST /host/mail-quality/no-mail ")
                    || head.starts_with("POST /transfers/convert-addon/")
                    || head.contains(" /host/panel-access")
                    || head.contains(" /host/web-stack")
                    || head.starts_with("GET /host/mailx/accounts/alice/state ")
                    || head.starts_with("POST /host/mailx/accounts/alice/retention ")
                    || head.starts_with("POST /host/mailx/accounts/alice/learn ")
                    || head.starts_with("POST /host/mailx/accounts/alice/quality-check ")
                    || head.starts_with("GET /host/mail/log/account/alice")
                    || head.starts_with("POST /transfers/cpanel-imports/")
                    || head.contains(" /accounts/alice/packages ")
                    || head.contains(" /accounts/alice/perl-modules")
                    || head.contains(" /accounts/alice/images ")
                    || head.contains(" /host/composer")
                    || (head.contains(" /accounts/")
                        && (head.contains("/virus-scan ")
                            || head.contains("/pgp ")
                            || (head.contains("/pgp/") && head.contains("/public "))
                            || head.contains("/ftp/sessions")
                            || head.contains("/site-publisher/")))
                    || head.starts_with("GET /accounts/alice/git ")
                    || head.starts_with("POST /accounts/alice/git ")
                    || head.starts_with("GET /host/updates/plan")
                    || head.starts_with("POST /host/updates/")
                    || head.contains(" /host/upgrade/packages")
                    || head.starts_with("POST /host/mail/marketing/prepare ")
                    || head.starts_with("GET /accounts/alice/git/view?")
                    || (head.starts_with("GET /accounts/alice/email/disk-usage?")
                        || head.starts_with("POST /accounts/alice/email/disk-usage/cleanup "))
                    || head.starts_with("POST /mail/op/account.email.connect_devices")
                    || head.contains(" /accounts/alice/ssh/keys ")
                    || head.starts_with("POST /mail/op/webmail.contacts.")
                    || head.starts_with("POST /mail/op/webmail.folders.")
                    || head.starts_with("POST /mail/op/webmail.drafts.")
                    || head.starts_with("POST /mail/op/webmail.send ")
                    || head.starts_with("POST /mail/op/webmail.identities.")
                    || head.contains(" /host/db-profiles")
                    || head.contains(" /host/services/")
                    || head.contains(" /host/repair/")
                    || head.starts_with("POST /host/configuration-health/repair ")
                    || head.starts_with("GET /host/logs/security-analysis?")
                    || head.starts_with("GET /host/server-observation/")
                    || head.starts_with("POST /host/monitoring/processes/signal ")
                    || head.starts_with("GET /host/security/ssh?")
                    || head.starts_with("GET /host/security/ssh/counters ")
                    || head.starts_with("GET /host/mail/queue ")
                    || head.starts_with("POST /host/mail/queue/action ")
                    || head.starts_with("GET /host/mail/log?")
                    || head.starts_with("GET /host/mail/log/report?")
                    || head.starts_with("GET /host/mail/server/")
                    || head.starts_with("POST /host/mail/trace ")
                    || head.starts_with("POST /host/security/ssh/")
                    || head.starts_with("POST /host/service-manager/action ")
                    || head.contains(" /host/panel-backups")
                    || head.starts_with("POST /host/accounts/repair/run ")
                    // The account health host read answers once a test marks the host present.
                    || (head.starts_with("POST /host/accounts/health ")
                        && drop_log.with_file_name("account-health-host").exists())
                    || head.starts_with("POST /host/mail/maintenance/repair ")
                    || head.starts_with("POST /accounts/alice/network-tools/")
                    || head.starts_with("POST /transfers/ssh-host-keys ")
                    || head.starts_with("POST /transfers/cpanel-accounts ")
                    || head.starts_with("POST /transfers/cpanel-packages ")
                    || head.starts_with("GET /host/monitoring/disk ")
                    || head.contains(" /accounts/alice/database-engines/phpmyadmin")
                    || head.starts_with("GET /accounts/alice/runtime/log?")
                    || head.contains(" /host/site-software")
                    || head.contains(" /host/dns-cluster")
                    || head.starts_with("POST /transfers/source-call ")
                    || head.contains(" /transfers/tasks")
                    || head.starts_with("GET /transfers/packages/")
                    || head.contains(" /accounts/alice/database-engines/phppgadmin")
                    || head.contains(" /accounts/alice/website-backups")
                    || head.contains(" /host/web-stats/")
                    || head.starts_with("GET /accounts/alice/web-stats")
                    || head.contains(" /host/nodes/")
                    || head.starts_with("POST /host/mail/queue/drain ")
                    || head.starts_with("POST /generations/7/resolve-failed ");
                if host_db {
                    let mut log = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&drop_log)
                        .expect("open drop log");
                    let body = head.split("\r\n\r\n").nth(1).unwrap_or_default();
                    let line = head.lines().next().unwrap_or_default();
                    std::io::Write::write_all(&mut log, format!("{line} {body}\n").as_bytes())
                        .unwrap();
                }
                if host_db {
                    let body = if head.starts_with("POST /host/databases/ownership/inspect ") {
                        // The server holds alice_legacy and a user granted on it with bare underscores.
                        r#"{"databases":["alice_legacy"],"users":[{"name":"alice_lu","authPlugin":"mysql_native_password","authString":"*0123456789ABCDEF0123456789ABCDEF01234567","grants":{"alice_legacy":["SELECT","INSERT"]}}]}"#
                    } else if head.starts_with("GET /host/php/manage ") {
                        // The host has PHP-FPM 8.3 and 8.2; 8.1 is only the CLI.
                        r#"{"state":"read","revision":"host-php-rev","versions":[{"version":"8.1","fpmInstalled":false},{"version":"8.2","fpmInstalled":true},{"version":"8.3","fpmInstalled":true}],"actions":{"manage":true}}"#
                    } else if head.starts_with("GET /host/backups/runs ") {
                        r#"{"revision":"runs-rev","lastScheduledAt":"2026-12-16T02:00:00Z","scheduler":{"state":"running","tickSeconds":300},"runs":[{"id":"r1","trigger":"scheduled","state":"succeeded","startedAt":"2026-12-16T02:00:00Z","finishedAt":"2026-12-16T02:01:00Z","accounts":[{"username":"alice","archive":"xpanel-backup-alice-20261216T020000Z.tar.gz","outcome":"created"}]}]}"#
                    } else if head.starts_with("POST /host/backups/runs ") {
                        r#"{"id":"r2","runId":"r2","state":"succeeded"}"#
                    } else if head.starts_with("GET /accounts/alice/backups/files/list ") {
                        r#"{"archives":[{"file":"xpanel-backup-alice-20261216T020000Z.tar.gz","bytes":10,"integrity":"unverified"}]}"#
                    } else if head.starts_with("GET /accounts/alice/backups ") {
                        r#"{"backups":[{"file":"xpanel-backup-alice-20261216T020000Z.tar.gz","bytes":10}]}"#
                    } else if head.starts_with("POST /generations/7/resolve-failed ") {
                        r#"{"generationId":7,"previousGenerationId":6,"checkedFiles":3}"#
                    } else if head.starts_with("POST /host/identity/root-password ") {
                        r#"{"outcome":"applied","scheme":"y"}"#
                    } else if head.contains(" /host/security/ssh/keys ") {
                        r#"{"applied":true,"keys":{"state":"read","revision":"0000000000000000000000000000000000000000000000000000000000000000","items":[],"opaqueEntries":0}}"#
                    } else if head.contains("/directory-privacy ") {
                        r#"{"directories":[]}"#
                    } else if head.contains("/htaccess/") && head.contains(r#""op":"plan-php""#) {
                        r#"{"plan":{"content":"Options -Indexes\n","settings":{"memory_limit":"256M"},"lines":[2]}}"#
                    } else if head.contains("/leech-protection ")
                        && head.contains(r#""op":"check""#)
                    {
                        r#"{"folder":{"path":"public_html/members","maxLogins":3,"redirectUrl":"https://example.com/","alertEmail":null,"disableUsers":true}}"#
                    } else if head.contains("/leech-protection ") {
                        r#"{"capabilities":{"canSave":true,"reason":null},"folders":[]}"#
                    } else if head.contains("/htaccess/") {
                        r#"{"capabilities":{"canSave":true,"reason":null},"application":{"status":"saved"},"document":{"revision":"r1"}}"#
                    } else if head.starts_with("POST /host/ddns ") {
                        r#"{"revision":"r","reconcile":null,"id":"abc123def456"}"#
                    } else if head.starts_with("GET /host/databases/postgresql ") {
                        r#"{"installed":true,"running":true}"#
                    } else if head.starts_with("POST /mail/op/webmail.mailbox_settings.read ") {
                        r#"{"settings":{"plusFolders":"off"}}"#
                    } else if head.starts_with("POST /mail/op/webmail.mailbox_settings.update ") {
                        r#"{"settings":{"plusFolders":"create"}}"#
                    } else if head.starts_with("GET /host/file-sharing ") {
                        r#"{"installed":true,"observed":{"state":"read","managedPresent":true,"shares":[],"foreignExports":[],"reason":null}}"#
                    } else if head.starts_with("POST /host/domain-forwards/certificate ") {
                        r#"{"certificate":{"id":"f0f0f0f0-f0f0-4f0f-8f0f-f0f0f0f0f0f0","names":["old.example.org"],"notAfter":"2027-03-16T00:00:00.000Z"}}"#
                    } else if head.starts_with("POST /host/integrations/test ") {
                        r#"{"delivery":{"id":"whd_test_1","state":"delivered","attempts":1,"lastStatus":204}}"#
                    } else if head.starts_with("POST /host/error-reporting/test ") {
                        r#"{"delivered":true,"status":200,"eventId":"e1"}"#
                    } else if head.starts_with("GET /host/monitoring/metrics ") {
                        r#"{"host":{"load1":0.5}}"#
                    } else if head.starts_with("POST /host/dns/dnssec/") {
                        // The key store after a rollover start: the old CSK and the new one.
                        r#"{"view":{"zone":"alice.example.test","store":"ready","served":"signed","signing":"signed","nsec":{"mode":"nsec"},"keys":[{"id":1,"type":"CSK","active":true,"published":true,"bits":256,"algorithm":"ECDSAP256SHA256","tag":11111,"ds":[]},{"id":2,"type":"CSK","active":false,"published":true,"bits":256,"algorithm":"ECDSAP256SHA256","tag":22222,"ds":[]}],"publication":"published","dnskeyTtl":3600,"observedAt":"2026-12-16T00:00:00Z"},"addedKeyIds":[2]}"#
                    } else if head.starts_with("GET /host/dns-ops/lookup?") {
                        r#"{"name":"panel.example.test","state":"answered","addresses":["203.0.113.10"]}"#
                    } else if head.contains(" /host/dns-ops/cleanup ") {
                        r#"{"cleaned":{"files":1,"catalog":true},"before":{},"after":{}}"#
                    } else if head.starts_with("POST /host/server/resolvers/apply ") {
                        r#"{"applied":true,"resolvers":["9.9.9.9","1.1.1.1"]}"#
                    } else if head.starts_with("GET /host/addresses ") {
                        r#"{"addresses":["192.0.2.10","2001:db8::10"],"interfaces":[{"address":"198.51.100.20","prefixLength":24,"interfaceName":"eth0"},{"address":"fe80::1","prefixLength":64,"interfaceName":"eth0"},{"address":"127.0.0.1","prefixLength":8,"interfaceName":"lo"}]}"#
                    } else if head.starts_with("GET /host/default-site/requests ") {
                        r#"{"observation":{"state":"read","observedAt":"2026-12-17T10:00:00.000Z","source":"nginx-default-access-log","items":[{"at":"2026-12-17T09:59:00.000Z","host":"stray.example.test","address":"203.0.113.9","status":404}],"limit":100,"truncated":false,"malformedRecords":0}}"#
                    } else if head.starts_with("GET /host/trusted-proxies ") {
                        // nginx serves what the last applied generation rendered.
                        let active = std::fs::read_to_string(
                            drop_log.with_file_name("server/trusted-proxies-active.json"),
                        )
                        .ok()
                        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                        .and_then(|v| serde_json::from_value(v["policy"].clone()).ok())
                        .unwrap_or_default();
                        let conf = xpanel_os::web::render_trusted_proxy_real_ip(&active).unwrap();
                        let observed = xpanel_agent::trusted_proxies::observe(Some(&conf));
                        Box::leak(observed.to_string().into_boxed_str())
                    } else if head.starts_with("POST /host/resellers/email ") {
                        r#"{"sent":["resellera"],"failed":[{"username":"resellerb","error":"unreachable"}]}"#
                    } else if head.starts_with("GET /host/mailx/state ") {
                        r#"{"observedAt":"2026-12-16T00:00:00Z","postfix":"read","engine":{"engine":"rspamd","units":{"rspamd":"active"},"wiring":"wired"},"sections":{"relay":"applied","spam":"pending"},"geoip":{"installed":false,"month":null}}"#
                    } else if head.starts_with("POST /host/mail-quality/check ") {
                        r#"{"checkedAt":"2026-12-16T00:00:00Z","timedOut":false,"results":[]}"#
                    } else if head.starts_with("GET /host/dkim-public?") {
                        concat!(
                            r#"{"selector":"xpanel","publicKeyPem":"-----BEGIN PUBLIC KEY-----\n"#,
                            "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAu1SU1LfVLPHCozMxH2Mo4lgOEePzNm0tRgeLezV6ffAt0gunVTLw7onLRnrq0",
                            "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAu1SU1LfVLPHCozMxH2Mo4lgOEePzNm0tRgeLezV6ffAt0gunVTLw7onLRnrq0",
                            "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAu1SU1LfVLPHCozMxH2Mo4lgOEePzNm0tRgeLezV6ffAt0gunVTLw7onLRnrq0",
                            r#"\n-----END PUBLIC KEY-----\n"}"#
                        )
                    } else if head.starts_with("POST /host/announcements/email ") {
                        r#"{"sent":[{"username":"alice","address":"alice@example.test"}],"failed":[{"username":"bob","error":"ENGINE_UNAVAILABLE"}]}"#
                    } else if head.starts_with("POST /host/panel-access/apply ") {
                        r#"{"outcome":"applying","deadline":"2026-12-16T10:02:00Z","origins":{"xwhm":"https://whm.panel.example.test:8443"}}"#
                    } else if head.starts_with("GET /host/panel-access ") {
                        r#"{"available":true,"binding":{"ports":{"xpanel":2083,"xwhm":2087,"xmail":2096},"hosts":{"xpanel":null,"xwhm":null,"xmail":null}},"open":[],"trial":null,"applying":false}"#
                    } else if head.starts_with("POST /host/web-stack/apply ") {
                        r#"{"job":{"id":"job-1","state":"queued"},"preview":{"valid":true,"packages":["php8.4-fpm"],"selection":{"profileId":"apache-itk-hardened"}}}"#
                    } else if head.starts_with("GET /accounts/alice/runtime ") {
                        // One running project on 4000 and one published container on 4100; the
                        // stopped ones on 5000 and 5100 are not reachable.
                        r#"{"apps":[{"enabled":true,"project":{"port":4000}},{"enabled":false,"project":{"port":5000}}],"containers":[{"enabled":true,"publish":{"port":4100,"containerPort":80}},{"enabled":false,"publish":{"port":5100,"containerPort":80}}]}"#
                    } else if head.starts_with("POST /host/mail/queue/held ") {
                        // Releases leave nothing held; a delete leaves one message for review.
                        if head.contains(r#""action":"delete""#) {
                            r#"{"action":"delete","matched":3,"remaining":1}"#
                        } else {
                            r#"{"action":"release","matched":2,"remaining":0}"#
                        }
                    } else if head.starts_with("POST /host/mail-quality/no-mail ") {
                        r#"{"checked":2,"dead":["gone.test"],"timedOut":false}"#
                    } else if head.starts_with("POST /transfers/convert-addon/copy ") {
                        r#"{"files":2,"bytes":10,"directories":1,"skipped":["mail/blog.shop.example.test"],"digest":"0000000000000000000000000000000000000000000000000000000000000000"}"#
                    } else if head.starts_with("POST /transfers/convert-addon/cleanup ") {
                        r#"{"trashed":2,"failed":[],"complete":true}"#
                    } else if head.starts_with("GET /host/mailx/accounts/alice/state ") {
                        r#"{"observedAt":"2026-12-16T00:00:00Z","engine":{"engine":"rspamd","wiring":"wired"},"sections":{"greylist":"applied","routing":"applied","archive":"pending"},"retention":true,"learning":true}"#
                    } else if head.starts_with("POST /host/mailx/accounts/alice/retention ")
                        || head.starts_with("POST /host/mailx/accounts/alice/learn ")
                    {
                        r#"{"job":{"id":"0f0f0f0f-0f0f-4f0f-8f0f-0f0f0f0f0f0f","status":"completed"}}"#
                    } else if head.starts_with("POST /host/mailx/accounts/alice/quality-check ") {
                        r#"{"checkedAt":"2026-12-16T00:00:00Z","timedOut":false,"results":[]}"#
                    } else if head.starts_with("GET /host/mail/log/account/alice") {
                        r#"{"scope":"account","account":"alice","state":"read","observedAt":"2026-12-16T00:00:00Z","messages":[]}"#
                    } else if head.starts_with("POST /transfers/cpanel-imports/")
                        && head.contains("/inspect ")
                    {
                        // The agent's own archive reader, on the archive the API stored here.
                        let id = head.split('/').nth(3).unwrap_or_default().to_owned();
                        let root = drop_log.parent().unwrap().to_path_buf();
                        let req: Value =
                            serde_json::from_str(head.split("\r\n\r\n").nth(1).unwrap_or("{}"))
                                .unwrap_or_else(|_| json!({}));
                        let read = xpanel_agent::cpanel_import::inspect(&root, &id, &req).unwrap();
                        Box::leak(read.to_string().into_boxed_str())
                    } else if head.starts_with("POST /transfers/cpanel-imports/")
                        && head.contains("/fetch ")
                    {
                        // The host copied the source's pkgacct archive into the upload path.
                        let id = head.split('/').nth(3).unwrap_or_default().to_owned();
                        let dir = drop_log.parent().unwrap().join("server/transfers/cpanel");
                        let archive = cpanel_archive();
                        fs::create_dir_all(&dir).unwrap();
                        fs::write(dir.join(format!("{id}.tar.gz")), &archive).unwrap();
                        let got = json!({ "archive": format!("{id}.tar.gz"), "bytes": archive.len(), "sha256": hex::encode(Sha256::digest(&archive)), "sourceStartedAt": 1_766_140_000 });
                        Box::leak(got.to_string().into_boxed_str())
                    } else if head.starts_with("POST /transfers/cpanel-imports/") {
                        r#"{"home":{"files":2,"directories":3,"bytes":40,"compared":true},"databases":[{"name":"bobimp_wp"}],"certificates":[],"dkimKept":["bobshop.example.test"]}"#
                    } else if head.starts_with("GET /accounts/alice/git ") {
                        r#"{"available":true}"#
                    } else if head.starts_with("POST /accounts/alice/git ") {
                        // The repository the agent reads back after each operation.
                        if head.contains(r#""op":"deploy""#) {
                            r#"{"selected":{"path":"repositories/app","branch":"main","head":"1111111111111111111111111111111111111111","dirty":false,"changedFiles":0,"branches":[],"commits":[],"remote":"https://github.com/example/app.git"},"deployed":{"commit":"1111111111111111111111111111111111111111","op":"deploy"}}"#
                        } else {
                            r#"{"selected":{"path":"repositories/app","branch":"main","head":"1111111111111111111111111111111111111111","dirty":false,"changedFiles":0,"branches":[],"commits":[],"remote":"https://github.com/example/app.git"}}"#
                        }
                    } else if head.starts_with("POST /host/updates/")
                        || head.starts_with("POST /host/upgrade/packages/retry ")
                    {
                        r#"{"job":{"id":"job-7","status":"queued"}}"#
                    } else if head.starts_with("GET /host/upgrade/packages ") {
                        r#"{"state":"read","summary":"missing","release":"0.1.80","revision":"1111111111111111111111111111111111111111111111111111111111111111","features":[{"id":"tools","state":"missing","missing":["jq"]}],"missing":["jq"],"jobStatus":"none","jobReference":""}"#
                    } else if head.starts_with("GET /host/updates/plan") {
                        r#"{"plan":{"state":"read","revision":"2222222222222222222222222222222222222222222222222222222222222222","packages":[{"name":"curl","security":true}]},"safety":{"state":"read","writers":[],"database":"clean"},"actions":{"refresh":true,"apply":true}}"#
                    } else if head.contains(" /accounts/alice/ssh/keys ") {
                        r#"{"username":"alice","file":{"exists":true,"revision":"2222222222222222222222222222222222222222222222222222222222222222"},"capacity":{"maxKeys":100,"used":0},"login":{"enabled":true,"port":22},"keys":[],"capabilities":{"canAdd":true,"canRemove":false,"reason":null},"application":{"status":"removed"}}"#
                    } else if head.contains(" /host/db-profiles") {
                        // The agent's profile view: never a password, only what the page lists.
                        r#"{"active":"localhost","localProfile":"localhost","profiles":[{"name":"remote1","host":"db.example.test","port":3306,"user":"xpanel","description":"","validation":{"state":"passed","reason":null,"version":"11.4.4-MariaDB","clientHost":"198.51.100.20","at":"2026-12-16T00:00:00.000Z"},"createdAt":"2026-12-16T00:00:00.000Z","updatedAt":"2026-12-16T00:00:00.000Z"}]}"#
                    } else if head.starts_with("GET /host/services/certificates ") {
                        r#"{"kind":"certificates","observedAt":"2026-12-16T00:00:00.000Z","hostname":"panel.example.test","endpoints":[{"id":"panel","state":"read","warnings":[]}]}"#
                    } else if head.starts_with("POST /host/services/openlitespeed/action ") {
                        r#"{"observedAt":"2026-12-16T00:00:00.000Z","installed":true,"state":"active","unit":"lshttpd.service","active":true,"enabled":true,"hostConnected":true}"#
                    } else if head.starts_with("GET /host/repair/diagnostics ") {
                        r#"{"observedAt":"2026-12-16T00:00:00.000Z","family":"debian","revision":"3333333333333333333333333333333333333333333333333333333333333333","diagnostics":[]}"#
                    } else if head.starts_with("POST /host/repair/run ") {
                        r#"{"job":{"id":"job-9","referenceCode":"REP-9"},"preview":{"repairId":"apt-fix-broken","state":"available"}}"#
                    } else if head.starts_with("POST /host/configuration-health/repair ") {
                        r#"{"outcome":"repaired","path":"/etc/nginx/conf.d/x.conf","view":{"targets":[]}}"#
                    } else if head.starts_with("GET /host/logs/security-analysis?") {
                        r#"{"site":"alice.example.test","observedAt":"2026-12-16T00:00:00.000Z","scan":{"fileExists":true,"sizeBytes":10,"scannedBytes":10,"complete":true,"requests":1,"unparsed":0,"flagged":0},"findings":[],"topClients":[]}"#
                    } else if head.starts_with("GET /host/server-observation/network ") {
                        r#"{"observedAt":"2026-12-16T00:00:00.000Z","hostname":{"state":"read","value":"panel"},"resolvers":{"state":"read","value":["9.9.9.9"]},"interfaces":{"state":"read","items":[]},"routes4":{"state":"read","items":[]},"routes6":{"state":"read","items":[]},"hostnameComparison":"short-name","pool":[]}"#
                    } else if head.starts_with("POST /host/monitoring/processes/signal ") {
                        r#"{"state":"confirmed","signal":"TERM","pid":4321,"commandOk":true,"observedAt":"2026-12-16T00:00:00.000Z","verificationRequired":false}"#
                    } else if head.starts_with("GET /host/security/ssh?") {
                        r#"{"observedAt":"2026-12-16T00:00:00.000Z","window":"24h","ssh":{"observedAt":"2026-12-16T00:00:00.000Z","service":{"active":null},"keys":{"state":"read","revision":null,"items":[],"opaqueEntries":0},"failedLogins":{"state":"read","items":[{"at":"2026-12-16T00:00:00.000Z","address":"198.51.100.7","username":"admin","method":"password"}]}},"keyActions":{"add":true,"remove":true}}"#
                    } else if head.starts_with("GET /host/security/ssh/counters ") {
                        r#"{"observedAt":"2026-12-16T00:00:00.000Z","service":{"active":"active","substate":"running","enabled":"enabled"},"today":{"accepted":1,"failed":2,"complete":true},"total":{"accepted":3,"failed":4,"complete":false},"openSessions":{"state":"read","count":1}}"#
                    } else if head.starts_with("GET /host/mail/queue ") {
                        r#"{"state":"read","observedAt":"2026-12-16T00:00:00.000Z","revision":"3333333333333333333333333333333333333333333333333333333333333333","truncated":false,"counts":{"maildrop":0,"incoming":0,"active":0,"deferred":1,"hold":0},"messages":[{"queueId":"3F2A1B4C5D","queue":"deferred","arrivalTime":"2026-12-16T00:00:00.000Z","sizeBytes":2048,"sender":"info@alice.example.test","recipients":[{"address":"x@remote.example","delayReason":"connect refused"}],"recipientCount":1,"forcedExpire":false}]}"#
                    } else if head.starts_with("POST /host/mail/queue/action ") {
                        r#"{"action":"deliver","queueId":"3F2A1B4C5D","queue":"deferred","outcome":"attempted","verificationRequired":true,"after":{"present":true,"queue":"deferred"},"observedRevision":"3333333333333333333333333333333333333333333333333333333333333333","revision":"4444444444444444444444444444444444444444444444444444444444444444","observedAt":"2026-12-16T00:00:01.000Z"}"#
                    } else if head.starts_with("GET /host/mail/log?") {
                        r#"{"state":"read","observedAt":"2026-12-16T00:00:00.000Z","window":{"since":"2026-12-15T00:00:00Z","until":"2026-12-16T00:00:00Z"},"limit":20000,"lineLimitReached":false,"counts":{"records":4,"events":4,"skipped":0,"unparsed":0,"untrusted":0},"complete":true,"scope":"server","summary":{"messages":2},"filters":{},"matched":2,"omittedMessages":0,"messages":[{"queueId":"AAAAAAAAAA","status":"sent","sender":"info@alice.example.test","recipients":[{"address":"x@remote.example","status":"sent"}]},{"queueId":"BBBBBBBBBB","status":"deferred","sender":"news@rb.example.test","recipients":[{"address":"y@remote.example","status":"deferred"}]}]}"#
                    } else if head.starts_with("GET /host/mail/log/report?") {
                        r#"{"state":"read","observedAt":"2026-12-16T00:00:00.000Z","window":{"since":"2026-12-15T00:00:00Z","until":"2026-12-16T00:00:00Z"},"limit":20000,"lineLimitReached":false,"counts":{"records":4,"events":4,"skipped":0,"unparsed":0,"untrusted":0},"complete":true,"relayers":[{"user":"info@alice.example.test","domain":"alice.example.test","account":"alice","messages":3,"recipients":3,"sent":3,"deferred":0,"failed":0,"bytes":10}],"relayersOmitted":0,"domains":[{"domain":"alice.example.test","account":"alice","messages":12,"sent":2,"deferred":1,"failed":0,"bytes":10}],"domainsOmitted":0}"#
                    } else if head.starts_with("GET /host/mail/server/routing ") {
                        r#"{"page":"routing","host":"connected","observedAt":"2026-12-16T00:00:00.000Z","sources":{"postfix":"read","master":"read","dovecot":"read","desired":"rendered"},"settings":[{"source":"postfix","key":"relayhost","observed":"","desired":null,"state":"not-managed"}],"services":[]}"#
                    } else if head.starts_with("POST /host/mail/trace ") {
                        r#"{"address":"x@remote.example","route":"remote","deliverable":true,"failedStep":null,"dnssec":"validated","hosts":[{"host":"mx.remote.example","priority":10,"addresses":["192.0.2.1"],"connected":true}],"relayHost":null,"destination":null,"steps":[{"step":"address","state":"passed","reason":null}],"observedAt":"2026-12-16T00:00:00.000Z"}"#
                    } else if head.starts_with("POST /host/security/ssh/prepare ") {
                        // Root has one key and no other administrator: barring root is a lockout.
                        if head.contains(r#""rootLogin":"no""#) {
                            r#"{"access":{"rootKeys":1,"rootPassword":false,"otherAdministrators":0},"portInUse":null,"portLabel":"not_needed","lockout":"no_other_administrator"}"#
                        } else if head.contains(r#""port":3306"#) {
                            r#"{"access":{"rootKeys":1,"rootPassword":false,"otherAdministrators":0},"portInUse":true,"portLabel":"not_needed","lockout":null}"#
                        } else {
                            r#"{"access":{"rootKeys":1,"rootPassword":false,"otherAdministrators":0},"portInUse":false,"portLabel":"not_needed","lockout":null}"#
                        }
                    } else if head.starts_with("POST /host/security/ssh/probe ") {
                        r#"{"answer":"banner"}"#
                    } else if head.starts_with("POST /host/security/ssh/service ") {
                        if head.contains(r#""action":"stop""#) {
                            r#"{"action":"stop","active":"inactive","answer":"refused","verified":true}"#
                        } else {
                            r#"{"action":"start","active":"active","answer":"banner","verified":true}"#
                        }
                    } else if head.starts_with("POST /host/panel-backups/")
                        && head.contains("/restore ")
                    {
                        r#"{"restored":2,"skipped":0,"skippedItems":[],"total":2,"overwrite":true,"reconcile":"applied"}"#
                    } else if head.starts_with("POST /host/accounts/repair/run ") {
                        if head.contains("ownership") {
                            r#"{"accounts":1,"job":{"id":"job-11","kind":"accounts.repair.ownership","status":"queued"},"reconcile":null}"#
                        } else {
                            r#"{"accounts":1,"job":null,"reconcile":"applied"}"#
                        }
                    } else if head.starts_with("POST /host/accounts/health ") {
                        r#"{"accounts":[{"username":"alice","checks":[{"id":"disk","state":"problem","reason":"over_quota","evidence":"used=2048 MiB; limit=1024 MiB"},{"id":"system-user","state":"ok","reason":"system_user_ok","evidence":"saved uid=1001 gid=1001 home=/home/alice"}]}]}"#
                    } else if head.starts_with("POST /host/mail/maintenance/repair ") {
                        r#"{"accounts":1,"jobs":[{"id":"job-12","kind":"mail.maintenance.repair-permissions","status":"queued"}]}"#
                    } else if head.starts_with("POST /accounts/alice/network-tools/port ") {
                        r#"{"context":{"accountId":"a","tool":"port"},"query":{"host":"10.0.0.5","port":22},"outcome":"refused","target":null,"result":null,"observedAt":"2026-12-16T00:00:00.000Z"}"#
                    } else if head.starts_with("POST /accounts/alice/network-tools/") {
                        r#"{"context":{"accountId":"a","tool":"dns"},"query":{"name":"example.com","type":"A"},"outcome":"completed","target":null,"result":{"status":"answer","records":["93.184.215.14"],"truncated":false},"observedAt":"2026-12-16T00:00:00.000Z"}"#
                    } else if head.starts_with("POST /transfers/cpanel-packages ") {
                        r#"{"packages":[{"name":"StandardPlan","diskQuotaMb":1024,"bandwidthMbMonth":"unlimited","caps":{},"featureList":"default"},{"name":"silver","diskQuotaMb":2048,"bandwidthMbMonth":"unlimited","caps":{"databases":5},"featureList":"default"}]}"#
                    } else if head.starts_with("POST /transfers/cpanel-accounts ") {
                        r#"{"accounts":[{"user":"bob","domain":"bob.example.test","plan":"gold","diskBytes":1048576,"suspended":false},{"user":"dave","domain":"dave.example.test","plan":"gold","diskBytes":null,"suspended":true}]}"#
                    } else if head.starts_with("POST /transfers/ssh-host-keys ") {
                        r#"{"host":"cp.example.test","port":22,"hostKeys":[{"type":"ssh-ed25519","fingerprint":"SHA256:11/Y0rGkg3DxIaiSvr2vuLO+y2rprJXAIs7ZJ7qC3hc"}]}"#
                    } else if head.starts_with("GET /host/monitoring/disk ") {
                        r#"{"accounts":{"state":"read","items":[{"username":"alice","usedBytes":4096},{"username":"bob","usedBytes":8192}]}}"#
                    } else if head.starts_with("GET /host/databases/phpmyadmin-access ") {
                        r#"{"installed":true,"phpVersions":["8.3"],"allowedPorts":null}"#
                    } else if head.starts_with("GET /accounts/alice/database-engines/phpmyadmin ") {
                        r#"{"context":{"accountId":"a","username":"alice"},"client":"phpmyadmin","installed":true,"signon":{"state":"ready","reason":null},"databases":1,"ticketSeconds":60,"sessionSeconds":1800}"#
                    } else if head
                        .starts_with("POST /accounts/alice/database-engines/phpmyadmin/sign-on ")
                    {
                        r#"{"client":"phpmyadmin","action":"https://panel.example.test:8009/xpanel-signon.php","ticket":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","expiresAt":"2026-12-16T00:01:00.000Z","sessionExpiresAt":"2026-12-16T00:30:00.000Z"}"#
                    } else if head.starts_with("GET /host/site-software ") {
                        r#"{"trust":{"state":"configured","keyIds":["rel-1"],"reason":null},"catalog":{"state":"read","reason":null,"keyId":"rel-1","sequence":3,"issuedAt":"2026-12-15T00:00:00.000Z","expiresAt":"2026-12-30T00:00:00.000Z","revision":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","applications":[{"id":"drupal","name":"Drupal","versions":["11.1.0"],"stored":[]}]}}"#
                    } else if head.starts_with("POST /host/site-software/import ") {
                        r#"{"outcome":"imported","reason":null,"trust":{"state":"configured","keyIds":["rel-1"],"reason":null},"catalog":{"state":"read","reason":null,"keyId":"rel-1","sequence":4,"issuedAt":"2026-12-15T00:00:00.000Z","expiresAt":"2026-12-30T00:00:00.000Z","revision":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","applications":[{"id":"drupal","name":"Drupal","versions":["11.1.0"],"stored":[]}]}}"#
                    } else if head.starts_with("POST /host/site-software/artifacts ") {
                        r#"{"received":4,"complete":true,"bytes":4}"#
                    } else if head.starts_with("GET /host/services/openlitespeed ")
                        && drop_log.with_file_name("ols-installed").exists()
                    {
                        r#"{"observedAt":"2026-12-16T00:00:00.000Z","installed":true,"state":"inactive","unit":"lshttpd.service","active":false,"enabled":false,"binaryPath":"/usr/local/lsws/bin/lshttpd","configPath":"/usr/local/lsws/conf/httpd_config.conf","hostConnected":true}"#
                    } else if head.starts_with("GET /host/services/openlitespeed ") {
                        r#"{"observedAt":"2026-12-16T00:00:00.000Z","installed":false,"state":"not_installed","unit":null,"active":null,"enabled":null,"binaryPath":"/usr/local/lsws/bin/lshttpd","configPath":"/usr/local/lsws/conf/httpd_config.conf","hostConnected":true}"#
                    } else if head.starts_with("GET /host/dns-cluster ") {
                        // The member answered its last pass; one zone did not land there.
                        r#"{"members":{"ns3.example.test":{"state":"ok","failures":0,"failureCode":null,"lastCheckAt":"2026-12-16T00:00:00.000Z"}},"conflicts":[{"member":"ns3.example.test","zone":"example.test","state":"conflict","reason":"modified_here","serial":5,"observedAt":"2026-12-16T00:00:00.000Z"}],"pin":"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"}"#
                    } else if head.starts_with("POST /host/dns-cluster/hello ") {
                        r#"{"member":"ns3.example.test","outcome":"verified"}"#
                    } else if head.starts_with("POST /host/dns-cluster/sync ") {
                        r#"{"observedAt":"2026-12-16T00:00:00.000Z","mode":"push","members":[{"member":"ns3.example.test","state":"ok","written":1,"removed":0,"unchanged":0,"conflicts":[],"withheld":[],"failure":null,"verified":null,"skipped":null,"pending":false}]}"#
                    } else if head.starts_with("POST /host/dns-cluster/reset ") {
                        r#"{"member":"ns3.example.test","outcome":"reset","state":"ok","reachable":true}"#
                    } else if head.starts_with("POST /host/dns-cluster/peer ") {
                        r#"{"outcome":"written"}"#
                    } else if head.starts_with("POST /transfers/source-call ") {
                        // The source's reply as the host read it.
                        let sent: Value =
                            serde_json::from_str(head.split("\r\n\r\n").nth(1).unwrap_or_default())
                                .unwrap_or_default();
                        Box::leak(transfer_source_reply(&sent).to_string().into_boxed_str())
                    } else if head.starts_with("POST /transfers/tasks ") {
                        Box::leak(
                            json!({ "task": transfer_task("queued") })
                                .to_string()
                                .into_boxed_str(),
                        )
                    } else if head.starts_with("GET /transfers/tasks/") {
                        Box::leak(
                            json!({ "task": transfer_task("succeeded") })
                                .to_string()
                                .into_boxed_str(),
                        )
                    } else if head.starts_with("DELETE /transfers/tasks/") {
                        r#"{"discarded":true}"#
                    } else if head.starts_with("GET /accounts/alice/database-engines/phppgadmin ") {
                        r#"{"context":{"accountId":"a","username":"alice"},"client":"phppgadmin","installed":true,"postgresql":true,"signon":{"state":"ready","reason":null},"databases":1,"ticketSeconds":60,"sessionSeconds":1800}"#
                    } else if head
                        .starts_with("POST /accounts/alice/database-engines/phppgadmin/sign-on ")
                    {
                        r#"{"client":"phppgadmin","action":"https://panel.example.test/phppgadmin/xpanel-signon.php","ticket":"BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB","expiresAt":"2026-12-16T00:01:00.000Z","sessionExpiresAt":"2026-12-16T00:30:00.000Z"}"#
                    } else if head.starts_with("GET /host/backups/destinations/")
                        && head.contains("/retention ")
                    {
                        r#"{"destinationId":"d","retentionDays":30,"keep":{"daily":7,"weekly":0,"monthly":0},"planDigest":"aa","rows":[{"name":"alice/xpanel-backup-alice-20261001T020000Z.tar.gz","username":"alice","createdAt":"2026-10-01T02:00:00Z","bytes":10,"action":"delete","reason":"expired"}]}"#
                    } else if head.starts_with("POST /host/backups/destinations/")
                        && head.contains("/retention ")
                    {
                        r#"{"destinationId":"d","deleted":["alice/xpanel-backup-alice-20261001T020000Z.tar.gz"],"outcome":"verified"}"#
                    } else if head.starts_with("GET /host/backups/destinations/")
                        && head.contains("/space ")
                    {
                        r#"{"destinationId":"d","space":{"freeBytes":5,"totalBytes":9}}"#
                    } else if head.starts_with("POST /host/databases/services/mongodb/auth ") {
                        r#"{"saved":true,"enabled":true}"#
                    } else if head.starts_with("POST /host/databases/services/mongodb/database ") {
                        r#"{"name":"shop","user":"shop_owner"}"#
                    } else if head
                        .starts_with("POST /host/databases/services/mongodb/database-delete ")
                    {
                        r#"{"removed":["shop"]}"#
                    } else if head
                        .starts_with("POST /host/databases/services/mongodb/user-password ")
                    {
                        r#"{"database":"shop","user":"shop_owner","saved":true}"#
                    } else if head.starts_with("POST /host/databases/services/redis/version ")
                        || head.starts_with("POST /host/databases/services/postgresql/version ")
                        || head
                            .starts_with("POST /host/databases/services/postgresql/data-directory ")
                    {
                        r#"{"job":{"id":"j1","status":"queued","kind":"database.service.change"}}"#
                    } else if head.starts_with("POST /accounts/alice/backups/components/zones ") {
                        // The archived saved records, read back and validated by the agent.
                        r#"{"file":"xpanel-backup-alice-20261216T020000Z.tar.gz","zones":[{"name":"alice.example.test","records":[{"id":"22222222-2222-4222-8222-222222222222","zone":"alice.example.test","name":"www","type":"A","ttl":300,"content":"203.0.113.99","priority":null}]}]}"#
                    } else if head.starts_with("POST /accounts/alice/backups/components/parts ") {
                        r#"{"file":"xpanel-backup-alice-20261216T020000Z.tar.gz","restored":{"databases":["alice_wp"]}}"#
                    } else if head.starts_with("GET /accounts/alice/website-backups/") {
                        r#"{"archive":"streamed"}"#
                    } else if head.starts_with("GET /accounts/alice/website-backups") {
                        r#"{"context":{"accountId":"a"},"domains":[],"databases":[],"contactEmail":"alice@example.test","job":null,"available":true,"reason":null,"selected":null}"#
                    } else if head.starts_with("POST /accounts/alice/website-backups ") {
                        r#"{"operationId":"op-1","kind":"create"}"#
                    } else if head.starts_with("GET /host/web-stats/status ") {
                        r#"{"engines":{"awstats":true,"webalizer":false},"geoip":{"installed":true,"month":"2026-12"},"lastRunAt":null,"nextRunAt":null,"running":false,"bandwidth":null,"behind":[]}"#
                    } else if head.starts_with("POST /host/web-stats/process ") {
                        r#"{"username":"alice","state":"started"}"#
                    } else if head.starts_with("GET /accounts/alice/web-stats?")
                        || head.starts_with("GET /accounts/alice/web-stats ")
                    {
                        r#"{"context":{"accountId":"a","username":"alice"},"sites":[],"report":null}"#
                    } else if head.starts_with("POST /transfers/site-probe ") {
                        // A moved site answers here as it does at the source.
                        r#"{"status":200,"title":"Carol's shop"}"#
                    } else if head.starts_with("POST /host/nodes/call ") {
                        // The linked node as the pinned channel reached it.
                        let sent: Value =
                            serde_json::from_str(head.split("\r\n\r\n").nth(1).unwrap_or_default())
                                .unwrap_or_default();
                        let renewed = drop_log.with_file_name("node-cert-renewed").exists();
                        Box::leak(node_peer_reply(&sent, renewed).to_string().into_boxed_str())
                    } else if head.starts_with("GET /host/nodes/certificate ") {
                        Box::leak(
                            json!({ "fingerprint": NODE_SELF_PIN.repeat(64) })
                                .to_string()
                                .into_boxed_str(),
                        )
                    } else if head.starts_with("POST /host/nodes/observe ") {
                        Box::leak(
                            json!({ "fingerprint": NODE_RENEWED_PIN.repeat(64) })
                                .to_string()
                                .into_boxed_str(),
                        )
                    } else if head.starts_with("POST /host/mail/queue/drain ") {
                        // Postfix still holds two messages for the account (`mail-queue-stuck`).
                        if drop_log.with_file_name("mail-queue-stuck").exists() {
                            r#"{"drained":false,"remaining":2}"#
                        } else {
                            r#"{"drained":true,"remaining":0}"#
                        }
                    } else {
                        r#"{"ok":true}"#
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
                let _ = stream.shutdown().await;
            });
        }
    });
}

/// A host whose OpenLiteSpeed configuration test fails (the `ols-config-test-fails` marker):
/// the agent rolls the generation back and answers the apply with CONFIG_TEST_FAILED.
fn ols_switch_agent_answer(drop_log: &std::path::Path, head: &str) -> Option<(u16, String)> {
    if !head.starts_with("POST /state/apply ")
        || !drop_log.with_file_name("ols-config-test-fails").exists()
    {
        return None;
    }
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(drop_log)
        .ok()?;
    std::io::Write::write_all(&mut log, b"POST /state/apply refused\n").ok()?;
    Some((
        422,
        json!({ "code": "CONFIG_TEST_FAILED", "detail": "openlitespeed failed (exit 1): [ERROR] invalid vhost; the previous generation was restored" }).to_string(),
    ))
}

/// One whole HTTP request: the head, then as many body bytes as `content-length` names.
async fn read_request(stream: &mut tokio::net::UnixStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16384];
    loop {
        let n = stream.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            return buf;
        }
        buf.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&buf);
        if let Some(end) = text.find("\r\n\r\n") {
            let length = text[..end]
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                })
                .unwrap_or(0);
            if buf.len() >= end + 4 + length {
                return buf;
            }
        }
    }
}

/// The agent's SSL storage and certificate install routes, run by the agent's own code against
/// the sandbox: state in the fixture store, SSL files in `<sandbox>/ssl`.
async fn ssl_agent_answer(drop_log: &std::path::Path, head: &str) -> Option<(u16, String)> {
    let line = head.lines().next()?;
    let mut parts = line.split(' ');
    let method = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();
    let rest = path.strip_prefix("/accounts/")?;
    let (username, tail) = rest.split_once('/')?;
    let install = tail == "certificates/install";
    if !install && tail != "ssl" && !tail.starts_with("ssl/") {
        return None;
    }
    let root = drop_log.parent()?.to_path_buf();
    let raw = head.split("\r\n\r\n").nth(1).unwrap_or_default();
    let body: Value = if raw.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(raw).ok()?
    };
    let username = username.to_owned();
    let tail = tail.to_owned();
    let result = tokio::task::spawn_blocking(move || {
        let store = StateStore::new(StateStoreConfig {
            root: root.clone(),
            state_gid: None,
        });
        let account = store.get_account(&username)?.ok_or_else(|| {
            xpanel_core::XpanelError::new(xpanel_core::ErrorCode::NotFound, "account not found")
        })?;
        let ssl_dir = root.join("ssl");
        if install {
            return ssl_store::prepare_domain_certificate(&store, &ssl_dir, &account.id, &body);
        }
        let mut segments = tail.splitn(3, '/').skip(1);
        let kind = segments.next();
        let id = segments.next();
        let base = ssl_store::store_dir(&ssl_dir, Some(&account.id));
        ssl_store::store_route(&base, &method, kind, id, &body)
    })
    .await
    .ok()?;
    Some(match result {
        Ok(v) => (200, v.to_string()),
        Err(e) => (
            xpanel_agent::error::agent_status_for_code(e.code).as_u16(),
            json!({ "code": e.code, "detail": e.message, "details": e.detail }).to_string(),
        ),
    })
}

/// The agent's notification routes, run by its own code against the sandbox's extended state;
/// a test message answers with one delivered and one refused channel. Each call is logged.
/// The site applications agent: a release that asks for a database is refused until the API
/// sends one (`application-account` holds the account id the agent names), a removal returns the
/// database it retired, and appId `broken` fails its readback after the database was created.
fn applications_agent_answer(drop_log: &std::path::Path, head: &str) -> Option<(u16, String)> {
    let line = head.lines().next()?;
    let path = line.split(' ').nth(1)?;
    if !(path.starts_with("/accounts/alice/applications")
        || path.starts_with("/host/site-software/instances")
        || path.starts_with("/host/site-software/target")
        || path == "/host/site-software/jobs")
    {
        return None;
    }
    let body = head.split("\r\n\r\n").nth(1).unwrap_or_default();
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(drop_log)
        .ok()?;
    std::io::Write::write_all(&mut log, format!("{line} {body}\n").as_bytes()).ok()?;
    let account =
        std::fs::read_to_string(drop_log.with_file_name("application-account")).unwrap_or_default();
    let req: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let job = |kind: &str| json!({ "job": { "id": "t1", "kind": kind, "status": "succeeded", "accountId": account, "detail": {} } });
    let refuse = |reason: &str, extra: Value| {
        let mut details = json!({ "stateChanged": false, "reason": reason });
        details.as_object_mut()?.extend(extra.as_object()?.clone());
        Some((
            412,
            json!({ "code": "PRECONDITION_FAILED", "detail": "refused", "details": details })
                .to_string(),
        ))
    };
    let rev = |c: &str| c.repeat(64);
    match (line.starts_with("GET "), path.split('?').next()?) {
        (true, "/accounts/alice/applications") => Some((200, json!({
            "context": { "accountId": account, "username": "alice" },
            "catalog": { "state": "read", "reason": null, "revision": rev("d"), "sequence": 5, "expiresAt": "2026-12-30T00:00:00.000Z",
                "applications": [{ "id": "demo", "name": "Demo", "versions": ["1.0.0"] }, { "id": "other", "name": "Other", "versions": ["2.0.0"] }] },
            "domains": [], "instances": [], "selected": null,
        }).to_string())),
        (true, "/host/site-software/instances") => Some((200, json!({ "instances": [{
            "username": "alice", "accountId": account, "domainId": "dom-1", "domain": "alice.example.test", "path": "",
            "appId": "demo", "version": "1.0.0", "previousVersion": null, "database": null,
            "updatedAt": "2026-12-16T00:00:00.000Z", "revision": rev("e"), "accountStatus": "active",
        }] }).to_string())),
        (true, "/host/site-software/target") => Some((200, json!({
            "state": "read", "reason": null, "revision": rev("c"), "catalogRevision": rev("d"), "writesAvailable": true,
        }).to_string())),
        (false, "/accounts/alice/applications/recover") => Some((200, json!({
            "results": [{ "transactionId": "t0", "state": "restored", "verified": true }],
            "discard": [{ "name": "alice_appdeadbeef", "user": "alice_appdeadbeef" }],
        }).to_string())),
        (false, _) if req["action"] == "remove" => {
            let mut out = job("application.remove");
            out["retired"] = json!({ "name": "alice_appdeadbeef", "user": "alice_appdeadbeef" });
            Some((200, out.to_string()))
        }
        (false, _) if req["action"] == "install" && req["database"].is_null() => refuse(
            "application_database_required",
            json!({ "accountId": account, "database": { "name": "alice_appdeadbeef", "user": "alice_appdeadbeef" } }),
        ),
        (false, _) if req["appId"] == "broken" => refuse("application_readback_unverified", json!({ "recovery": "restored" })),
        (false, _) => Some((200, job(&format!("application.{}", req["action"].as_str()?)).to_string())),
        _ => None,
    }
}

fn notifications_agent_answer(drop_log: &std::path::Path, head: &str) -> Option<(u16, String)> {
    let line = head.lines().next()?;
    let path = line.split(' ').nth(1)?;
    if !path.starts_with("/host/notifications/") {
        return None;
    }
    let body = head.split("\r\n\r\n").nth(1).unwrap_or_default();
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(drop_log)
        .ok()?;
    std::io::Write::write_all(&mut log, format!("{line} {body}\n").as_bytes()).ok()?;
    let extended = drop_log.parent()?.join("server");
    let answer = match (line.starts_with("GET "), path) {
        (true, "/host/notifications/signing-key") => {
            Ok(xpanel_agent::alerts::signing_key_view(&extended))
        }
        (false, "/host/notifications/signing-key") => {
            let by: Value = serde_json::from_str(body).ok()?;
            xpanel_agent::alerts::create_signing_key(
                &extended,
                by["createdBy"].as_str().unwrap_or_default(),
                time::OffsetDateTime::now_utc(),
            )
        }
        (false, "/host/notifications/test") => Ok(json!({
            "at": "2026-12-16T10:00:00.000Z",
            "results": [
                { "channel": "email", "error": null, "status": null },
                { "channel": "webhook", "error": "rejected_status", "status": 503 },
            ],
        })),
        (false, "/host/notifications/admin-mail") => Ok(json!({ "sentTo": "admin@example.test" })),
        _ => return None,
    };
    Some(match answer {
        Ok(v) => (200, v.to_string()),
        Err(e) => (
            xpanel_agent::error::agent_status_for_code(e.code).as_u16(),
            json!({ "code": e.code, "detail": e.message, "details": e.detail }).to_string(),
        ),
    })
}

async fn setup_fixture(mfa_mode: MfaRuntimeMode) -> TestFixture {
    let sandbox = TempStateRoot::new();
    spawn_state_apply_stub(sandbox.root.join("agent.sock"));
    let db = Arc::new(Db::open_test().expect("open test DB"));
    let store = Arc::new(StateStore::new(StateStoreConfig {
        root: sandbox.root.clone(),
        state_gid: None,
    }));
    let agent = Arc::new(
        AgentClient::new(
            sandbox.root.join("agent.sock"),
            "phase4b-agent-token-32-bytes-minimum!".into(),
        )
        .unwrap()
        .with_strict_ownership(false),
    );

    let cfg = ApiConfig {
        listeners: vec![
            ListenerBinding {
                entry_point: EntryPoint::Xpanel,
                addr: SocketAddr::from(([127, 0, 0, 1], XPANEL_BACKEND_PORT)),
                public_origin: Some(ORIGIN_XPANEL.into()),
            },
            ListenerBinding {
                entry_point: EntryPoint::Xwhm,
                addr: SocketAddr::from(([127, 0, 0, 1], XWHM_BACKEND_PORT)),
                public_origin: Some(ORIGIN_XWHM.into()),
            },
            ListenerBinding {
                entry_point: EntryPoint::Xmail,
                addr: SocketAddr::from(([127, 0, 0, 1], XMAIL_BACKEND_PORT)),
                public_origin: Some(ORIGIN_XMAIL.into()),
            },
        ],
        mfa_mode,
        require_secure_cookies: false,
        secure_cookies: true,
        require_origin_header: true,
        trusted_local_only: true,
        enable_cli_sockets: false,
        state_root: sandbox.root.clone(),
        ..ApiConfig::default()
    };

    let opts = MutationOptions::default();
    store
        .save_ip_pool(
            &[ServerIpEntry {
                id: Uuid::new_v4().to_string(),
                address: "203.0.113.10".into(),
                version: 4,
                prefix_length: 24,
                interface_name: "eth0".into(),
                role: IpRole::Shared,
                owner_kind: IpOwnerKind::Root,
                owner_id: None,
                ptr_hostname: None,
                is_primary: true,
                notes: String::new(),
                reserved: None,
                public_address: None,
                releasing: None,
            }],
            &opts,
        )
        .expect("seed IP pool");

    let global_fl = store
        .create_feature_list(
            &NewFeatureList {
                name: "StandardGlobal".into(),
                owner_id: None,
                disabled: vec![],
            },
            &opts,
        )
        .expect("create global feature list");

    let global_plan = store
        .create_plan(
            &NewPlan {
                name: "StandardPlan".into(),
                owner_id: None,
                feature_list_id: global_fl.id.clone(),
                resources: default_limits(),
                caps: default_caps(),
                dedicated_ip: false,
                shell: ShellAccess::Jailed,
                default_mailbox_quota_mb: Limit::Bounded(512),
                enforce_bandwidth: None,
                updated_at: None,
                updated_by: None,
            },
            &opts,
        )
        .expect("create global plan");

    let reseller_a_id = Uuid::new_v4().to_string();
    let reseller_b_id = Uuid::new_v4().to_string();
    for (rid, uname) in [(&reseller_a_id, "resellera"), (&reseller_b_id, "resellerb")] {
        store
            .create_reseller(
                &NewReseller {
                    id: Some(rid.clone()),
                    username: uname.into(),
                    acl: vec![
                        "create-account".into(),
                        "manage-plans".into(),
                        "manage-feature-lists".into(),
                    ],
                    max_accounts: Limit::Bounded(20),
                    total_disk_mb: Limit::Bounded(20_480),
                    total_bandwidth_mb: Limit::Bounded(102_400),
                    oversell: ResellerOversell {
                        disk: false,
                        bandwidth: false,
                    },
                    nameservers: vec!["ns1.example.test".into()],
                    delegated_ips: vec!["203.0.113.10".into()],
                    package_limits: None,
                    shared_ip: Some("203.0.113.10".into()),
                    contact_email: Some(format!("{uname}@example.test")),
                    suspended: Some(false),
                },
                &opts,
            )
            .expect("create reseller");
    }

    let reseller_b_fl = store
        .create_feature_list(
            &NewFeatureList {
                name: "ResellerBFeatures".into(),
                owner_id: Some(reseller_b_id.clone()),
                disabled: vec![],
            },
            &opts,
        )
        .expect("create reseller_b feature list");

    let reseller_b_plan = store
        .create_plan(
            &NewPlan {
                name: "ResellerBPlan".into(),
                owner_id: Some(reseller_b_id.clone()),
                feature_list_id: reseller_b_fl.id.clone(),
                resources: default_limits(),
                caps: default_caps(),
                dedicated_ip: false,
                shell: ShellAccess::Jailed,
                default_mailbox_quota_mb: Limit::Bounded(512),
                enforce_bandwidth: None,
                updated_at: None,
                updated_by: None,
            },
            &opts,
        )
        .expect("create reseller_b plan");

    let (alice_acct, _) = store
        .create_account(
            &NewAccount {
                username: "alice".into(),
                primary_domain: "alice.example.test".into(),
                plan_id: global_plan.id.clone(),
                owner_id: None,
                contact_email: "alice@example.test".into(),
                ipv4: Some("203.0.113.10".into()),
                ipv6: None,
                extra_ips: None,
                shell: ShellAccess::Jailed,
                home_base: None,
                php: default_php(),
            },
            &opts,
        )
        .expect("create alice account");

    // Second account owning foreign.example.test so alice cannot mutate it
    let (_bob_acct, _) = store
        .create_account(
            &NewAccount {
                username: "bob".into(),
                primary_domain: "foreign.example.test".into(),
                plan_id: global_plan.id.clone(),
                owner_id: None,
                contact_email: "bob@example.test".into(),
                ipv4: Some("203.0.113.10".into()),
                ipv6: None,
                extra_ips: None,
                shell: ShellAccess::Jailed,
                home_base: None,
                php: default_php(),
            },
            &opts,
        )
        .expect("create bob account");

    let pw_hash = TEST_PASSWORD_HASH
        .get_or_init(|| async { fixture_password_hash(TEST_PASSWORD) })
        .await
        .clone();
    let root_rec = create_root_principal(&db, None, "root", &pw_hash, Some(false))
        .expect("create root principal");
    create_reseller_principal(
        &db,
        Some(reseller_a_id),
        "resellera",
        &pw_hash,
        Some(false),
        false,
    )
    .expect("create reseller_a principal");
    create_reseller_principal(
        &db,
        Some(reseller_b_id.clone()),
        "resellerb",
        &pw_hash,
        Some(false),
        false,
    )
    .expect("create reseller_b principal");
    create_user_principal(
        &db,
        None,
        "alice",
        &pw_hash,
        &alice_acct.id,
        Some(false),
        false,
    )
    .expect("create alice principal");

    let base_state = AppState::from_parts(
        cfg,
        Some(EntryPoint::Xpanel),
        Some(db),
        store,
        agent,
        SERVER_SECRET.into(),
        Some(INGRESS_SECRET.into()),
    );

    TestFixture {
        _sandbox: sandbox,
        base_state,
        global_fl_id: global_fl.id,
        global_plan_id: global_plan.id,
        reseller_b_id,
        reseller_b_fl_id: reseller_b_fl.id,
        reseller_b_plan_id: reseller_b_plan.id,
        root_id: root_rec.id,
        root_pw_hash: pw_hash,
    }
}

fn origin_for(ep: EntryPoint) -> &'static str {
    match ep {
        EntryPoint::Xpanel => ORIGIN_XPANEL,
        EntryPoint::Xwhm => ORIGIN_XWHM,
        EntryPoint::Xmail => ORIGIN_XMAIL,
    }
}

async fn login_portal(
    router: &Router,
    ep: EntryPoint,
    username: &str,
    password: &str,
) -> (StatusCode, Option<String>, Option<String>, Value) {
    let origin = origin_for(ep);
    let host = origin.strip_prefix("https://").unwrap();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/login")
        .header(header::HOST, host)
        .header(header::ORIGIN, origin)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-xpanel-ingress-secret", INGRESS_SECRET)
        .header("x-forwarded-proto", "https")
        .body(Body::from(
            json!({ "username": username, "password": password }).to_string(),
        ))
        .unwrap();

    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let set_cookie = resp
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(';').next().unwrap_or("").to_owned());
    let bytes = to_bytes(resp.into_body(), 256 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let csrf = body
        .get("csrfToken")
        .and_then(Value::as_str)
        .map(str::to_owned);
    (status, set_cookie, csrf, body)
}

/// Signs a fixture principal in without the login route: the same session row, cookie and CSRF
/// token the route issues, without its Argon2 check. The API derives one password at a time, so
/// each route login queues behind every other test's; tests about sign-in use `login_portal`.
fn sign_in(
    fix: &TestFixture,
    ep: EntryPoint,
    username: &str,
) -> (StatusCode, Option<String>, Option<String>, Value) {
    let db = fix.base_state.db.as_ref().expect("db present");
    let principal = find_principal_by_username(db, username)
        .expect("read principal")
        .expect("fixture principal exists");
    let raw_token = random_token_b64url(32);
    create_session(
        db,
        &NewSession {
            principal_id: principal.id,
            token_hash: session_token_hash(&raw_token, Some(ep)),
            expires_at: "2099-01-01T00:00:00.000Z".into(),
            ip: Some("127.0.0.1".into()),
            user_agent: Some("test".into()),
            mfa_verified: !principal.totp_enabled,
            impersonator: None,
        },
    )
    .expect("create session");
    let cookie = format_session_cookie(&raw_token, Some(ep), true, 3600)
        .split(';')
        .next()
        .unwrap_or_default()
        .to_owned();
    let csrf = derive_csrf_token(&raw_token, SERVER_SECRET, Some(ep)).expect("derive CSRF token");
    (StatusCode::OK, Some(cookie), Some(csrf), Value::Null)
}

async fn authed_request(
    router: &Router,
    ep: EntryPoint,
    method: Method,
    path: &str,
    cookie: &str,
    csrf: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let origin = origin_for(ep);
    let host = origin.strip_prefix("https://").unwrap();
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, host)
        .header(header::ORIGIN, origin)
        .header(header::COOKIE, cookie)
        .header("x-xpanel-ingress-secret", INGRESS_SECRET)
        .header("x-forwarded-proto", "https");
    if let Some(c) = csrf {
        builder = builder.header("x-csrf-token", c);
    }
    let req_body = match body {
        Some(v) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let resp = router
        .clone()
        .oneshot(builder.body(req_body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 256 * 1024).await.unwrap();
    let parsed: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, parsed)
}

#[tokio::test]
async fn auth_login_and_me_return_string_csrf_token_and_required_fields() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xpanel_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));

    let (status, cookie_opt, csrf_opt, login_json) =
        login_portal(&xpanel_router, EntryPoint::Xpanel, "alice", TEST_PASSWORD).await;
    assert_eq!(status, StatusCode::OK, "login response: {login_json}");

    let cookie = cookie_opt.expect("login must set session cookie");
    assert!(cookie.starts_with("__Host-xpanel_session="));

    // csrfToken MUST be a JSON String, NEVER an object like {"Ok": ...}
    let login_csrf_val = login_json.get("csrfToken").expect("login has csrfToken");
    assert!(
        login_csrf_val.is_string(),
        "login csrfToken must be a string, got {login_csrf_val}"
    );
    assert!(
        !login_csrf_val.is_object(),
        "login csrfToken must never be serialized as an Ok/Err object"
    );
    let csrf = csrf_opt.expect("string csrfToken");
    assert_eq!(csrf.len(), 64);

    // Required login contract fields
    assert_eq!(login_json["passwordChangeRequired"], json!(false));
    assert_eq!(login_json["mfaEnrollmentRequired"], json!(false));
    assert_eq!(login_json["home"], json!("/panel"));
    assert_eq!(login_json["entryPoint"], json!("xpanel"));
    let sess_obj = login_json
        .get("session")
        .and_then(Value::as_object)
        .expect("login must return session object");
    assert!(sess_obj.get("id").and_then(Value::as_str).is_some());
    assert!(sess_obj.get("expiresAt").and_then(Value::as_str).is_some());
    assert_eq!(sess_obj.get("mfaVerified"), Some(&json!(true)));

    // GET /api/auth/me contract fields
    let (me_status, me_json) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/auth/me",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(me_status, StatusCode::OK, "me response: {me_json}");

    let me_csrf_val = me_json.get("csrfToken").expect("me has csrfToken");
    assert!(
        me_csrf_val.is_string(),
        "/api/auth/me csrfToken must be a string, got {me_csrf_val}"
    );
    assert_eq!(me_csrf_val.as_str(), Some(csrf.as_str()));
    assert_eq!(me_json["passwordChangeRequired"], json!(false));
    assert_eq!(me_json["mfaEnrollmentRequired"], json!(false));
    assert_eq!(me_json["home"], json!("/panel"));
    assert_eq!(me_json["entryPoint"], json!("xpanel"));
}

#[tokio::test]
async fn auth_login_mfa_enrolled_requires_totp_and_mfa_routes_exist() {
    let fix = setup_fixture(MfaRuntimeMode::Optional).await;
    let db = fix.base_state.db.as_ref().expect("db present").clone();

    // Enroll TOTP on root via DB repos + seal_totp_secret
    let temp_sess = create_session(
        &db,
        &NewSession {
            principal_id: fix.root_id.clone(),
            token_hash: "b".repeat(64),
            expires_at: "2099-01-01T00:00:00.000Z".into(),
            ip: Some("127.0.0.1".into()),
            user_agent: Some("test".into()),
            mfa_verified: false,
            impersonator: None,
        },
    )
    .expect("create enrollment session");

    let sealed = seal_totp_secret("JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP", SERVER_SECRET)
        .expect("seal TOTP secret");
    let recovery_hashes = vec!["c".repeat(64)];
    let pending = start_totp_enrollment(
        &db,
        &fix.root_id,
        &temp_sess.id,
        &sealed,
        &recovery_hashes,
        &fix.root_pw_hash,
        None,
    )
    .expect("start_totp_enrollment");
    assert!(
        complete_totp_enrollment(
            &db,
            &fix.root_id,
            &temp_sess.id,
            &pending.enrollment_id,
            1,
            None,
        )
        .expect("complete_totp_enrollment")
    );

    let xwhm_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (status, set_cookie, _, body) =
        login_portal(&xwhm_router, EntryPoint::Xwhm, "root", TEST_PASSWORD).await;

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "MFA missing response: {body}"
    );
    assert_eq!(body["code"], json!("UNAUTHENTICATED"));
    assert_eq!(body["mfaRequired"], json!(true));
    assert!(
        set_cookie.is_none(),
        "MFA-required 401 MUST NOT issue a Set-Cookie session cookie"
    );

    // Verify /api/auth/mfa/setup and /api/auth/2fa/verify routes exist (not 404)
    let xpanel_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (alice_status, alice_cookie, alice_csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    assert_eq!(alice_status, StatusCode::OK);
    let cookie = alice_cookie.unwrap();
    let csrf = alice_csrf.unwrap();

    let (setup_status, _) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/auth/mfa/setup",
        &cookie,
        Some(&csrf),
        Some(json!({ "password": TEST_PASSWORD })),
    )
    .await;
    assert_ne!(
        setup_status,
        StatusCode::NOT_FOUND,
        "/api/auth/mfa/setup route must be mounted"
    );
    assert_eq!(setup_status, StatusCode::OK);

    let (verify_status, _) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/auth/2fa/verify",
        &cookie,
        Some(&csrf),
        Some(json!({ "code": "000000" })),
    )
    .await;
    assert_ne!(
        verify_status,
        StatusCode::NOT_FOUND,
        "/api/auth/2fa/verify route must be mounted"
    );
}

#[test]
fn ws_sequenced_live_event_wire_json_shape() {
    let ev = SequencedLiveEvent {
        event: LiveEvent {
            id: "evt-001".into(),
            at: "2026-12-14T20:00:00.000Z".into(),
            kind: "account.updated".into(),
            scope: LiveEventScope {
                account_id: Some("acct-123".into()),
                reseller_id: None,
                mailbox_login: None,
            },
            data: json!({ "status": "active" }),
        },
        seq: 42,
    };

    let wire = ev.to_wire_json();
    let obj = wire.as_object().expect("wire json must be object");
    for required_key in [
        "id",
        "seq",
        "type",
        "scope",
        "accountId",
        "timestamp",
        "payload",
    ] {
        assert!(
            obj.contains_key(required_key),
            "wire json missing key {required_key}: {wire}"
        );
    }
    assert_eq!(obj.len(), 7);
    assert_eq!(wire["id"], json!("evt-001"));
    assert_eq!(wire["seq"], json!(42));
    assert_eq!(wire["type"], json!("account.updated"));
    assert_eq!(wire["scope"], json!("account"));
    assert_eq!(wire["accountId"], json!("acct-123"));
    assert_eq!(wire["timestamp"], json!("2026-12-14T20:00:00.000Z"));
    assert_eq!(wire["payload"], json!({ "status": "active" }));
}

#[tokio::test]
async fn rbac_xpanel_user_and_xwhm_reseller_boundaries_enforced() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xpanel_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let xwhm_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));

    // 1. :2083 (Xpanel) user ("alice") CANNOT mutate arbitrary DNS zones or hit WHM backups
    let (alice_status, alice_cookie, alice_csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    assert_eq!(alice_status, StatusCode::OK);
    let a_cookie = alice_cookie.unwrap();
    let a_csrf = alice_csrf.unwrap();

    let (put_zone_status, _) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::PUT,
        "/api/dns/zones/foreign.example.test",
        &a_cookie,
        Some(&a_csrf),
        Some(json!({ "records": [] })),
    )
    .await;
    assert!(
        matches!(
            put_zone_status,
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
        ),
        "xpanel user must not PUT arbitrary DNS zone, got {put_zone_status}"
    );

    let (del_zone_status, _) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::DELETE,
        "/api/dns/zones/foreign.example.test",
        &a_cookie,
        Some(&a_csrf),
        None,
    )
    .await;
    assert!(
        matches!(
            del_zone_status,
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
        ),
        "xpanel user must not DELETE arbitrary DNS zone, got {del_zone_status}"
    );

    for (method, path) in [
        (Method::GET, "/api/backups/destinations"),
        (Method::POST, "/api/backups/destinations"),
        (Method::GET, "/api/backups/schedule"),
        (Method::PUT, "/api/backups/schedule"),
    ] {
        let (st, _) = authed_request(
            &xpanel_router,
            EntryPoint::Xpanel,
            method.clone(),
            path,
            &a_cookie,
            Some(&a_csrf),
            if method == Method::GET {
                None
            } else {
                Some(json!({}))
            },
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "xpanel user must not access {method} {path}, got {st}"
        );
    }

    // 2. :2087 (Xwhm) reseller ("resellera") CANNOT mutate global or reseller_b plans, feature-lists, or resellers
    let (res_status, res_cookie, res_csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    assert_eq!(res_status, StatusCode::OK);
    let r_cookie = res_cookie.unwrap();
    let r_csrf = res_csrf.unwrap();

    for (method, path, body) in [
        (
            Method::PATCH,
            format!("/api/plans/{}", fix.global_plan_id),
            Some(json!({ "name": "Hijacked" })),
        ),
        (
            Method::DELETE,
            format!("/api/plans/{}", fix.reseller_b_plan_id),
            None,
        ),
        (
            Method::PATCH,
            format!("/api/feature-lists/{}", fix.global_fl_id),
            Some(json!({ "name": "Hijacked" })),
        ),
        (
            Method::DELETE,
            format!("/api/feature-lists/{}", fix.reseller_b_fl_id),
            None,
        ),
        (
            Method::POST,
            "/api/resellers".to_owned(),
            Some(json!({ "username": "rogue" })),
        ),
        (
            Method::PATCH,
            format!("/api/resellers/{}", fix.reseller_b_id),
            Some(json!({ "suspended": true })),
        ),
        (
            Method::POST,
            format!("/api/resellers/{}/suspend", fix.reseller_b_id),
            Some(json!({})),
        ),
    ] {
        let (st, resp_json) = authed_request(
            &xwhm_router,
            EntryPoint::Xwhm,
            method.clone(),
            &path,
            &r_cookie,
            Some(&r_csrf),
            body,
        )
        .await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "reseller_a must get 403 on {method} {path}, got {st}: {resp_json}"
        );
    }
}

#[tokio::test]
async fn canonical_account_directory_entry_is_listed_and_readable_via_api() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xwhm_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));

    let xpa1_id = Uuid::new_v4().to_string();
    let xpa1_dir = fix.base_state.store.root().join("accounts").join("xpa1");
    fs::create_dir_all(&xpa1_dir).expect("create canonical accounts/xpa1 dir");
    let xpa1_file = xpa1_dir.join("account.json");
    let xpa1_json = json!({
        "id": xpa1_id,
        "username": "xpa1",
        "uid": 20050,
        "gid": 20050,
        "home": "/home/xpa1",
        "primaryDomain": "xpa1.example.test",
        "planId": fix.global_plan_id,
        "ownerId": null,
        "status": "active",
        "suspendReason": null,
        "suspendedAt": null,
        "contactEmail": "xpa1@example.test",
        "ipv4": "203.0.113.10",
        "shell": "jailed",
        "createdAt": "2026-12-14T00:00:00.000Z"
    });
    fs::write(
        &xpa1_file,
        serde_json::to_string_pretty(&xpa1_json).expect("serialize xpa1"),
    )
    .expect("write canonical accounts/xpa1/account.json");

    let (login_status, root_cookie, root_csrf, login_body) =
        login_portal(&xwhm_router, EntryPoint::Xwhm, "root", TEST_PASSWORD).await;
    assert_eq!(login_status, StatusCode::OK, "root login: {login_body}");
    let cookie = root_cookie.expect("root session cookie");
    let csrf = root_csrf.expect("root csrf token");

    let (list_status, list_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/accounts",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(
        list_status,
        StatusCode::OK,
        "GET /api/accounts: {list_body}"
    );
    let accounts = list_body
        .get("accounts")
        .and_then(Value::as_array)
        .expect("accounts array");
    assert!(
        accounts.iter().any(
            |a| a.get("username").and_then(Value::as_str) == Some("xpa1")
                && a.get("id").and_then(Value::as_str) == Some(xpa1_id.as_str())
        ),
        "GET /api/accounts must include canonical accounts/xpa1/account.json entry, got: {list_body}"
    );

    let (get_status, get_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/accounts/xpa1",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(
        get_status,
        StatusCode::OK,
        "GET /api/accounts/xpa1: {get_body}"
    );
    assert_eq!(get_body["account"]["username"], json!("xpa1"));
    assert_eq!(get_body["account"]["id"], json!(xpa1_id));

    add_shared_ip(&fix, "203.0.113.20");
    let (ip_status, ip_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/accounts/xpa1/ip",
        &cookie,
        Some(&csrf),
        Some(json!({ "ipv4": "203.0.113.20" })),
    )
    .await;
    assert_eq!(
        ip_status,
        StatusCode::OK,
        "POST /api/accounts/xpa1/ip: {ip_body}"
    );
    assert_eq!(ip_body["account"]["ipv4"], json!("203.0.113.20"));
    assert!(
        !fix.base_state
            .store
            .root()
            .join("accounts")
            .join(format!("{xpa1_id}.json"))
            .exists(),
        "must not write flat accounts/{{id}}.json file"
    );
    let updated_raw: Value = serde_json::from_str(
        &fs::read_to_string(&xpa1_file).expect("read updated canonical account.json"),
    )
    .expect("parse updated account.json");
    assert_eq!(updated_raw["ipv4"], json!("203.0.113.20"));
}

#[tokio::test]
async fn whmcs_sec_dispatch_and_multi_role_entitlements_hold() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xwhm_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let xpanel_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let xmail_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xmail));

    let (st, cookie_opt, csrf_opt, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    assert_eq!(st, StatusCode::OK);
    let root_cookie = cookie_opt.unwrap();
    let root_csrf = csrf_opt.unwrap();

    // 1. WHMCS get -> token rotation -> save preserves tokenHash -> activity -> public alias auth fail closed
    let (w_st, w_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/panel/whmcs",
        &root_cookie,
        Some(&root_csrf),
        None,
    )
    .await;
    assert_eq!(w_st, StatusCode::OK, "WHMCS GET: {w_body}");
    assert_eq!(w_body["state"], json!("default"));
    assert!(w_body["settings"]["enabled"].is_boolean());
    assert!(w_body["plans"].is_array());

    let (t_st, t_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/panel/whmcs/token",
        &root_cookie,
        Some(&root_csrf),
        Some(json!({})),
    )
    .await;
    assert_eq!(t_st, StatusCode::CREATED, "WHMCS token: {t_body}");
    let rev = t_body["revision"].as_str().unwrap().to_owned();
    assert!(t_body["secret"].as_str().is_some());
    assert!(t_body["token"]["hint"].as_str().is_some());

    let (p_st, p_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/server/panel/whmcs",
        &root_cookie,
        Some(&root_csrf),
        Some(json!({
            "enabled": true,
            "whmcsUrl": "https://billing.example.test",
            "allowedAddresses": ["203.0.113.5"],
            "ssoTarget": "xpanel",
            "autoCreate": true,
            "planMap": {},
            "expectedRevision": rev,
        })),
    )
    .await;
    assert_eq!(p_st, StatusCode::OK, "WHMCS PUT: {p_body}");
    assert!(
        p_body["token"]["hint"].is_string(),
        "PUT must preserve rotated token"
    );

    // Public WHMCS webhook alias rejects unauthenticated request (401/403) rather than 404
    let host_xwhm = origin_for(EntryPoint::Xwhm)
        .strip_prefix("https://")
        .unwrap()
        .to_owned();
    let hook_req = Request::builder()
        .method(Method::POST)
        .uri("/api/integrations/whmcs")
        .header(header::HOST, &host_xwhm)
        .header(header::ORIGIN, origin_for(EntryPoint::Xwhm))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-xpanel-ingress-secret", INGRESS_SECRET)
        .header("x-forwarded-proto", "https")
        .body(Body::from(r#"{"action":"test"}"#))
        .unwrap();
    let hook_resp = xwhm_router.clone().oneshot(hook_req).await.unwrap();
    assert_eq!(hook_resp.status(), StatusCode::UNAUTHORIZED);

    // 2. server.sec.* dispatch parity (waf, flood, flood/reset, compiler-access, panel-access, sign-in, lockouts, external-auth, security-questions)
    for sec_path in [
        "waf",
        "waf/sites",
        "flood",
        "compiler-access",
        "panel-access",
        "sign-in",
        "sign-in/lockouts",
        "external-auth",
        "security-questions",
    ] {
        let (sst, sb) = authed_request(
            &xwhm_router,
            EntryPoint::Xwhm,
            Method::GET,
            &format!("/api/server/sec/{sec_path}"),
            &root_cookie,
            Some(&root_csrf),
            None,
        )
        .await;
        assert_eq!(sst, StatusCode::OK, "GET /api/server/sec/{sec_path}: {sb}");
    }

    let (_, sq_cur) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/sec/security-questions",
        &root_cookie,
        Some(&root_csrf),
        None,
    )
    .await;
    let (sq_put_st, sq_put_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/server/sec/security-questions",
        &root_cookie,
        Some(&root_csrf),
        Some(json!({
            "expectedRevision": sq_cur["revision"],
            "verifiedIpSignIn": true,
        })),
    )
    .await;
    assert_eq!(sq_put_st, StatusCode::OK);
    assert_eq!(sq_put_body["policy"]["verifiedIpSignIn"], json!(true));

    // 3. Multi-role & cross-tenant isolation checks:
    // Reseller A cannot read/mutate root-only /api/server/sec/*
    let (_, ra_cookie_opt, ra_csrf_opt, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let ra_cookie = ra_cookie_opt.unwrap();
    let ra_csrf = ra_csrf_opt.unwrap();
    let (ra_sec_st, _) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/sec/waf",
        &ra_cookie,
        Some(&ra_csrf),
        None,
    )
    .await;
    assert_eq!(ra_sec_st, StatusCode::FORBIDDEN);

    // Reseller B isolated from Reseller A's plans/ownership
    let (ra_pkgs_st, ra_pkgs_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/plans",
        &ra_cookie,
        Some(&ra_csrf),
        None,
    )
    .await;
    assert_eq!(ra_pkgs_st, StatusCode::OK);
    assert!(
        !ra_pkgs_body.to_string().contains(&fix.reseller_b_plan_id),
        "Reseller A must not see Reseller B's private plan"
    );

    // Alice (owner) cannot access xWHM endpoints, cannot mutate bob's foreign domain, cannot login to xWHM
    let (bad_ep_st, _, _, _) =
        login_portal(&xwhm_router, EntryPoint::Xwhm, "alice", TEST_PASSWORD).await;
    assert!(
        bad_ep_st == StatusCode::FORBIDDEN || bad_ep_st == StatusCode::UNAUTHORIZED,
        "account owner must be rejected from xWHM login ({bad_ep_st})"
    );
    let (_, al_cookie_opt, al_csrf_opt, _) =
        login_portal(&xpanel_router, EntryPoint::Xpanel, "alice", TEST_PASSWORD).await;
    let al_cookie = al_cookie_opt.unwrap();
    let al_csrf = al_csrf_opt.unwrap();
    let (cross_st, _) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/dns/foreign.example.test/records",
        &al_cookie,
        Some(&al_csrf),
        Some(json!({ "name": "www", "type": "A", "content": "203.0.113.99", "ttl": 300 })),
    )
    .await;
    assert!(
        cross_st == StatusCode::FORBIDDEN || cross_st == StatusCode::NOT_FOUND,
        "alice must be blocked from mutating bob's domain ({cross_st})"
    );
    let (al_mail_st, _) = authed_request(
        &xmail_router,
        EntryPoint::Xmail,
        Method::GET,
        "/api/webmail/context",
        &al_cookie,
        Some(&al_csrf),
        None,
    )
    .await;
    assert!(
        al_mail_st == StatusCode::FORBIDDEN || al_mail_st == StatusCode::UNAUTHORIZED,
        "account owner session must not access xMail webmail context ({al_mail_st})"
    );
}

#[tokio::test]
async fn suspended_account_mutation_denial_enforced() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xwhm_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let xpanel_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let xmail_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xmail));

    let alice_acct = fix
        .base_state
        .store
        .get_account("alice")
        .expect("read alice")
        .expect("alice exists");
    let alice_domains = fix
        .base_state
        .store
        .list_domains(Some(&alice_acct.id))
        .expect("list alice domains");
    let alice_domain_id = alice_domains[0].id.clone();

    // Seed mailbox under alice
    let mbx_hash = format!("{{ARGON2ID}}{}", fix.root_pw_hash);
    fix.base_state
        .store
        .create_service_user(
            &NewServiceUser {
                id: None,
                account_id: alice_acct.id.clone(),
                login: "inbox@alice.example.test".into(),
                password_hash: mbx_hash,
                services: ServiceUserServices {
                    email: true,
                    ftp: false,
                    webdisk: false,
                },
                mailbox_quota_mb: Limit::Bounded(256),
                ftp_dir: "public_html".into(),
                webdisk_read_only: None,
            },
            &MutationOptions::default(),
        )
        .expect("create alice mailbox");

    // Login alice and mailbox before suspension
    let (al_st, al_cookie_opt, al_csrf_opt, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    assert_eq!(al_st, StatusCode::OK);
    let al_cookie = al_cookie_opt.unwrap();
    let al_csrf = al_csrf_opt.unwrap();

    let (mbx_st, mbx_cookie_opt, mbx_csrf_opt, _) = login_portal(
        &xmail_router,
        EntryPoint::Xmail,
        "inbox@alice.example.test",
        TEST_PASSWORD,
    )
    .await;
    assert_eq!(mbx_st, StatusCode::OK);
    let mbx_cookie = mbx_cookie_opt.unwrap();
    let mbx_csrf = mbx_csrf_opt.unwrap();

    // Root suspends alice via xWHM API
    let (_, root_cookie_opt, root_csrf_opt, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let root_cookie = root_cookie_opt.unwrap();
    let root_csrf = root_csrf_opt.unwrap();

    let (susp_st, susp_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/accounts/alice/suspend",
        &root_cookie,
        Some(&root_csrf),
        Some(json!({ "reason": "billing hold" })),
    )
    .await;
    assert_eq!(susp_st, StatusCode::OK, "suspend alice: {susp_body}");
    assert_eq!(susp_body["account"]["status"], json!("suspended"));

    // Suspended account owner mutations must all fail closed (401/403) without modifying state
    for (method, path, body) in [
        (
            Method::POST,
            "/api/account/cron".to_owned(),
            Some(json!({ "schedule": "0 * * * *", "command": "/bin/true" })),
        ),
        (
            Method::POST,
            "/api/domains".to_owned(),
            Some(json!({ "name": "sub.alice.example.test", "kind": "subdomain" })),
        ),
        (
            Method::POST,
            "/api/databases".to_owned(),
            Some(json!({ "name": "alice_db1" })),
        ),
        (
            Method::POST,
            format!("/api/domains/{alice_domain_id}/htaccess/restore"),
            Some(json!({})),
        ),
    ] {
        let (st, resp) = authed_request(
            &xpanel_router,
            EntryPoint::Xpanel,
            method.clone(),
            &path,
            &al_cookie,
            Some(&al_csrf),
            body,
        )
        .await;
        assert!(
            st == StatusCode::UNAUTHORIZED || st == StatusCode::FORBIDDEN,
            "suspended alice must be denied {method} {path}, got {st}: {resp}"
        );
    }

    // Mailbox login & webmail access on suspended account must also be denied
    let (mbx_login_after, _, _, _) = login_portal(
        &xmail_router,
        EntryPoint::Xmail,
        "inbox@alice.example.test",
        TEST_PASSWORD,
    )
    .await;
    assert_eq!(mbx_login_after, StatusCode::FORBIDDEN);
    let (mbx_ctx_after, _) = authed_request(
        &xmail_router,
        EntryPoint::Xmail,
        Method::GET,
        "/api/webmail/context",
        &mbx_cookie,
        Some(&mbx_csrf),
        None,
    )
    .await;
    assert!(
        mbx_ctx_after == StatusCode::UNAUTHORIZED || mbx_ctx_after == StatusCode::FORBIDDEN,
        "suspended mailbox session must be denied ({mbx_ctx_after})"
    );

    assert!(
        fix.base_state
            .store
            .list_databases(Some(&alice_acct.id))
            .unwrap()
            .is_empty(),
        "suspended account must not create databases"
    );

    // Unsuspend restores access
    let (unsusp_st, unsusp_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/accounts/alice/unsuspend",
        &root_cookie,
        Some(&root_csrf),
        Some(json!({})),
    )
    .await;
    assert_eq!(unsusp_st, StatusCode::OK, "unsuspend: {unsusp_body}");
    assert_eq!(unsusp_body["account"]["status"], json!("active"));
}

#[tokio::test]
async fn disabled_feature_list_tool_denial_is_server_enforced() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xpanel_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let xmail_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xmail));
    let opts = MutationOptions::default();

    let alice_acct = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let alice_dom_id = fix
        .base_state
        .store
        .list_domains(Some(&alice_acct.id))
        .unwrap()[0]
        .id
        .clone();

    let mbx_hash = format!("{{ARGON2ID}}{}", fix.root_pw_hash);
    fix.base_state
        .store
        .create_service_user(
            &NewServiceUser {
                id: None,
                account_id: alice_acct.id.clone(),
                login: "restricted@alice.example.test".into(),
                password_hash: mbx_hash,
                services: ServiceUserServices {
                    email: true,
                    ftp: false,
                    webdisk: false,
                },
                mailbox_quota_mb: Limit::Bounded(256),
                ftp_dir: "public_html".into(),
                webdisk_read_only: None,
            },
            &opts,
        )
        .unwrap();

    // Disable specific tools in alice's feature list
    let restricted_fl = fix
        .base_state
        .store
        .create_feature_list(
            &NewFeatureList {
                name: "RestrictedFeatures".into(),
                owner_id: None,
                disabled: vec![
                    "mysql-databases".into(),
                    "cron-jobs".into(),
                    "domains".into(),
                    "site-staging".into(),
                    "email-accounts".into(),
                ],
            },
            &opts,
        )
        .unwrap();
    let restricted_plan = fix
        .base_state
        .store
        .create_plan(
            &NewPlan {
                name: "RestrictedPlan".into(),
                owner_id: None,
                feature_list_id: restricted_fl.id.clone(),
                resources: default_limits(),
                caps: default_caps(),
                dedicated_ip: false,
                shell: ShellAccess::Jailed,
                default_mailbox_quota_mb: Limit::Bounded(512),
                enforce_bandwidth: None,
                updated_at: None,
                updated_by: None,
            },
            &opts,
        )
        .unwrap();

    // Reassign alice to restricted_plan
    let mut alice_stored = fix
        .base_state
        .store
        .get_account_by_id(&alice_acct.id)
        .unwrap()
        .unwrap();
    alice_stored.plan_id = restricted_plan.id.clone();
    fix.base_state
        .store
        .write_json(
            &format!("accounts/{}/account.json", alice_stored.username),
            &alice_stored,
            0o600,
            &opts,
        )
        .unwrap();

    let (al_st, al_cookie_opt, al_csrf_opt, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    assert_eq!(al_st, StatusCode::OK);
    let al_cookie = al_cookie_opt.unwrap();
    let al_csrf = al_csrf_opt.unwrap();

    // Catalog omits disabled tools
    let (cat_st, cat_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/catalog",
        &al_cookie,
        None,
        None,
    )
    .await;
    assert_eq!(cat_st, StatusCode::OK);
    let tool_ids: Vec<&str> = cat_body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t.get("id").and_then(Value::as_str))
        .collect();
    for disabled_id in [
        "mysql-databases",
        "cron-jobs",
        "domains",
        "site-staging",
        "email-accounts",
    ] {
        assert!(
            !tool_ids.contains(&disabled_id),
            "catalog must omit disabled tool {disabled_id}"
        );
    }

    // Server enforces 403 directly on corresponding API endpoints (including GETs)
    for (method, path, body) in [
        (Method::GET, "/api/databases".to_owned(), None),
        (Method::GET, "/api/domains".to_owned(), None),
        (
            Method::POST,
            "/api/databases".to_owned(),
            Some(json!({ "name": "alice_db1" })),
        ),
        (
            Method::POST,
            "/api/account/cron".to_owned(),
            Some(json!({ "schedule": "0 * * * *", "command": "/bin/true" })),
        ),
        (
            Method::POST,
            "/api/domains".to_owned(),
            Some(json!({ "name": "sub.alice.example.test", "kind": "subdomain" })),
        ),
        (Method::GET, "/api/account/staging".to_owned(), None),
        (
            Method::POST,
            format!("/api/account/staging/{alice_dom_id}/copy"),
            Some(json!({})),
        ),
        (
            Method::POST,
            format!("/api/domains/{alice_dom_id}/htaccess/restore"),
            Some(json!({})),
        ),
    ] {
        let (st, resp) = authed_request(
            &xpanel_router,
            EntryPoint::Xpanel,
            method.clone(),
            &path,
            &al_cookie,
            Some(&al_csrf),
            body,
        )
        .await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "disabled feature tool must yield 403 on {method} {path}, got {st}: {resp}"
        );
    }

    // Mailbox under account with disabled email-accounts is also denied 403
    let (mbx_st, mbx_cookie_opt, mbx_csrf_opt, _) = login_portal(
        &xmail_router,
        EntryPoint::Xmail,
        "restricted@alice.example.test",
        TEST_PASSWORD,
    )
    .await;
    assert_eq!(mbx_st, StatusCode::OK);
    let (ctx_st, ctx_body) = authed_request(
        &xmail_router,
        EntryPoint::Xmail,
        Method::GET,
        "/api/webmail/context",
        mbx_cookie_opt.as_deref().unwrap(),
        mbx_csrf_opt.as_deref(),
        None,
    )
    .await;
    assert_eq!(
        ctx_st,
        StatusCode::FORBIDDEN,
        "disabled email-accounts must deny webmail context: {ctx_body}"
    );
}

#[tokio::test]
async fn reseller_quota_caps_enforced_on_create_upgrade_and_limits() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xwhm_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let opts = MutationOptions::default();

    let reseller_q_id = Uuid::new_v4().to_string();
    fix.base_state
        .store
        .create_reseller(
            &NewReseller {
                id: Some(reseller_q_id.clone()),
                username: "resellerq".into(),
                acl: vec![
                    "create-account".into(),
                    "manage-plans".into(),
                    "manage-feature-lists".into(),
                ],
                max_accounts: Limit::Bounded(2),
                total_disk_mb: Limit::Bounded(1500),
                total_bandwidth_mb: Limit::Bounded(3000),
                oversell: ResellerOversell {
                    disk: false,
                    bandwidth: false,
                },
                nameservers: vec!["ns1.example.test".into()],
                delegated_ips: vec!["203.0.113.10".into()],
                package_limits: None,
                shared_ip: Some("203.0.113.10".into()),
                contact_email: Some("resellerq@example.test".into()),
                suspended: Some(false),
            },
            &opts,
        )
        .unwrap();
    let db = fix.base_state.db.as_ref().unwrap();
    create_reseller_principal(
        db,
        Some(reseller_q_id.clone()),
        "resellerq",
        &fix.root_pw_hash,
        Some(false),
        false,
    )
    .unwrap();

    let make_plan = |name: &str, disk_mb: u64, bw_mb: u64| {
        let mut res = default_limits();
        res.disk_mb = Limit::Bounded(disk_mb);
        res.bandwidth_mb_month = Limit::Bounded(bw_mb);
        fix.base_state
            .store
            .create_plan(
                &NewPlan {
                    name: name.into(),
                    owner_id: Some(reseller_q_id.clone()),
                    feature_list_id: fix.global_fl_id.clone(),
                    resources: res,
                    caps: default_caps(),
                    dedicated_ip: false,
                    shell: ShellAccess::Jailed,
                    default_mailbox_quota_mb: Limit::Bounded(disk_mb.min(256)),
                    enforce_bandwidth: None,
                    updated_at: None,
                    updated_by: None,
                },
                &opts,
            )
            .unwrap()
    };

    let small_plan = make_plan("RQSmall", 700, 1400);
    let bw_heavy_plan = make_plan("RQBwHeavy", 200, 2000);
    let disk_heavy_plan = make_plan("RQDiskHeavy", 900, 200);
    let upgrade_plan = make_plan("RQUpgrade", 1600, 1000);

    let (rq_st, rq_cookie_opt, rq_csrf_opt, _) =
        login_portal(&xwhm_router, EntryPoint::Xwhm, "resellerq", TEST_PASSWORD).await;
    assert_eq!(rq_st, StatusCode::OK);
    let rq_cookie = rq_cookie_opt.unwrap();
    let rq_csrf = rq_csrf_opt.unwrap();

    // 0. No sign-in can exist without a password -> 400, nothing created
    let (np_st, np_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/accounts",
        &rq_cookie,
        Some(&rq_csrf),
        Some(json!({
            "username": "rqnopass",
            "primaryDomain": "rqnopass.example.test",
            "planId": small_plan.id,
            "contactEmail": "rq0@example.test"
        })),
    )
    .await;
    assert_eq!(np_st, StatusCode::BAD_REQUEST, "rqnopass create: {np_body}");

    // 1. Create first account within all caps -> 201 Created
    let (c1_st, c1_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/accounts",
        &rq_cookie,
        Some(&rq_csrf),
        Some(json!({
            "username": "rqacct1",
            "primaryDomain": "rqacct1.example.test",
            "planId": small_plan.id,
            "contactEmail": "rq1@example.test",
            "password": TEST_PASSWORD
        })),
    )
    .await;
    assert_eq!(c1_st, StatusCode::CREATED, "rqacct1 create: {c1_body}");
    let acct1_id = c1_body["account"]["id"].as_str().unwrap().to_owned();
    // The primary domain gets its zone with the standard web and mail records.
    assert_eq!(c1_body["dnsZone"]["state"], json!("created"), "{c1_body}");
    let zone = fix
        .base_state
        .store
        .get_zone("rqacct1.example.test")
        .unwrap()
        .expect("default zone stored");
    assert_eq!(zone.account_id.as_deref(), Some(acct1_id.as_str()));
    let has = |name: &str, ty: &str| {
        zone.records
            .iter()
            .any(|r| r.name == name && serde_json::to_value(r.r#type).unwrap() == json!(ty))
    };
    assert!(
        has("@", "NS") && has("@", "A") && has("www", "CNAME"),
        "{zone:?}"
    );
    assert!(
        has("@", "MX") && has("@", "TXT") && has("_dmarc", "TXT"),
        "{zone:?}"
    );

    // 2. Bandwidth cap check (1400 + 2000 = 3400 > 3000) -> denied
    let (bw_st, bw_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/accounts",
        &rq_cookie,
        Some(&rq_csrf),
        Some(json!({
            "username": "rqbwover",
            "primaryDomain": "rqbwover.example.test",
            "planId": bw_heavy_plan.id,
            "contactEmail": "rqbw@example.test"
        })),
    )
    .await;
    assert!(
        bw_st.is_client_error(),
        "bandwidth cap must reject creation, got {bw_st}: {bw_body}"
    );
    assert!(
        fix.base_state
            .store
            .get_account("rqbwover")
            .unwrap()
            .is_none()
    );

    // 3. Disk cap check (700 + 900 = 1600 > 1500) -> denied
    let (disk_st, disk_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/accounts",
        &rq_cookie,
        Some(&rq_csrf),
        Some(json!({
            "username": "rqdiskover",
            "primaryDomain": "rqdiskover.example.test",
            "planId": disk_heavy_plan.id,
            "contactEmail": "rqdisk@example.test"
        })),
    )
    .await;
    assert!(
        disk_st.is_client_error(),
        "disk cap must reject creation, got {disk_st}: {disk_body}"
    );

    // 4. Plan upgrade exceeding disk cap -> denied via PATCH and bulk-actions/plan
    let (upg_st, upg_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::PATCH,
        &format!("/api/accounts/{acct1_id}"),
        &rq_cookie,
        Some(&rq_csrf),
        Some(json!({ "planId": upgrade_plan.id })),
    )
    .await;
    assert!(
        upg_st.is_client_error(),
        "plan upgrade over reseller disk cap must fail, got {upg_st}: {upg_body}"
    );
    assert_eq!(
        fix.base_state
            .store
            .get_account_by_id(&acct1_id)
            .unwrap()
            .unwrap()
            .plan_id,
        small_plan.id
    );

    let (bplan_st, bplan_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/accounts/bulk-actions/plan",
        &rq_cookie,
        Some(&rq_csrf),
        Some(json!({ "accountIds": [acct1_id], "planId": upgrade_plan.id })),
    )
    .await;
    assert!(
        bplan_st.is_client_error(),
        "bulk plan upgrade over reseller cap must fail, got {bplan_st}: {bplan_body}"
    );

    // 5. Account limits override exceeding bandwidth cap -> denied
    let (lim_st, lim_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::PATCH,
        &format!("/api/accounts/{acct1_id}/limits"),
        &rq_cookie,
        Some(&rq_csrf),
        Some(json!({ "resources": { "bandwidthMbMonth": 5000 } })),
    )
    .await;
    assert!(
        lim_st.is_client_error(),
        "limits override over reseller bandwidth cap must fail, got {lim_st}: {lim_body}"
    );

    // 6. Reseller cannot reassign ownership via bulk-actions/owner (403)
    let (bown_st, _) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/accounts/bulk-actions/owner",
        &rq_cookie,
        Some(&rq_csrf),
        Some(json!({ "accountIds": [acct1_id], "ownerId": fix.reseller_b_id })),
    )
    .await;
    assert_eq!(bown_st, StatusCode::FORBIDDEN);

    // 7. Create second account within caps -> 201, then third account hits max_accounts=2
    let (c2_st, c2_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/accounts",
        &rq_cookie,
        Some(&rq_csrf),
        Some(json!({
            "username": "rqacct2",
            "primaryDomain": "rqacct2.example.test",
            "planId": small_plan.id,
            "contactEmail": "rq2@example.test",
            "password": TEST_PASSWORD
        })),
    )
    .await;
    assert_eq!(c2_st, StatusCode::CREATED, "rqacct2 create: {c2_body}");

    let tiny_plan = make_plan("RQTiny", 50, 50);
    let (c3_st, c3_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/accounts",
        &rq_cookie,
        Some(&rq_csrf),
        Some(json!({
            "username": "rqacct3",
            "primaryDomain": "rqacct3.example.test",
            "planId": tiny_plan.id,
            "contactEmail": "rq3@example.test",
            "password": TEST_PASSWORD
        })),
    )
    .await;
    assert!(
        c3_st.is_client_error(),
        "max_accounts=2 must reject 3rd account, got {c3_st}: {c3_body}"
    );
}

#[tokio::test]
async fn team_user_role_boundaries_enforced() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xpanel_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let db = fix.base_state.db.as_ref().unwrap();

    let alice_acct = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let bob_acct = fix.base_state.store.get_account("bob").unwrap().unwrap();
    let alice_dom_id = fix
        .base_state
        .store
        .list_domains(Some(&alice_acct.id))
        .unwrap()[0]
        .id
        .clone();

    let (al_st, al_cookie_opt, al_csrf_opt, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    assert_eq!(al_st, StatusCode::OK);
    let al_cookie = al_cookie_opt.unwrap();
    let al_csrf = al_csrf_opt.unwrap();

    // Create database-only and administrator team members
    let (list_st, list_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/account/team",
        &al_cookie,
        None,
        None,
    )
    .await;
    assert_eq!(list_st, StatusCode::OK);
    let rev0 = list_body["revision"].as_str().unwrap().to_owned();

    let (t1_st, t1_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/team",
        &al_cookie,
        Some(&al_csrf),
        Some(json!({
            "expectedRevision": rev0,
            "username": "dbops",
            "roles": ["database"],
            "contactEmail": "dbops@alice.example.test"
        })),
    )
    .await;
    assert_eq!(t1_st, StatusCode::CREATED, "create dbops: {t1_body}");
    let dbops_id = t1_body["member"]["id"].as_str().unwrap().to_owned();
    let rev1 = t1_body["revision"].as_str().unwrap().to_owned();

    let (t2_st, t2_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/team",
        &al_cookie,
        Some(&al_csrf),
        Some(json!({
            "expectedRevision": rev1,
            "username": "admops",
            "roles": ["administrator"],
            "contactEmail": "admops@alice.example.test"
        })),
    )
    .await;
    assert_eq!(t2_st, StatusCode::CREATED, "create admops: {t2_body}");
    let admops_id = t2_body["member"]["id"].as_str().unwrap().to_owned();

    // Provision passwords via real /api/auth/team/password flow
    for (mid, raw_link) in [
        (&dbops_id, "team-link-dbops"),
        (&admops_id, "team-link-admops"),
    ] {
        let link_hash = hex::encode(Sha256::digest(raw_link.as_bytes()));
        save_team_password_link(
            db,
            mid,
            &alice_acct.id,
            &link_hash,
            "2099-01-01T00:00:00.000Z",
            None,
        )
        .unwrap();
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/auth/team/password")
            .header(
                header::HOST,
                ORIGIN_XPANEL.strip_prefix("https://").unwrap(),
            )
            .header(header::ORIGIN, ORIGIN_XPANEL)
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-xpanel-ingress-secret", INGRESS_SECRET)
            .header("x-forwarded-proto", "https")
            .body(Body::from(
                json!({ "token": raw_link, "password": TEST_PASSWORD }).to_string(),
            ))
            .unwrap();
        let resp = xpanel_router.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // Login dbops@alice.example.test
    let (db_l_st, db_cookie_opt, db_csrf_opt, _) = login_portal(
        &xpanel_router,
        EntryPoint::Xpanel,
        "dbops@alice.example.test",
        TEST_PASSWORD,
    )
    .await;
    assert_eq!(db_l_st, StatusCode::OK);
    let db_cookie = db_cookie_opt.unwrap();
    let db_csrf = db_csrf_opt.unwrap();

    // Database role allowed on /api/databases
    let (db_get_st, _) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/databases",
        &db_cookie,
        None,
        None,
    )
    .await;
    assert_eq!(db_get_st, StatusCode::OK);
    let (db_post_st, _) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/databases",
        &db_cookie,
        Some(&db_csrf),
        Some(json!({ "name": "alice_teamdb" })),
    )
    .await;
    assert_eq!(db_post_st, StatusCode::CREATED);

    // Database role denied on domains, email, team, api-tokens, htaccess, cross-account
    for (method, path, body) in [
        (Method::GET, "/api/domains".to_owned(), None),
        (
            Method::POST,
            "/api/domains".to_owned(),
            Some(json!({ "name": "sub.alice.example.test", "kind": "subdomain" })),
        ),
        (Method::GET, "/api/mail/forwarders".to_owned(), None),
        (Method::GET, "/api/account/team".to_owned(), None),
        (Method::GET, "/api/account/team-audit".to_owned(), None),
        (
            Method::POST,
            "/api/auth/api-tokens".to_owned(),
            Some(json!({ "name": "rogue", "scopes": ["*"] })),
        ),
        (
            Method::POST,
            format!("/api/domains/{alice_dom_id}/htaccess"),
            Some(json!({ "content": "# blocked" })),
        ),
        (Method::GET, format!("/api/accounts/{}", bob_acct.id), None),
    ] {
        let (st, resp) = authed_request(
            &xpanel_router,
            EntryPoint::Xpanel,
            method.clone(),
            &path,
            &db_cookie,
            Some(&db_csrf),
            body,
        )
        .await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "database-only team member must get 403 on {method} {path}, got {st}: {resp}"
        );
    }

    // Login admops@alice.example.test
    let (adm_l_st, adm_cookie_opt, adm_csrf_opt, _) = login_portal(
        &xpanel_router,
        EntryPoint::Xpanel,
        "admops@alice.example.test",
        TEST_PASSWORD,
    )
    .await;
    assert_eq!(adm_l_st, StatusCode::OK);
    let adm_cookie = adm_cookie_opt.unwrap();
    let adm_csrf = adm_csrf_opt.unwrap();

    let (adm_dom_st, _) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/domains",
        &adm_cookie,
        None,
        None,
    )
    .await;
    assert_eq!(adm_dom_st, StatusCode::OK);

    // Administrator still excluded from owner-only tools & team/audit/collaboration
    for (method, path, body) in [
        (Method::GET, "/api/account/team".to_owned(), None),
        (Method::GET, "/api/account/team-audit".to_owned(), None),
        (Method::GET, "/api/account/collaboration".to_owned(), None),
        (
            Method::POST,
            format!("/api/domains/{alice_dom_id}/htaccess"),
            Some(json!({ "content": "# owner-only" })),
        ),
        (
            Method::POST,
            "/api/auth/api-tokens".to_owned(),
            Some(json!({ "name": "rogue", "scopes": ["*"] })),
        ),
    ] {
        let (st, resp) = authed_request(
            &xpanel_router,
            EntryPoint::Xpanel,
            method.clone(),
            &path,
            &adm_cookie,
            Some(&adm_csrf),
            body,
        )
        .await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "administrator team member must get 403 on {method} {path}, got {st}: {resp}"
        );
    }
}

async fn read_ws_frame(stream: &mut tokio::net::TcpStream) -> (u8, Vec<u8>) {
    let mut header = [0u8; 2];
    stream.read_exact(&mut header).await.expect("ws header");
    let opcode = header[0] & 0x0f;
    let masked = (header[1] & 0x80) != 0;
    let mut len = (header[1] & 0x7f) as usize;
    if len == 126 {
        let mut ext = [0u8; 2];
        stream.read_exact(&mut ext).await.expect("ws len16");
        len = u16::from_be_bytes(ext) as usize;
    } else if len == 127 {
        let mut ext = [0u8; 8];
        stream.read_exact(&mut ext).await.expect("ws len64");
        len = u64::from_be_bytes(ext) as usize;
    }
    let mut mask = [0u8; 4];
    if masked {
        stream.read_exact(&mut mask).await.expect("ws mask");
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        stream.read_exact(&mut payload).await.expect("ws payload");
    }
    if masked {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
    }
    (opcode, payload)
}

#[tokio::test]
async fn mailbox_rest_and_live_ws_isolation_enforced() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xmail_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xmail));
    let xpanel_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let xwhm_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let opts = MutationOptions::default();

    let alice_acct = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let mbx_hash = format!("{{ARGON2ID}}{}", fix.root_pw_hash);
    for login in ["mbx1@alice.example.test", "mbx2@alice.example.test"] {
        fix.base_state
            .store
            .create_service_user(
                &NewServiceUser {
                    id: None,
                    account_id: alice_acct.id.clone(),
                    login: login.into(),
                    password_hash: mbx_hash.clone(),
                    services: ServiceUserServices {
                        email: true,
                        ftp: false,
                        webdisk: false,
                    },
                    mailbox_quota_mb: Limit::Bounded(256),
                    ftp_dir: "public_html".into(),
                    webdisk_read_only: None,
                },
                &opts,
            )
            .unwrap();
    }

    let (m1_st, m1_cookie_opt, m1_csrf_opt, _) = login_portal(
        &xmail_router,
        EntryPoint::Xmail,
        "mbx1@alice.example.test",
        TEST_PASSWORD,
    )
    .await;
    assert_eq!(m1_st, StatusCode::OK);
    let m1_cookie = m1_cookie_opt.unwrap();
    let m1_csrf = m1_csrf_opt.unwrap();

    let (me1_st, me1_body) = authed_request(
        &xmail_router,
        EntryPoint::Xmail,
        Method::GET,
        "/api/auth/me",
        &m1_cookie,
        None,
        None,
    )
    .await;
    assert_eq!(me1_st, StatusCode::OK, "mbx1 me: {me1_body}");
    assert_eq!(me1_body["mailbox"], json!("mbx1@alice.example.test"));
    assert_eq!(me1_body["surface"], json!("xmail"));

    // Second mailbox session resolves strictly to its own mailbox identity
    let (m2_st, m2_cookie_opt, _, _) = login_portal(
        &xmail_router,
        EntryPoint::Xmail,
        "mbx2@alice.example.test",
        TEST_PASSWORD,
    )
    .await;
    assert_eq!(m2_st, StatusCode::OK);
    let (me2_st, me2_body) = authed_request(
        &xmail_router,
        EntryPoint::Xmail,
        Method::GET,
        "/api/auth/me",
        m2_cookie_opt.as_deref().unwrap(),
        None,
        None,
    )
    .await;
    assert_eq!(me2_st, StatusCode::OK, "mbx2 me: {me2_body}");
    assert_eq!(me2_body["mailbox"], json!("mbx2@alice.example.test"));

    // Webmail context rejects foreign mailbox selector parameters
    let (ctx_bad_st, _) = authed_request(
        &xmail_router,
        EntryPoint::Xmail,
        Method::GET,
        "/api/webmail/context?mailbox=mbx2@alice.example.test",
        &m1_cookie,
        None,
        None,
    )
    .await;
    assert_eq!(ctx_bad_st, StatusCode::BAD_REQUEST);

    // Mailbox session cannot access xPanel, xWHM, /api/catalog, or /api/events/recent
    for (router, ep, path) in [
        (&xpanel_router, EntryPoint::Xpanel, "/api/account/home"),
        (&xpanel_router, EntryPoint::Xpanel, "/api/service-users"),
        (&xpanel_router, EntryPoint::Xpanel, "/api/mail/forwarders"),
        (&xwhm_router, EntryPoint::Xwhm, "/api/accounts"),
        (&xmail_router, EntryPoint::Xmail, "/api/catalog"),
        (&xmail_router, EntryPoint::Xmail, "/api/events/recent"),
    ] {
        let (st, _) = authed_request(
            router,
            ep,
            Method::GET,
            path,
            &m1_cookie,
            Some(&m1_csrf),
            None,
        )
        .await;
        assert!(
            matches!(
                st,
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
            ),
            "mailbox must not access {ep:?} {path}, got {st}"
        );
    }

    // Live TCP + Axum /api/ws isolation test
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ws_app = build_router(fix.base_state.with_entry_point(EntryPoint::Xmail))
        .into_make_service_with_connect_info::<SocketAddr>();
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, ws_app).await;
    });

    // Cross-origin WS upgrade must fail closed
    let host_xmail = ORIGIN_XMAIL.strip_prefix("https://").unwrap();
    let mut bad_ws = tokio::net::TcpStream::connect(addr).await.unwrap();
    let bad_req = format!(
        "GET /api/ws HTTP/1.1\r\nHost: {host_xmail}\r\nOrigin: https://evil.example.test\r\nCookie: {m1_cookie}\r\nx-xpanel-ingress-secret: {INGRESS_SECRET}\r\nx-forwarded-proto: https\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
    );
    bad_ws.write_all(bad_req.as_bytes()).await.unwrap();
    let mut bad_buf = [0u8; 512];
    let n = bad_ws.read(&mut bad_buf).await.unwrap();
    let bad_head = String::from_utf8_lossy(&bad_buf[..n]);
    assert!(
        bad_head.starts_with("HTTP/1.1 401") || bad_head.starts_with("HTTP/1.1 403"),
        "cross-origin WS upgrade must fail: {bad_head}"
    );

    // Valid authenticated mailbox WS upgrade succeeds with 101 Switching Protocols
    let mut ws = tokio::net::TcpStream::connect(addr).await.unwrap();
    let ok_req = format!(
        "GET /api/ws HTTP/1.1\r\nHost: {host_xmail}\r\nOrigin: {ORIGIN_XMAIL}\r\nCookie: {m1_cookie}\r\nx-xpanel-ingress-secret: {INGRESS_SECRET}\r\nx-forwarded-proto: https\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
    );
    ws.write_all(ok_req.as_bytes()).await.unwrap();
    let mut hdr_buf = Vec::new();
    let mut byte = [0u8; 1];
    while !hdr_buf.ends_with(b"\r\n\r\n") {
        ws.read_exact(&mut byte).await.unwrap();
        hdr_buf.push(byte[0]);
    }
    let hdr_str = String::from_utf8_lossy(&hdr_buf);
    assert!(
        hdr_str.starts_with("HTTP/1.1 101"),
        "expected 101 Switching Protocols, got: {hdr_str}"
    );

    // Give server task a brief moment to register client in LiveEventHub
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;

    // Broadcast foreign mailbox event, account-level event, and own mailbox event
    fix.base_state.hub.broadcast(LiveEvent {
        id: "evt-mbx2".into(),
        at: "2026-12-15T10:30:00.000Z".into(),
        kind: "mail.changed".into(),
        scope: LiveEventScope {
            account_id: Some(alice_acct.id.clone()),
            reseller_id: None,
            mailbox_login: Some("mbx2@alice.example.test".into()),
        },
        data: json!({ "folder": "INBOX" }),
    });
    fix.base_state.hub.broadcast(LiveEvent {
        id: "evt-acct".into(),
        at: "2026-12-15T10:30:01.000Z".into(),
        kind: "account.updated".into(),
        scope: LiveEventScope {
            account_id: Some(alice_acct.id.clone()),
            reseller_id: None,
            mailbox_login: None,
        },
        data: json!({ "status": "active" }),
    });
    fix.base_state.hub.broadcast(LiveEvent {
        id: "evt-mbx1".into(),
        at: "2026-12-15T10:30:02.000Z".into(),
        kind: "mail.changed".into(),
        scope: LiveEventScope {
            account_id: Some(alice_acct.id.clone()),
            reseller_id: None,
            mailbox_login: Some("mbx1@alice.example.test".into()),
        },
        data: json!({ "folder": "INBOX" }),
    });

    let (opcode, payload) =
        tokio::time::timeout(std::time::Duration::from_secs(2), read_ws_frame(&mut ws))
            .await
            .expect("receive mbx1 WS event");
    assert_eq!(opcode, 1, "expected text frame");
    let frame_json: Value = serde_json::from_slice(&payload).unwrap();
    assert_eq!(
        frame_json["id"],
        json!("evt-mbx1"),
        "mbx1 must ONLY receive its own mailbox event, got {frame_json}"
    );
    assert_eq!(frame_json["scope"], json!("mailbox"));

    server_task.abort();
}

#[tokio::test]
async fn real_router_csrf_and_origin_validation_enforced() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xpanel_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let alice_acct = fix.base_state.store.get_account("alice").unwrap().unwrap();

    let (al_st, al_cookie_opt, al_csrf_opt, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    assert_eq!(al_st, StatusCode::OK);
    let al_cookie = al_cookie_opt.unwrap();
    let al_csrf = al_csrf_opt.unwrap();
    let host_xpanel = ORIGIN_XPANEL.strip_prefix("https://").unwrap();
    let cron_body = || json!({ "schedule": "0 * * * *", "command": "/bin/true" }).to_string();

    // 1. Missing CSRF token -> 403
    let resp_no_csrf = xpanel_router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/account/cron")
                .header(header::HOST, host_xpanel)
                .header(header::ORIGIN, ORIGIN_XPANEL)
                .header(header::COOKIE, &al_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-xpanel-ingress-secret", INGRESS_SECRET)
                .header("x-forwarded-proto", "https")
                .body(Body::from(cron_body()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_no_csrf.status(), StatusCode::FORBIDDEN);

    // 2. Wrong CSRF token -> 403
    let resp_bad_csrf = xpanel_router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/account/cron")
                .header(header::HOST, host_xpanel)
                .header(header::ORIGIN, ORIGIN_XPANEL)
                .header(header::COOKIE, &al_cookie)
                .header("x-csrf-token", "0".repeat(64))
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-xpanel-ingress-secret", INGRESS_SECRET)
                .header("x-forwarded-proto", "https")
                .body(Body::from(cron_body()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_bad_csrf.status(), StatusCode::FORBIDDEN);

    // 3. Foreign Origin with valid CSRF -> 403
    let resp_bad_origin = xpanel_router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/account/cron")
                .header(header::HOST, host_xpanel)
                .header(header::ORIGIN, "https://attacker.example.test")
                .header(header::COOKIE, &al_cookie)
                .header("x-csrf-token", &al_csrf)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-xpanel-ingress-secret", INGRESS_SECRET)
                .header("x-forwarded-proto", "https")
                .body(Body::from(cron_body()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_bad_origin.status(), StatusCode::FORBIDDEN);

    // 4. Missing Origin header with valid CSRF -> 403
    let resp_missing_origin = xpanel_router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/account/cron")
                .header(header::HOST, host_xpanel)
                .header(header::COOKIE, &al_cookie)
                .header("x-csrf-token", &al_csrf)
                .header("sec-fetch-site", "cross-site")
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-xpanel-ingress-secret", INGRESS_SECRET)
                .header("x-forwarded-proto", "https")
                .body(Body::from(cron_body()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_missing_origin.status(), StatusCode::FORBIDDEN);

    assert!(
        fix.base_state
            .store
            .list_cron_jobs(Some(&alice_acct.id))
            .unwrap()
            .is_empty(),
        "rejected CSRF/Origin requests must not mutate state"
    );

    // 5. Valid Origin + CSRF -> 201 Created
    let (ok_st, ok_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/cron",
        &al_cookie,
        Some(&al_csrf),
        Some(json!({ "schedule": "0 * * * *", "command": "/bin/true" })),
    )
    .await;
    assert_eq!(ok_st, StatusCode::CREATED, "valid cron create: {ok_body}");
    assert_eq!(
        fix.base_state
            .store
            .list_cron_jobs(Some(&alice_acct.id))
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn mfa_runtime_mode_env_policy_and_no_request_bypass() {
    struct EnvRestore(Option<std::ffi::OsString>);
    impl Drop for EnvRestore {
        fn drop(&mut self) {
            unsafe {
                match &self.0 {
                    Some(v) => std::env::set_var("XPANEL_ENV", v),
                    None => std::env::remove_var("XPANEL_ENV"),
                }
            }
        }
    }
    let _restore = EnvRestore(std::env::var_os("XPANEL_ENV"));
    unsafe {
        std::env::set_var("XPANEL_ENV", "development");
        assert_eq!(MfaRuntimeMode::capture_from_env(), MfaRuntimeMode::Disabled);
        std::env::set_var("XPANEL_ENV", "production");
        assert_eq!(MfaRuntimeMode::capture_from_env(), MfaRuntimeMode::Optional);
        std::env::remove_var("XPANEL_ENV");
        assert_eq!(MfaRuntimeMode::capture_from_env(), MfaRuntimeMode::Optional);
        std::env::set_var("XPANEL_ENV", "staging-unknown");
        assert_eq!(MfaRuntimeMode::capture_from_env(), MfaRuntimeMode::Optional);
    }

    // Optional mode allows non-enrolled user login without mandatory enrollment
    let fix_opt = setup_fixture(MfaRuntimeMode::Optional).await;
    let xpanel_opt = build_router(fix_opt.base_state.with_entry_point(EntryPoint::Xpanel));
    let (al_st, _, _, al_body) =
        login_portal(&xpanel_opt, EntryPoint::Xpanel, "alice", TEST_PASSWORD).await;
    assert_eq!(al_st, StatusCode::OK);
    assert_eq!(al_body["mfaMode"], json!("optional"));
    assert_eq!(al_body["mfaEnrollmentRequired"], json!(false));

    // Enrolled root in Optional mode cannot bypass via request body or header fields
    let db = fix_opt.base_state.db.as_ref().unwrap();
    let temp_sess = create_session(
        db,
        &NewSession {
            principal_id: fix_opt.root_id.clone(),
            token_hash: "d".repeat(64),
            expires_at: "2099-01-01T00:00:00.000Z".into(),
            ip: Some("127.0.0.1".into()),
            user_agent: Some("test".into()),
            mfa_verified: false,
            impersonator: None,
        },
    )
    .unwrap();
    let sealed = seal_totp_secret("JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP", SERVER_SECRET).unwrap();
    let pending = start_totp_enrollment(
        db,
        &fix_opt.root_id,
        &temp_sess.id,
        &sealed,
        &["e".repeat(64)],
        &fix_opt.root_pw_hash,
        None,
    )
    .unwrap();
    assert!(
        complete_totp_enrollment(
            db,
            &fix_opt.root_id,
            &temp_sess.id,
            &pending.enrollment_id,
            1,
            None,
        )
        .unwrap()
    );
    let xwhm_opt = build_router(fix_opt.base_state.with_entry_point(EntryPoint::Xwhm));
    let bypass_req = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/login")
        .header(header::HOST, ORIGIN_XWHM.strip_prefix("https://").unwrap())
        .header(header::ORIGIN, ORIGIN_XWHM)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-xpanel-ingress-secret", INGRESS_SECRET)
        .header("x-forwarded-proto", "https")
        .header("x-bypass-mfa", "1")
        .body(Body::from(
            json!({
                "username": "root",
                "password": TEST_PASSWORD,
                "skipMfa": true,
                "mfaVerified": true
            })
            .to_string(),
        ))
        .unwrap();
    let bypass_resp = xwhm_opt.oneshot(bypass_req).await.unwrap();
    assert_eq!(bypass_resp.status(), StatusCode::UNAUTHORIZED);

    // Disabled mode rejects 2FA setup routes (403)
    let fix_dis = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xpanel_dis = build_router(fix_dis.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, dis_cookie_opt, dis_csrf_opt, dis_login) =
        login_portal(&xpanel_dis, EntryPoint::Xpanel, "alice", TEST_PASSWORD).await;
    assert_eq!(dis_login["mfaMode"], json!("disabled"));
    let (setup_dis_st, _) = authed_request(
        &xpanel_dis,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/auth/2fa/setup",
        dis_cookie_opt.as_deref().unwrap(),
        dis_csrf_opt.as_deref(),
        Some(json!({ "password": TEST_PASSWORD })),
    )
    .await;
    assert_eq!(setup_dis_st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn audit_ledger_htaccess_bulk_and_db_maintenance_routes_wired() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xpanel_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let xwhm_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));

    let alice_acct = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let alice_dom_id = fix
        .base_state
        .store
        .list_domains(Some(&alice_acct.id))
        .unwrap()[0]
        .id
        .clone();

    let (_, al_cookie_opt, al_csrf_opt, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let al_cookie = al_cookie_opt.unwrap();
    let al_csrf = al_csrf_opt.unwrap();

    // htaccess post -> restore -> migrate-php: incomplete bodies are refused before the agent
    let (ht_post, _) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        &format!("/api/domains/{alice_dom_id}/htaccess"),
        &al_cookie,
        Some(&al_csrf),
        Some(json!({ "content": "RewriteEngine On" })),
    )
    .await;
    assert_eq!(ht_post, StatusCode::BAD_REQUEST);

    let (ht_restore, ht_restore_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        &format!("/api/domains/{alice_dom_id}/htaccess/restore"),
        &al_cookie,
        Some(&al_csrf),
        Some(json!({})),
    )
    .await;
    assert_eq!(
        ht_restore,
        StatusCode::BAD_REQUEST,
        "htaccess restore: {ht_restore_body}"
    );

    let (ht_mig, ht_mig_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        &format!("/api/domains/{alice_dom_id}/htaccess/migrate-php"),
        &al_cookie,
        Some(&al_csrf),
        Some(json!({ "phpVersion": "8.3" })),
    )
    .await;
    assert_eq!(
        ht_mig,
        StatusCode::BAD_REQUEST,
        "htaccess migrate-php: {ht_mig_body}"
    );

    // Root bulk shell & owner actions
    let (_, root_cookie_opt, root_csrf_opt, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let root_cookie = root_cookie_opt.unwrap();
    let root_csrf = root_csrf_opt.unwrap();

    let (bshell_st, bshell_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/accounts/bulk-actions/shell",
        &root_cookie,
        Some(&root_csrf),
        Some(json!({ "accountIds": [alice_acct.id], "shell": "none" })),
    )
    .await;
    assert_eq!(bshell_st, StatusCode::OK, "bulk shell: {bshell_body}");

    let (bown_st, bown_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/accounts/bulk-actions/owner",
        &root_cookie,
        Some(&root_csrf),
        Some(json!({ "accountIds": [alice_acct.id], "ownerId": fix.reseller_b_id })),
    )
    .await;
    assert_eq!(bown_st, StatusCode::OK, "bulk owner: {bown_body}");

    // databases/{id}/maintenance checks database ownership (foreign/unknown DB ID returns 404, not account lookup)
    let (dbm_st, _) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        &format!("/api/databases/{}/maintenance", Uuid::new_v4()),
        &al_cookie,
        Some(&al_csrf),
        Some(json!({ "action": "check" })),
    )
    .await;
    assert_eq!(dbm_st, StatusCode::NOT_FOUND);
}

/// Sign-in is the subject: eight Argon2id derivations, so it runs in the full lane.
#[tokio::test]
#[ignore = "slow"]
async fn reseller_create_login_suspend_update_and_delete_sync_principals() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xwhm_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));

    let (_, root_cookie_opt, root_csrf_opt, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let root_cookie = root_cookie_opt.unwrap();
    let root_csrf = root_csrf_opt.unwrap();

    // 1. Create reseller via POST /api/resellers with password
    let (cr_st, cr_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/resellers",
        &root_cookie,
        Some(&root_csrf),
        Some(json!({
            "username": "capreseller",
            "password": TEST_PASSWORD,
            "acl": ["list-accounts", "create-account", "edit-account"],
            "maxAccounts": 5,
            "totalDiskMb": 4096,
            "totalBandwidthMb": 10240,
            "oversell": { "disk": false, "bandwidth": false },
            "nameservers": [],
            "delegatedIps": [],
            "contactEmail": "cap@example.test"
        })),
    )
    .await;
    assert_eq!(cr_st, StatusCode::CREATED, "create reseller: {cr_body}");
    assert!(
        cr_body.get("_initialPasswordHash").is_none(),
        "internal password hash must never leak in API response"
    );
    let reseller_id = cr_body["reseller"]["id"].as_str().unwrap().to_owned();

    // 2. Newly created reseller can log in via POST /api/auth/login
    let (rl_st, rl_cookie_opt, _, rl_body) =
        login_portal(&xwhm_router, EntryPoint::Xwhm, "capreseller", TEST_PASSWORD).await;
    assert_eq!(rl_st, StatusCode::OK, "reseller login: {rl_body}");
    let reseller_cookie = rl_cookie_opt.unwrap();

    // 3. Suspend disables principal & revokes existing session
    let (susp_st, _) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::POST,
        &format!("/api/resellers/{reseller_id}/suspend"),
        &root_cookie,
        Some(&root_csrf),
        Some(json!({ "reason": "hold" })),
    )
    .await;
    assert_eq!(susp_st, StatusCode::OK);

    let (sess_after_susp, _) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/accounts",
        &reseller_cookie,
        None,
        None,
    )
    .await;
    assert_eq!(sess_after_susp, StatusCode::UNAUTHORIZED);

    let (login_while_susp, _, _, _) =
        login_portal(&xwhm_router, EntryPoint::Xwhm, "capreseller", TEST_PASSWORD).await;
    assert_eq!(login_while_susp, StatusCode::UNAUTHORIZED);

    // 4. Unsuspend restores login
    let (unsusp_st, _) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::POST,
        &format!("/api/resellers/{reseller_id}/unsuspend"),
        &root_cookie,
        Some(&root_csrf),
        Some(json!({})),
    )
    .await;
    assert_eq!(unsusp_st, StatusCode::OK);

    let (login_after_unsusp, _, _, _) =
        login_portal(&xwhm_router, EntryPoint::Xwhm, "capreseller", TEST_PASSWORD).await;
    assert_eq!(login_after_unsusp, StatusCode::OK);

    // 5. PATCH password updates login credentials
    let new_pw = "UpdatedReseller!2026";
    let (upd_st, upd_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::PATCH,
        &format!("/api/resellers/{reseller_id}"),
        &root_cookie,
        Some(&root_csrf),
        Some(json!({ "password": new_pw })),
    )
    .await;
    assert_eq!(upd_st, StatusCode::OK, "update reseller: {upd_body}");
    assert!(upd_body.get("_initialPasswordHash").is_none());

    let (old_pw_st, _, _, _) =
        login_portal(&xwhm_router, EntryPoint::Xwhm, "capreseller", TEST_PASSWORD).await;
    assert_eq!(old_pw_st, StatusCode::UNAUTHORIZED);
    let (new_pw_st, _, _, _) =
        login_portal(&xwhm_router, EntryPoint::Xwhm, "capreseller", new_pw).await;
    assert_eq!(new_pw_st, StatusCode::OK);

    // 6. Delete disables principal & blocks login
    let (del_st, _) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::DELETE,
        &format!("/api/resellers/{reseller_id}"),
        &root_cookie,
        Some(&root_csrf),
        None,
    )
    .await;
    assert_eq!(del_st, StatusCode::OK);

    let (login_after_del, _, _, _) =
        login_portal(&xwhm_router, EntryPoint::Xwhm, "capreseller", new_pw).await;
    assert_eq!(login_after_del, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn service_user_create_derives_login_from_local_part_and_domain_id() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xpanel_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let xmail_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xmail));

    let alice_acct = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let alice_dom_id = fix
        .base_state
        .store
        .list_domains(Some(&alice_acct.id))
        .unwrap()[0]
        .id
        .clone();

    let (_, al_cookie_opt, al_csrf_opt, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let al_cookie = al_cookie_opt.unwrap();
    let al_csrf = al_csrf_opt.unwrap();

    // POST /api/service-users omitting login and ftpDir (matching EmailAccountsPage payload)
    let (su_st, su_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/service-users",
        &al_cookie,
        Some(&al_csrf),
        Some(json!({
            "localPart": "hello",
            "domainId": alice_dom_id,
            "password": TEST_PASSWORD,
            "services": { "email": true, "ftp": false, "webdisk": false },
            "mailboxQuotaMb": 256
        })),
    )
    .await;
    assert_eq!(su_st, StatusCode::CREATED, "create service user: {su_body}");
    assert_eq!(
        su_body["serviceUser"]["login"],
        json!("hello@alice.example.test")
    );
    assert!(su_body.get("_servicePasswordHash").is_none());

    // Derived mailbox can authenticate on xMail
    let (ml_st, _, _, _) = login_portal(
        &xmail_router,
        EntryPoint::Xmail,
        "hello@alice.example.test",
        TEST_PASSWORD,
    )
    .await;
    assert_eq!(ml_st, StatusCode::OK);
}

#[tokio::test]
async fn team_password_link_and_revoke_sessions_roundtrip() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xpanel_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));

    let (al_st, al_cookie_opt, al_csrf_opt, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    assert_eq!(al_st, StatusCode::OK);
    let al_cookie = al_cookie_opt.unwrap();
    let al_csrf = al_csrf_opt.unwrap();

    let (list_st, list_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/account/team",
        &al_cookie,
        None,
        None,
    )
    .await;
    assert_eq!(list_st, StatusCode::OK);
    assert_eq!(list_body["limits"]["members"], json!(7));
    assert_eq!(list_body["limits"]["roleHolders"], json!(7));
    let rev0 = list_body["revision"].as_str().unwrap().to_owned();

    let (cr_st, cr_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/team",
        &al_cookie,
        Some(&al_csrf),
        Some(json!({
            "expectedRevision": rev0,
            "username": "webops",
            "roles": ["web"],
            "contactEmail": "webops@alice.example.test"
        })),
    )
    .await;
    assert_eq!(cr_st, StatusCode::CREATED, "create team member: {cr_body}");
    assert_eq!(cr_body["member"]["phase"], json!("active"));
    assert!(
        cr_body["member"]["toolCount"].as_u64().unwrap_or(0) > 0,
        "expected enriched toolCount: {cr_body}"
    );
    assert_eq!(cr_body["member"]["signIn"]["password"], json!("not-set"));
    assert_eq!(cr_body["limits"]["members"], json!(7));
    let member_id = cr_body["member"]["id"].as_str().unwrap().to_owned();
    let rev1 = cr_body["revision"].as_str().unwrap().to_owned();

    // Issue password link via real API route
    let (pl_st, pl_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        &format!("/api/account/team/{member_id}/password-link"),
        &al_cookie,
        Some(&al_csrf),
        Some(json!({ "expectedRevision": rev1 })),
    )
    .await;
    assert_eq!(pl_st, StatusCode::OK, "password-link: {pl_body}");
    let link_path = pl_body["passwordLink"]["path"]
        .as_str()
        .expect("passwordLink.path");
    assert!(
        link_path.starts_with("/login/team-password?token="),
        "unexpected passwordLink.path: {link_path}"
    );
    let expires_at = pl_body["passwordLink"]["expiresAt"]
        .as_str()
        .expect("passwordLink.expiresAt");
    assert!(!expires_at.is_empty());
    assert!(
        pl_body["member"]["signIn"]["linkExpiresAt"].is_string(),
        "expected linkExpiresAt on member signIn: {pl_body}"
    );
    let raw_token = link_path
        .strip_prefix("/login/team-password?token=")
        .unwrap();
    let rev2 = pl_body["revision"].as_str().unwrap().to_owned();

    // Consume password link via /api/auth/team/password
    let set_req = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/team/password")
        .header(
            header::HOST,
            ORIGIN_XPANEL.strip_prefix("https://").unwrap(),
        )
        .header(header::ORIGIN, ORIGIN_XPANEL)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-xpanel-ingress-secret", INGRESS_SECRET)
        .header("x-forwarded-proto", "https")
        .body(Body::from(
            json!({ "token": raw_token, "password": TEST_PASSWORD }).to_string(),
        ))
        .unwrap();
    let set_resp = xpanel_router.clone().oneshot(set_req).await.unwrap();
    assert_eq!(set_resp.status(), StatusCode::OK);
    let set_bytes = to_bytes(set_resp.into_body(), 1024 * 1024).await.unwrap();
    let set_json: Value = serde_json::from_slice(&set_bytes).unwrap();
    assert_eq!(set_json["ok"], json!(true));
    assert_eq!(set_json["login"], json!("webops@alice.example.test"));

    // Team member logs in with the newly configured password
    let (tl_st, tl_cookie_opt, _, _) = login_portal(
        &xpanel_router,
        EntryPoint::Xpanel,
        "webops@alice.example.test",
        TEST_PASSWORD,
    )
    .await;
    assert_eq!(tl_st, StatusCode::OK);
    let tl_cookie = tl_cookie_opt.unwrap();

    let (dom_ok_st, _) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/domains",
        &tl_cookie,
        None,
        None,
    )
    .await;
    assert_eq!(dom_ok_st, StatusCode::OK);

    // Owner revokes team member sessions -> existing cookie fails with 401 immediately
    let (rk_st, rk_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        &format!("/api/account/team/{member_id}/revoke-sessions"),
        &al_cookie,
        Some(&al_csrf),
        Some(json!({ "expectedRevision": rev2 })),
    )
    .await;
    assert_eq!(rk_st, StatusCode::OK, "revoke-sessions: {rk_body}");
    let rev3 = rk_body["revision"].as_str().unwrap().to_owned();

    let (dom_revoked_st, _) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/domains",
        &tl_cookie,
        None,
        None,
    )
    .await;
    assert_eq!(dom_revoked_st, StatusCode::UNAUTHORIZED);

    // Re-login then suspend with reason -> session revoked, password-link denied, login denied
    let (tl2_st, tl2_cookie_opt, _, _) = login_portal(
        &xpanel_router,
        EntryPoint::Xpanel,
        "webops@alice.example.test",
        TEST_PASSWORD,
    )
    .await;
    assert_eq!(tl2_st, StatusCode::OK);
    let tl2_cookie = tl2_cookie_opt.unwrap();

    let (sp_st, sp_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        &format!("/api/account/team/{member_id}/suspend"),
        &al_cookie,
        Some(&al_csrf),
        Some(json!({ "expectedRevision": rev3, "reason": "rotation" })),
    )
    .await;
    assert_eq!(sp_st, StatusCode::OK, "suspend: {sp_body}");
    assert_eq!(sp_body["member"]["status"], json!("suspended"));
    assert_eq!(sp_body["member"]["phase"], json!("suspended"));
    assert_eq!(sp_body["member"]["suspendReason"], json!("rotation"));
    let rev4 = sp_body["revision"].as_str().unwrap().to_owned();

    let (dom_susp_st, _) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/domains",
        &tl2_cookie,
        None,
        None,
    )
    .await;
    assert_eq!(dom_susp_st, StatusCode::UNAUTHORIZED);

    let (pl_susp_st, _) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        &format!("/api/account/team/{member_id}/password-link"),
        &al_cookie,
        Some(&al_csrf),
        Some(json!({ "expectedRevision": rev4 })),
    )
    .await;
    assert_eq!(pl_susp_st, StatusCode::CONFLICT);

    let (tl3_st, _, _, _) = login_portal(
        &xpanel_router,
        EntryPoint::Xpanel,
        "webops@alice.example.test",
        TEST_PASSWORD,
    )
    .await;
    assert_eq!(tl3_st, StatusCode::UNAUTHORIZED);

    // Delete cleans up member + SQLite credential
    let (del_st, del_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::DELETE,
        &format!("/api/account/team/{member_id}"),
        &al_cookie,
        Some(&al_csrf),
        Some(json!({ "expectedRevision": rev4 })),
    )
    .await;
    assert_eq!(del_st, StatusCode::OK, "delete team member: {del_body}");
    assert_eq!(del_body["members"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn dns_zone_put_persists_records_without_zone_and_rejects_malformed_records() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xpanel_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));

    let (al_st, al_cookie_opt, al_csrf_opt, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    assert_eq!(al_st, StatusCode::OK);
    let al_cookie = al_cookie_opt.unwrap();
    let al_csrf = al_csrf_opt.unwrap();

    let rec_id = Uuid::new_v4().to_string();
    let (put_st, put_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::PUT,
        "/api/dns/zones/alice.example.test",
        &al_cookie,
        Some(&al_csrf),
        Some(json!({
            "records": [{
                "id": rec_id,
                "name": "www",
                "type": "A",
                "ttl": 14400,
                "content": "192.0.2.50",
                "priority": null
            }]
        })),
    )
    .await;
    assert_eq!(put_st, StatusCode::OK, "dns zone put: {put_body}");
    let saved_records = put_body["zone"]["records"].as_array().unwrap();
    assert_eq!(saved_records.len(), 1);
    assert_eq!(saved_records[0]["name"], json!("www"));
    assert_eq!(saved_records[0]["zone"], json!("alice.example.test"));

    let (get_st, get_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/dns/zones",
        &al_cookie,
        None,
        None,
    )
    .await;
    assert_eq!(get_st, StatusCode::OK);
    let zones = get_body["zones"].as_array().unwrap();
    let z = zones
        .iter()
        .find(|item| item["name"] == "alice.example.test")
        .expect("alice zone listed");
    assert_eq!(z["records"].as_array().unwrap().len(), 1);
    assert_eq!(z["records"][0]["content"], json!("192.0.2.50"));

    // Malformed record JSON must fail closed with 400 Validation, never silently drop records
    let (bad_st, _) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::PUT,
        "/api/dns/zones/alice.example.test",
        &al_cookie,
        Some(&al_csrf),
        Some(json!({
            "records": [{ "name": "broken", "type": "NOT_A_RECORD_TYPE" }]
        })),
    )
    .await;
    assert_eq!(bad_st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn email_role_team_user_can_manage_email_service_users_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xpanel_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));

    let alice_acct = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let alice_dom_id = fix
        .base_state
        .store
        .list_domains(Some(&alice_acct.id))
        .unwrap()[0]
        .id
        .clone();

    let (al_st, al_cookie_opt, al_csrf_opt, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    assert_eq!(al_st, StatusCode::OK);
    let al_cookie = al_cookie_opt.unwrap();
    let al_csrf = al_csrf_opt.unwrap();

    let (_, list_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/account/team",
        &al_cookie,
        None,
        None,
    )
    .await;
    let rev0 = list_body["revision"].as_str().unwrap().to_owned();

    let (cr_st, cr_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/team",
        &al_cookie,
        Some(&al_csrf),
        Some(json!({
            "expectedRevision": rev0,
            "username": "mailops",
            "roles": ["email"],
            "contactEmail": "mailops@alice.example.test"
        })),
    )
    .await;
    assert_eq!(cr_st, StatusCode::CREATED);
    let mid = cr_body["member"]["id"].as_str().unwrap().to_owned();
    let rev1 = cr_body["revision"].as_str().unwrap().to_owned();

    let (_, pl_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        &format!("/api/account/team/{mid}/password-link"),
        &al_cookie,
        Some(&al_csrf),
        Some(json!({ "expectedRevision": rev1 })),
    )
    .await;
    let raw_token = pl_body["passwordLink"]["path"]
        .as_str()
        .unwrap()
        .strip_prefix("/login/team-password?token=")
        .unwrap();

    let set_req = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/team/password")
        .header(
            header::HOST,
            ORIGIN_XPANEL.strip_prefix("https://").unwrap(),
        )
        .header(header::ORIGIN, ORIGIN_XPANEL)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-xpanel-ingress-secret", INGRESS_SECRET)
        .header("x-forwarded-proto", "https")
        .body(Body::from(
            json!({ "token": raw_token, "password": TEST_PASSWORD }).to_string(),
        ))
        .unwrap();
    assert_eq!(
        xpanel_router
            .clone()
            .oneshot(set_req)
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    let (ml_st, ml_cookie_opt, ml_csrf_opt, _) = login_portal(
        &xpanel_router,
        EntryPoint::Xpanel,
        "mailops@alice.example.test",
        TEST_PASSWORD,
    )
    .await;
    assert_eq!(ml_st, StatusCode::OK);
    let ml_cookie = ml_cookie_opt.unwrap();
    let ml_csrf = ml_csrf_opt.unwrap();

    let (su_get_st, _) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/service-users",
        &ml_cookie,
        None,
        None,
    )
    .await;
    assert_eq!(su_get_st, StatusCode::OK);

    let (su_post_ok_st, su_ok_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/service-users",
        &ml_cookie,
        Some(&ml_csrf),
        Some(json!({
            "localPart": "support",
            "domainId": alice_dom_id,
            "password": TEST_PASSWORD,
            "services": { "email": true, "ftp": false, "webdisk": false },
            "mailboxQuotaMb": 256
        })),
    )
    .await;
    assert_eq!(
        su_post_ok_st,
        StatusCode::CREATED,
        "email team user create mailbox: {su_ok_body}"
    );

    let (su_post_ftp_st, _) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/service-users",
        &ml_cookie,
        Some(&ml_csrf),
        Some(json!({
            "localPart": "badftp",
            "domainId": alice_dom_id,
            "password": TEST_PASSWORD,
            "services": { "email": true, "ftp": true, "webdisk": false }
        })),
    )
    .await;
    assert_eq!(su_post_ftp_st, StatusCode::FORBIDDEN);

    let (db_get_st, _) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/databases",
        &ml_cookie,
        None,
        None,
    )
    .await;
    assert_eq!(db_get_st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn user_database_create_and_list_users_roundtrip() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xpanel_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));

    let (al_st, al_cookie_opt, al_csrf_opt, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    assert_eq!(al_st, StatusCode::OK);
    let al_cookie = al_cookie_opt.unwrap();
    let al_csrf = al_csrf_opt.unwrap();

    let (cr_st, cr_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/databases",
        &al_cookie,
        Some(&al_csrf),
        Some(json!({ "name": "alice_e2eaudit" })),
    )
    .await;
    assert_eq!(cr_st, StatusCode::CREATED, "create db: {cr_body}");
    assert_eq!(cr_body["database"]["name"], json!("alice_e2eaudit"));

    let (list_st, list_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/databases?includeTrashed=true",
        &al_cookie,
        None,
        None,
    )
    .await;
    assert_eq!(list_st, StatusCode::OK);
    assert!(
        list_body["databases"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["name"] == "alice_e2eaudit"),
        "expected created db in GET /api/databases: {list_body}"
    );

    let (users_st, users_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/databases/users",
        &al_cookie,
        None,
        None,
    )
    .await;
    assert_eq!(
        users_st,
        StatusCode::OK,
        "GET /api/databases/users: {users_body}"
    );
    assert!(users_body["users"].is_array());

    let db_id = cr_body["database"]["id"].as_str().unwrap().to_owned();
    let (du_st, du_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/databases/users",
        &al_cookie,
        Some(&al_csrf),
        Some(json!({ "name": "alice_u1", "password": TEST_PASSWORD })),
    )
    .await;
    assert_eq!(du_st, StatusCode::CREATED, "create db user: {du_body}");
    assert_eq!(du_body["databaseUser"]["name"], json!("alice_u1"));
    let du_id = du_body["databaseUser"]["id"].as_str().unwrap().to_owned();

    let (pw_st, pw_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        &format!("/api/databases/users/{du_id}/password"),
        &al_cookie,
        Some(&al_csrf),
        Some(json!({ "password": "NewDbPassword!99" })),
    )
    .await;
    assert_eq!(pw_st, StatusCode::OK, "rotate db user password: {pw_body}");
    let store = StateStore::new(StateStoreConfig {
        root: fix._sandbox.root.clone(),
        state_gid: None,
    });
    let stored = store.get_database_user(&du_id).unwrap().unwrap();
    assert_eq!(
        stored.auth_string,
        xpanel_os::db::mysql_native_password_hash("NewDbPassword!99").unwrap(),
        "the new password hash is what the host applies"
    );

    let post = |path: String, body: Value| {
        let (router, cookie, csrf) = (&xpanel_router, &al_cookie, &al_csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xpanel,
                Method::POST,
                &path,
                cookie,
                Some(csrf),
                Some(body),
            )
            .await
        }
    };
    let grants_path = format!("/api/databases/users/{du_id}/grants");
    let (gr_st, gr_body) = post(
        grants_path.clone(),
        json!({ "databaseId": db_id, "privileges": ["SELECT", "INSERT"], "expectedPrivileges": null }),
    )
    .await;
    assert_eq!(gr_st, StatusCode::OK, "grant db privileges: {gr_body}");
    // Narrowing is allowed now: the host revokes what is no longer granted.
    let (nr_st, nr_body) = post(
        grants_path.clone(),
        json!({ "databaseId": db_id, "privileges": ["SELECT"], "expectedPrivileges": ["SELECT", "INSERT"] }),
    )
    .await;
    assert_eq!(nr_st, StatusCode::OK, "narrow db privileges: {nr_body}");
    assert_eq!(
        nr_body["databaseUser"]["grants"][0]["privileges"],
        json!(["SELECT"])
    );
    let (stale_st, _) = post(
        grants_path.clone(),
        json!({ "databaseId": db_id, "privileges": ["SELECT", "UPDATE"], "expectedPrivileges": ["SELECT", "INSERT"] }),
    )
    .await;
    assert_eq!(
        stale_st,
        StatusCode::CONFLICT,
        "stale privileges are refused"
    );

    let (bad_trash, _) = post(
        format!("/api/databases/{db_id}/trash"),
        json!({ "confirmation": "wrong", "expectedTrashedAt": null }),
    )
    .await;
    assert_eq!(
        bad_trash,
        StatusCode::BAD_REQUEST,
        "trash needs the typed name"
    );
    let (tr_st, tr_body) = post(
        format!("/api/databases/{db_id}/trash"),
        json!({ "confirmation": "alice_e2eaudit", "expectedTrashedAt": null }),
    )
    .await;
    assert_eq!(tr_st, StatusCode::OK, "trash db: {tr_body}");
    let trashed_at = tr_body["database"]["trashedAt"]
        .as_str()
        .unwrap()
        .to_owned();
    let (gt_st, _) = post(
        grants_path,
        json!({ "databaseId": db_id, "privileges": ["SELECT"], "expectedPrivileges": ["SELECT"] }),
    )
    .await;
    assert_eq!(
        gt_st,
        StatusCode::CONFLICT,
        "no grants on a trashed database"
    );
    let (rs_st, rs_body) = post(
        format!("/api/databases/{db_id}/restore"),
        json!({ "confirmation": "alice_e2eaudit", "expectedTrashedAt": trashed_at }),
    )
    .await;
    assert_eq!(rs_st, StatusCode::OK, "restore db: {rs_body}");
    assert!(rs_body["database"]["trashedAt"].is_null());

    let delete = |path: String| {
        let (router, cookie, csrf) = (&xpanel_router, &al_cookie, &al_csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xpanel,
                Method::DELETE,
                &path,
                cookie,
                Some(csrf),
                None,
            )
            .await
        }
    };
    let (du_del, du_del_body) = delete(format!("/api/databases/users/{du_id}")).await;
    assert_eq!(du_del, StatusCode::OK, "delete db user: {du_del_body}");
    let (db_del, db_del_body) = delete(format!("/api/databases/{db_id}")).await;
    assert_eq!(db_del, StatusCode::OK, "purge db: {db_del_body}");
    assert!(store.get_database(&db_id).unwrap().is_none());
    let drops = std::fs::read_to_string(fix._sandbox.root.join("agent-drops.log")).unwrap();
    assert!(
        drops.contains(r#""users":["alice_u1"]"#),
        "user dropped on host: {drops}"
    );
    assert!(
        drops.contains(r#""databases":["alice_e2eaudit"]"#),
        "database dropped on host: {drops}"
    );
}

#[tokio::test]
async fn personal_preferences_put_returns_full_view_with_choices_and_revision() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xpanel_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));

    let (al_st, al_cookie_opt, al_csrf_opt, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    assert_eq!(al_st, StatusCode::OK);
    let al_cookie = al_cookie_opt.unwrap();
    let al_csrf = al_csrf_opt.unwrap();

    let (get_st, get_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/auth/personal-preferences",
        &al_cookie,
        None,
        None,
    )
    .await;
    assert_eq!(get_st, StatusCode::OK);
    assert_eq!(get_body["state"], json!("default"));
    let rev0 = get_body["revision"].as_str().unwrap().to_owned();

    let (put_st, put_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::PUT,
        "/api/auth/personal-preferences",
        &al_cookie,
        Some(&al_csrf),
        Some(json!({
            "locale": "en",
            "noticePosition": "top-right",
            "notifications": { "disk": true, "bandwidth": false, "announcements": true },
            "onboardingDismissed": true,
            "timeZone": "UTC",
            "expectedRevision": rev0
        })),
    )
    .await;
    assert_eq!(
        put_st,
        StatusCode::OK,
        "personal preferences put: {put_body}"
    );
    assert_eq!(put_body["state"], json!("saved"));
    assert_eq!(put_body["noticePosition"], json!("top-right"));
    assert!(
        put_body["revision"]
            .as_str()
            .is_some_and(|r| !r.is_empty() && r != rev0)
    );
    assert!(
        put_body["choices"]["positions"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|p| p == "top-right")),
        "expected choices.positions in PUT response: {put_body}"
    );
    assert!(put_body["choices"]["locales"].is_array());
    assert!(put_body["choices"]["timeZones"].is_array());
}

#[tokio::test]
async fn reseller_account_delete_invokes_host_cleanup_with_control_plane_authority() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let sock_path = fix._sandbox.root.join("cleanup-test-agent.sock");
    let listener = tokio::net::UnixListener::bind(&sock_path).expect("bind test unix socket");

    let recorded_requests = Arc::new(tokio::sync::Mutex::new(Vec::<(String, String)>::new()));
    let rec_clone = recorded_requests.clone();
    let fail_next = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fail_clone = fail_next.clone();

    let server_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let rec = rec_clone.clone();
            let fail_flag = fail_clone.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let raw = String::from_utf8_lossy(&buf[..n]).to_string();
                let req_line = raw.lines().next().unwrap_or("").to_string();
                rec.lock().await.push((req_line, raw));

                let (status, body) = if fail_flag.load(std::sync::atomic::Ordering::SeqCst) {
                    (
                        "500 Internal Server Error",
                        r#"{"code":"PRECONDITION_FAILED","detail":"cleanup forced failure"}"#,
                    )
                } else {
                    ("200 OK", r#"{"cleaned":true}"#)
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    let mut cfg = fix.base_state.config.clone();
    cfg.agent_socket_path = sock_path.clone();
    let agent = Arc::new(
        AgentClient::new(sock_path, "phase4b-agent-token-32-bytes-minimum!".into())
            .unwrap()
            .with_strict_ownership(false),
    );
    let custom_state = AppState::from_parts(
        cfg,
        Some(EntryPoint::Xwhm),
        fix.base_state.db.clone(),
        fix.base_state.store.clone(),
        agent,
        SERVER_SECRET.into(),
        Some(INGRESS_SECRET.into()),
    );
    let xwhm_router = build_router(custom_state);

    let (rb_st, rb_cookie_opt, rb_csrf_opt, _) =
        login_portal(&xwhm_router, EntryPoint::Xwhm, "resellerb", TEST_PASSWORD).await;
    assert_eq!(rb_st, StatusCode::OK);
    let rb_cookie = rb_cookie_opt.unwrap();
    let rb_csrf = rb_csrf_opt.unwrap();

    // Create two accounts owned by reseller_b
    for (uname, domain) in [
        ("rdelacct", "rdelacct.example.test"),
        ("rdelerr", "rdelerr.example.test"),
    ] {
        let (cr_st, cr_body) = authed_request(
            &xwhm_router,
            EntryPoint::Xwhm,
            Method::POST,
            "/api/accounts",
            &rb_cookie,
            Some(&rb_csrf),
            Some(json!({
                "username": uname,
                "primaryDomain": domain,
                "planId": fix.reseller_b_plan_id,
                "contactEmail": format!("{uname}@example.test"),
                "password": TEST_PASSWORD
            })),
        )
        .await;
        assert_eq!(cr_st, StatusCode::CREATED, "create {uname}: {cr_body}");
    }

    // Reseller deletes rdelacct -> cleanup must be invoked WITHOUT reseller x-xpanel-principal-id
    let (del_st, del_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::DELETE,
        "/api/accounts/rdelacct",
        &rb_cookie,
        Some(&rb_csrf),
        Some(json!({ "confirmUsername": "rdelacct" })),
    )
    .await;
    assert_eq!(del_st, StatusCode::OK, "delete rdelacct: {del_body}");

    // Every saved change is also applied through POST /state/apply; count only the cleanup.
    let reqs: Vec<(String, String)> = recorded_requests
        .lock()
        .await
        .iter()
        .filter(|(line, _)| !line.starts_with("POST /state/apply "))
        .cloned()
        .collect();
    assert_eq!(reqs.len(), 1, "expected 1 cleanup request, got {reqs:?}");
    assert!(
        reqs[0]
            .0
            .starts_with("POST /host/accounts/rdelacct/cleanup "),
        "unexpected request line: {}",
        reqs[0].0
    );
    assert!(
        !reqs[0]
            .1
            .to_ascii_lowercase()
            .contains("x-xpanel-principal-id:"),
        "cleanup must NOT forward reseller principal id: {}",
        reqs[0].1
    );
    drop(reqs);

    // When agent cleanup fails, DELETE /api/accounts/{id} must surface the error honestly
    fail_next.store(true, std::sync::atomic::Ordering::SeqCst);
    let (fail_st, fail_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::DELETE,
        "/api/accounts/rdelerr",
        &rb_cookie,
        Some(&rb_csrf),
        Some(json!({ "confirmUsername": "rdelerr" })),
    )
    .await;
    assert_eq!(
        fail_st,
        StatusCode::PRECONDITION_FAILED,
        "cleanup failure must be surfaced: {fail_body}"
    );

    server_task.abort();
}

#[tokio::test]
async fn terminal_status_and_account_ticket_unwrap_agent_execution_payload() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let sock_path = fix._sandbox.root.join("term-test-agent.sock");
    let listener = tokio::net::UnixListener::bind(&sock_path).expect("bind test unix socket");

    let server_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let body = r#"{"execution":{"state":"available","idleTimeoutSeconds":900,"absoluteTimeoutSeconds":3600,"maxInputBytes":4096}}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    let mut cfg = fix.base_state.config.clone();
    cfg.agent_socket_path = sock_path.clone();
    let agent = Arc::new(
        AgentClient::new(sock_path, "phase4b-agent-token-32-bytes-minimum!".into())
            .unwrap()
            .with_strict_ownership(false),
    );
    let base_custom = AppState::from_parts(
        cfg,
        Some(EntryPoint::Xwhm),
        fix.base_state.db.clone(),
        fix.base_state.store.clone(),
        agent,
        SERVER_SECRET.into(),
        Some(INGRESS_SECRET.into()),
    );
    let xwhm_router = build_router(base_custom.with_entry_point(EntryPoint::Xwhm));
    let xpanel_router = build_router(base_custom.with_entry_point(EntryPoint::Xpanel));

    let (rt_st, rt_cookie_opt, _, _) =
        login_portal(&xwhm_router, EntryPoint::Xwhm, "root", TEST_PASSWORD).await;
    assert_eq!(rt_st, StatusCode::OK);
    let (srv_st, srv_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/terminal",
        &rt_cookie_opt.unwrap(),
        None,
        None,
    )
    .await;
    assert_eq!(
        srv_st,
        StatusCode::OK,
        "GET /api/server/terminal: {srv_body}"
    );
    assert_eq!(srv_body["available"], json!(true));
    assert_eq!(srv_body["execution"]["state"], json!("available"));

    let (al_st, al_cookie_opt, al_csrf_opt, _) =
        login_portal(&xpanel_router, EntryPoint::Xpanel, "alice", TEST_PASSWORD).await;
    assert_eq!(al_st, StatusCode::OK);
    let (tkt_st, tkt_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/terminal",
        &al_cookie_opt.unwrap(),
        Some(&al_csrf_opt.unwrap()),
        Some(json!({})),
    )
    .await;
    assert_eq!(
        tkt_st,
        StatusCode::CREATED,
        "POST /api/account/terminal: {tkt_body}"
    );
    // The page sends `ticket.ticket` in the four-key open frame; pin that contract end to end.
    let account_ticket = tkt_body["ticket"]["ticket"]
        .as_str()
        .unwrap_or_else(|| panic!("expected ticket.ticket in response: {tkt_body}"));
    assert!(tkt_body["ticket"]["expiresAt"].is_string(), "{tkt_body}");
    assert!(tkt_body.get("token").is_none(), "{tkt_body}");
    let open_frame =
        json!({ "type": "open", "ticket": account_ticket, "cols": 80, "rows": 24 }).to_string();
    assert!(
        matches!(
            xpanel_api::terminal_ws::parse_terminal_client_message(&open_frame),
            Some(xpanel_api::terminal_ws::TerminalClientMessage::Open { ref ticket, .. })
                if ticket == account_ticket
        ),
        "open frame built from the answer must parse: {open_frame}"
    );

    let (rt2_st, rt2_cookie, rt2_csrf, _) =
        login_portal(&xwhm_router, EntryPoint::Xwhm, "root", TEST_PASSWORD).await;
    assert_eq!(rt2_st, StatusCode::OK);
    let (root_st, root_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/terminal",
        &rt2_cookie.unwrap(),
        Some(&rt2_csrf.unwrap()),
        Some(json!({ "password": TEST_PASSWORD })),
    )
    .await;
    assert_eq!(
        root_st,
        StatusCode::CREATED,
        "POST /api/server/terminal: {root_body}"
    );
    assert!(
        root_body["ticket"]["ticket"]
            .as_str()
            .is_some_and(|t| t.len() == 43),
        "root ticket must be ticket.ticket: {root_body}"
    );
    assert!(root_body.get("token").is_none(), "{root_body}");

    server_task.abort();
}

#[tokio::test]
async fn root_password_and_ssh_keys_reach_the_host_and_certificate_issue_fails_closed() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xwhm_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));

    let (_, root_cookie_opt, root_csrf_opt, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let root_cookie = root_cookie_opt.unwrap();
    let root_csrf = root_csrf_opt.unwrap();

    let (rp_st, rp_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/server/root-password",
        &root_cookie,
        Some(&root_csrf),
        Some(json!({ "password": "ChangedRootPassword!42" })),
    )
    .await;
    assert_eq!(rp_st, StatusCode::OK, "root password: {rp_body}");
    assert_eq!(data(rp_body)["outcome"], json!("applied"));
    let log = agent_log(&fix);
    let line = log
        .lines()
        .find(|l| l.starts_with("POST /host/identity/root-password "))
        .expect("the change reaches the host");
    assert!(
        line.ends_with(r#"{"password":"ChangedRootPassword!42"}"#),
        "{line}"
    );

    // Root SSH keys go to the host, which keeps the last key and the keys it did not add.
    let (st, body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/security/ssh/keys",
        &root_cookie,
        Some(&root_csrf),
        Some(json!({ "publicKey": "ssh-ed25519 AAAA", "expectedRevision": "0" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    assert!(agent_log(&fix).contains("POST /host/security/ssh/keys "));

    // Neither reaches the host for a reseller.
    let (_, rc, rcsrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (rc, rcsrf) = (rc.unwrap(), rcsrf.unwrap());
    for (method, path, body) in [
        (
            Method::PUT,
            "/api/server/root-password",
            json!({ "password": "ResellerTry!12345" }),
        ),
        (
            Method::POST,
            "/api/security/ssh/keys",
            json!({ "publicKey": "x" }),
        ),
        (
            Method::DELETE,
            "/api/security/ssh/keys",
            json!({ "fingerprint": "x" }),
        ),
    ] {
        let (st, body) = authed_request(
            &xwhm_router,
            EntryPoint::Xwhm,
            method,
            path,
            &rc,
            Some(&rcsrf),
            Some(body),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{path}: {body}");
    }
    assert!(!agent_log(&fix).contains("ResellerTry"));

    // The caller's panel password must stay unchanged.
    let (relogin_st, _, _, _) =
        login_portal(&xwhm_router, EntryPoint::Xwhm, "root", TEST_PASSWORD).await;
    assert_eq!(relogin_st, StatusCode::OK);

    // Issuing goes through the host engine; with no engine reachable nothing is recorded.
    let (issue_st, issue_body) = authed_request(
        &xwhm_router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/accounts/alice/certificates",
        &root_cookie,
        Some(&root_csrf),
        Some(json!({ "domain": "alice.example.test" })),
    )
    .await;
    assert!(
        !issue_st.is_success(),
        "certificate issue without engine: {issue_st} {issue_body}"
    );
    assert!(
        fix.base_state
            .store
            .list_certificates(None)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn saved_host_change_is_applied_and_a_failed_apply_is_reported() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let sock_path = fix._sandbox.root.join("apply-fail-agent.sock");
    let listener = tokio::net::UnixListener::bind(&sock_path).expect("bind test unix socket");
    let seen = Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
    let seen_c = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let seen = seen_c.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let line = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_owned();
                seen.lock().await.push(line);
                let body = r#"{"code":"PRECONDITION_FAILED","detail":"nginx -t failed"}"#;
                let resp = format!(
                    "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    let mut cfg = fix.base_state.config.clone();
    cfg.agent_socket_path = sock_path.clone();
    let agent = Arc::new(
        AgentClient::new(sock_path, "phase4b-agent-token-32-bytes-minimum!".into())
            .unwrap()
            .with_strict_ownership(false),
    );
    let router = build_router(AppState::from_parts(
        cfg,
        Some(EntryPoint::Xwhm),
        fix.base_state.db.clone(),
        fix.base_state.store.clone(),
        agent,
        SERVER_SECRET.into(),
        Some(INGRESS_SECRET.into()),
    ));
    let (_, cookie, csrf, _) = login_portal(&router, EntryPoint::Xwhm, "root", TEST_PASSWORD).await;
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());

    add_shared_ip(&fix, "203.0.113.20");
    let (st, body) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/accounts/alice/ip",
        &cookie,
        Some(&csrf),
        Some(json!({ "ipv4": "203.0.113.20" })),
    )
    .await;
    assert!(
        !st.is_success(),
        "a failed apply must not answer success: {st} {body}"
    );
    assert_eq!(body["details"]["stateChanged"], json!(true), "{body}");
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|m| m.contains("applying it to the server failed")),
        "{body}"
    );
    assert!(
        seen.lock()
            .await
            .iter()
            .any(|l| l.starts_with("POST /state/apply ")),
        "the saved change must be sent to the agent for apply"
    );
}

#[tokio::test]
async fn default_site_requests_reach_root_only_in_the_shape_the_page_reads() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let path = "/api/server/default-site/requests";
    let (st, body) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        path,
        &cookie,
        Some(&csrf),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let observation = &body["observation"];
    assert_eq!(observation["state"], "read");
    assert_eq!(observation["truncated"], false);
    assert_eq!(observation["items"][0]["host"], "stray.example.test");
    assert_eq!(observation["items"][0]["status"], 404);
    let drops = std::fs::read_to_string(fix._sandbox.root.join("agent-drops.log")).unwrap();
    assert_eq!(drops.matches("GET /host/default-site/requests ").count(), 1);

    let (_, rc, rcsrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        path,
        &rc.unwrap(),
        rcsrf.as_deref(),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let drops = std::fs::read_to_string(fix._sandbox.root.join("agent-drops.log")).unwrap();
    assert_eq!(drops.matches("GET /host/default-site/requests ").count(), 1);
}

#[tokio::test]
async fn account_termination_reports_a_failed_host_cleanup() {
    // The stub agent applies state but refuses the host cleanup route.
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let (st, body) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::DELETE,
        "/api/accounts/alice",
        &cookie,
        Some(&csrf),
        Some(json!({ "confirmUsername": "alice" })),
    )
    .await;
    assert!(
        !st.is_success(),
        "a failed cleanup must not answer success: {st} {body}"
    );
    assert_eq!(body["details"]["stateChanged"], json!(true), "{body}");
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|m| m.contains("removing it from the server failed")),
        "{body}"
    );
}

#[tokio::test]
async fn remote_database_access_is_saved_validated_and_revisioned() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let path = "/api/account/database-remote-access";
    let (st, view) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::GET,
        path,
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["capability"]["canChange"], json!(true));
    let rev0 = view["revision"].as_str().unwrap().to_owned();
    let post = |body: Value| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xpanel,
                Method::POST,
                path,
                cookie,
                Some(csrf),
                Some(body),
            )
            .await
        }
    };
    let (any_st, _) =
        post(json!({ "action": "add", "expectedRevision": rev0, "host": "%", "comment": "" }))
            .await;
    assert_eq!(
        any_st,
        StatusCode::BAD_REQUEST,
        "any-host access is refused"
    );
    let (add_st, added) = post(json!({ "action": "add", "expectedRevision": rev0, "host": "198.51.100.%", "comment": "office" })).await;
    assert_eq!(
        add_st,
        StatusCode::BAD_REQUEST,
        "only canonical hosts are stored: {added}"
    );
    let (add_st, added) = post(json!({ "action": "add", "expectedRevision": rev0, "host": "198.51.100.0/24", "comment": "office" })).await;
    assert_eq!(add_st, StatusCode::OK, "{added}");
    assert_eq!(added["entries"][0]["host"], json!("198.51.100.0/24"));
    assert_eq!(added["application"]["status"], json!("applied"));
    let (stale_st, _) =
        post(json!({ "action": "remove", "expectedRevision": rev0, "host": "198.51.100.0/24" }))
            .await;
    assert_eq!(
        stale_st,
        StatusCode::CONFLICT,
        "a stale revision is refused"
    );
    let rev1 = added["revision"].as_str().unwrap().to_owned();
    let (rm_st, removed) =
        post(json!({ "action": "remove", "expectedRevision": rev1, "host": "198.51.100.0/24" }))
            .await;
    assert_eq!(rm_st, StatusCode::OK, "{removed}");
    assert_eq!(removed["entries"], json!([]));
}

#[tokio::test]
async fn database_rename_copies_moves_state_then_drops_the_old_copy() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let (st, created) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/databases",
        &cookie,
        Some(&csrf),
        Some(json!({ "name": "alice_old" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    let id = created["database"]["id"].as_str().unwrap().to_owned();
    let (st, renamed) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::POST,
        &format!("/api/databases/{id}/rename"),
        &cookie,
        Some(&csrf),
        Some(json!({ "name": "alice_new" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{renamed}");
    assert_eq!(renamed["database"]["name"], json!("alice_new"));
    assert_eq!(
        renamed["database"]["id"],
        json!(id),
        "the id, and so the grants, stay"
    );
    let log = std::fs::read_to_string(fix._sandbox.root.join("agent-drops.log")).unwrap();
    let copy = log
        .find(r#""from":"alice_old","to":"alice_new""#)
        .expect("copied on the host");
    let drop = log
        .find(r#""databases":["alice_old"]"#)
        .expect("old copy dropped");
    assert!(
        copy < drop,
        "the copy happens before the old database is dropped: {log}"
    );
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::POST,
        &format!("/api/databases/{id}/rename"),
        &cookie,
        Some(&csrf),
        Some(json!({ "name": "bob_x" })),
    )
    .await;
    assert!(!st.is_success(), "a name outside the account is refused");
}

#[tokio::test]
async fn postgresql_roles_and_databases_store_verifiers_and_reach_the_host() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let base = "/api/account/database-engines/postgresql";
    let call = |method: Method, path: String, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xpanel,
                method,
                &path,
                cookie,
                Some(csrf),
                body,
            )
            .await
        }
    };
    let (st, view) = call(Method::GET, base.to_owned(), None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    let (st, user) = call(
        Method::POST,
        format!("{base}/users"),
        Some(json!({ "name": "alice_pg", "password": "Pg-Secret-123" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{user}");
    let uid = user["user"]["id"].as_str().unwrap().to_owned();
    let raw = std::fs::read_to_string(
        fix._sandbox
            .root
            .join("accounts/alice/databases/postgresql/users/alice_pg.json"),
    )
    .unwrap();
    assert!(
        raw.contains("SCRAM-SHA-256$4096:") && !raw.contains("Pg-Secret-123"),
        "only the verifier is stored"
    );
    let (st, db) = call(
        Method::POST,
        format!("{base}/databases"),
        Some(json!({ "name": "alice_pgdb" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{db}");
    let did = db["database"]["id"].as_str().unwrap().to_owned();
    let (st, _) = call(
        Method::DELETE,
        format!("{base}/users/{uid}"),
        Some(json!({ "confirmation": "alice_pg" })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "a role that owns a database stays"
    );
    let (st, _) = call(
        Method::DELETE,
        format!("{base}/databases/{did}"),
        Some(json!({ "confirmation": "wrong" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "delete needs the typed name");
    let (st, tr) = call(
        Method::POST,
        format!("{base}/databases/{did}/trash"),
        Some(json!({ "confirmation": "alice_pgdb", "expectedTrashedAt": null })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{tr}");
    let (st, _) = call(
        Method::DELETE,
        format!("{base}/databases/{did}"),
        Some(json!({ "confirmation": "alice_pgdb" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call(
        Method::DELETE,
        format!("{base}/users/{uid}"),
        Some(json!({ "confirmation": "alice_pg" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let log = std::fs::read_to_string(fix._sandbox.root.join("agent-drops.log")).unwrap();
    assert!(
        log.contains("POST /accounts/alice/postgresql/apply"),
        "{log}"
    );
    assert!(
        log.contains(r#""databases":["alice_pgdb"]"#) && log.contains(r#""users":["alice_pg"]"#),
        "{log}"
    );
}

#[tokio::test]
async fn mail_forwarders_reach_the_routing_files_only_for_owned_domains() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xpanel,
                method,
                path,
                cookie,
                Some(csrf),
                body,
            )
            .await
        }
    };
    let routing = || saved_mail(&fix, "forwarders");
    let (st, created) = call(
        Method::POST,
        "/api/mail/forwarders",
        Some(json!({ "sourceAddress": "Sales@Alice.example.test", "action": "forward", "destinations": ["x@remote.test"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    assert_eq!(routing()[0]["sourceAddress"], "sales@alice.example.test");
    let (st, _) = call(
        Method::POST,
        "/api/mail/forwarders",
        Some(
            json!({ "sourceAddress": "a@foreign.example.test", "destinations": ["x@remote.test"] }),
        ),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::NOT_FOUND,
        "another account's domain is refused"
    );
    let (st, _) = call(
        Method::POST,
        "/api/mail/forwarders",
        Some(json!({ "sourceAddress": "x@alice.example.test", "destinations": ["y@alice.example.test"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, looped) = call(
        Method::POST,
        "/api/mail/forwarders",
        Some(json!({ "sourceAddress": "y@alice.example.test", "destinations": ["x@alice.example.test"] })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "a forwarding loop is refused: {looped}"
    );
    assert_eq!(routing().as_array().unwrap().len(), 2);
    let (st, def) = call(
        Method::PUT,
        "/api/mail/default-addresses",
        Some(json!({ "domain": "alice.example.test", "kind": "forward", "destination": "catch@remote.test" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{def}");
    let (_, list) = call(Method::GET, "/api/mail/default-addresses", None).await;
    let list = list.get("data").unwrap_or(&list).clone();
    assert_eq!(list["defaultAddresses"][0]["kind"], "forward", "{list}");
    let (_, fwds) = call(Method::GET, "/api/mail/forwarders", None).await;
    let fwds = fwds.get("data").unwrap_or(&fwds).clone();
    assert_eq!(fwds["forwarders"].as_array().unwrap().len(), 2);
    let id = routing()[0]["id"].as_str().unwrap().to_owned();
    let path: &'static str = Box::leak(format!("/api/mail/forwarders/{id}").into_boxed_str());
    let (st, _) = call(Method::DELETE, path, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(routing().as_array().unwrap().len(), 1);
}

fn seed_mailbox(fix: &TestFixture, account: &str, login: &str) {
    let acct = fix.base_state.store.get_account(account).unwrap().unwrap();
    fix.base_state
        .store
        .create_service_user(
            &NewServiceUser {
                id: None,
                account_id: acct.id,
                login: login.into(),
                password_hash: format!("{{ARGON2ID}}{}", fix.root_pw_hash),
                services: ServiceUserServices {
                    email: true,
                    ftp: false,
                    webdisk: false,
                },
                mailbox_quota_mb: Limit::Bounded(256),
                ftp_dir: "public_html".into(),
                webdisk_read_only: None,
            },
            &MutationOptions::default(),
        )
        .expect("create mailbox");
}

/// One mail list as the panel saved it across every account's mail files.
fn saved_mail(fix: &TestFixture, list: &str) -> Value {
    let routing = fix.base_state.store.get_mail_routing().unwrap();
    let all = serde_json::to_value(routing.unwrap_or_default()).unwrap();
    all.get(list).cloned().unwrap_or_else(|| json!([]))
}

fn saved_json(fix: &TestFixture, rel: &str) -> Value {
    std::fs::read_to_string(fix._sandbox.root.join(rel))
        .map(|raw| serde_json::from_str(&raw).unwrap())
        .unwrap_or(Value::Null)
}

fn data(v: Value) -> Value {
    v.get("data").cloned().unwrap_or(v)
}

#[tokio::test]
async fn mail_filters_reach_the_filters_file_with_revision_checks() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_mailbox(&fix, "alice", "info@alice.example.test");
    seed_mailbox(&fix, "bob", "info@foreign.example.test");
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: String, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            let (st, body) = authed_request(
                router,
                EntryPoint::Xpanel,
                method,
                &path,
                cookie,
                Some(csrf),
                body,
            )
            .await;
            (st, data(body))
        }
    };
    let filters = || saved_mail(&fix, "filters");
    let named = |id: &str| {
        filters()
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["id"] == id)
            .map(|f| f["name"].clone())
            .unwrap()
    };
    let mailbox_scope = "scope=mailbox&mailbox=info%40alice.example.test".to_owned();

    let (st, created) = call(
        Method::POST,
        "/api/mail/filters".into(),
        Some(json!({
            "scope": "mailbox", "mailbox": "Info@Alice.example.test", "name": "Invoices",
            "conditions": [{ "field": "subject", "comparator": "contains", "value": "Invoice" }],
            "actions": [{ "type": "fileinto", "target": "Invoices" }],
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    assert_eq!(created["application"]["state"], "applied", "{created}");
    let saved = filters();
    assert_eq!(saved.as_array().unwrap().len(), 1, "{saved}");
    assert_eq!(saved[0]["scope"], "mailbox");
    assert_eq!(saved[0]["mailbox"], "info@alice.example.test");
    assert_eq!(saved[0]["priority"], 1);
    assert!(saved[0].get("compiledSieve").is_none(), "{saved}");
    let first = saved[0]["id"].as_str().unwrap().to_owned();

    let (st, global) = call(
        Method::POST,
        "/api/mail/filters".into(),
        Some(json!({
            "scope": "global", "name": "Spam",
            "conditions": [{ "field": "header", "headerName": "X-Spam", "comparator": "is", "value": "yes" }],
            "actions": [{ "type": "discard" }],
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{global}");

    let (st, view) = call(
        Method::GET,
        format!("/api/mail/filters?{mailbox_scope}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["filters"].as_array().unwrap().len(), 1, "{view}");
    assert_eq!(view["filters"][0]["validation"]["status"], "valid");
    assert!(
        view["compiledSieve"]
            .as_str()
            .is_some_and(|s| s.contains("fileinto") && s.contains("\"Invoices\"")),
        "{view}"
    );
    let revision = view["revision"].as_str().unwrap().to_owned();

    // a stale revision is refused and changes nothing
    let stale = "0".repeat(64);
    let (st, _) = call(
        Method::PATCH,
        format!("/api/mail/filters/{first}"),
        Some(json!({ "name": "Bills", "expectedRevision": stale })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(named(&first), "Invoices");
    let (st, updated) = call(
        Method::PATCH,
        format!("/api/mail/filters/{first}"),
        Some(json!({ "name": "Bills", "expectedRevision": revision })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{updated}");
    assert_eq!(named(&first), "Bills");

    let (st, second) = call(
        Method::POST,
        "/api/mail/filters".into(),
        Some(json!({
            "scope": "mailbox", "mailbox": "info@alice.example.test", "name": "Boss",
            "conditions": [{ "field": "from", "comparator": "is", "value": "boss@remote.test" }],
            "actions": [{ "type": "mark-read" }, { "type": "stop" }],
            "expectedRevision": updated["revision"],
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{second}");
    let second_id = second["filter"]["id"].as_str().unwrap().to_owned();
    let order = json!([second_id, first]);
    let (st, _) = call(
        Method::POST,
        "/api/mail/filters/reorder".into(),
        Some(json!({ "scope": "mailbox", "mailbox": "info@alice.example.test", "orderedIds": order, "expectedRevision": updated["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "a stale reorder is refused");
    let (st, reordered) = call(
        Method::POST,
        "/api/mail/filters/reorder".into(),
        Some(json!({ "scope": "mailbox", "mailbox": "info@alice.example.test", "orderedIds": order, "expectedRevision": second["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{reordered}");
    let priority_of = |id: &str| {
        filters()
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .unwrap()["priority"]
            .clone()
    };
    assert_eq!(priority_of(&second_id), 1);
    assert_eq!(priority_of(&first), 2);

    // dry run: the account-wide rule runs first, then the mailbox's own in their order
    let (st, trace) = call(
        Method::POST,
        "/api/mail/filters/test".into(),
        Some(
            json!({ "scope": "mailbox", "mailbox": "info@alice.example.test",
            "message": { "from": "someone@remote.test", "subject": "Invoice 42" } }),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{trace}");
    assert_eq!(trace["rules"].as_array().unwrap().len(), 3, "{trace}");
    assert_eq!(trace["rules"][0]["name"], "Spam");
    assert_eq!(trace["rules"][0]["matched"], false);
    assert_eq!(trace["rules"][2]["matched"], true);
    assert_eq!(trace["outcome"]["folders"], json!(["Invoices"]), "{trace}");

    // another account's mailbox is refused
    let (st, _) = call(
        Method::POST,
        "/api/mail/filters".into(),
        Some(json!({
            "scope": "mailbox", "mailbox": "info@foreign.example.test", "name": "X",
            "conditions": [], "actions": [{ "type": "keep" }],
        })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    // a rule the renderer refuses (an empty match value) is refused
    let (st, refused) = call(
        Method::POST,
        "/api/mail/filters".into(),
        Some(json!({
            "scope": "global", "name": "Empty",
            "conditions": [{ "field": "subject", "comparator": "contains", "value": "" }],
            "actions": [{ "type": "keep" }],
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(filters().as_array().unwrap().len(), 3);

    let (_, view) = call(
        Method::GET,
        format!("/api/mail/filters?{mailbox_scope}"),
        None,
    )
    .await;
    let (st, _) = call(
        Method::DELETE,
        format!("/api/mail/filters/{first}"),
        Some(json!({ "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let left = filters();
    assert_eq!(left.as_array().unwrap().len(), 2);
    assert!(
        left.as_array()
            .unwrap()
            .iter()
            .all(|r| r["id"] != first.as_str())
    );
    assert_eq!(global["filter"]["scope"], "global");
}

#[tokio::test]
async fn address_autoresponders_are_saved_only_for_addresses_without_a_mailbox() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_mailbox(&fix, "alice", "info@alice.example.test");
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            let (st, body) = authed_request(
                router,
                EntryPoint::Xpanel,
                method,
                "/api/mail/autoresponders",
                cookie,
                Some(csrf),
                body,
            )
            .await;
            (st, data(body))
        }
    };
    let saved = || saved_mail(&fix, "autoresponders");
    let reply = json!({
        "enabled": true, "subject": "Thanks", "body": "We got your message.", "htmlBody": "",
        "startDate": null, "endDate": "2027-01-01T00:00:00.000Z", "replyIntervalHours": 24,
    });
    let with = |extra: Value| {
        let mut body = reply.clone();
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        body
    };

    let (st, refused) = call(
        Method::PUT,
        Some(with(json!({ "address": "info@alice.example.test" }))),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "a mailbox address is refused: {refused}"
    );
    let (st, _) = call(
        Method::PUT,
        Some(with(json!({ "address": "sales@foreign.example.test" }))),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::NOT_FOUND,
        "another account's domain is refused"
    );
    assert_eq!(saved(), json!([]));

    let (st, put) = call(
        Method::PUT,
        Some(with(json!({ "address": "Sales@Alice.example.test" }))),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{put}");
    assert_eq!(saved()[0]["address"], "sales@alice.example.test");
    assert_eq!(saved()[0]["replyIntervalHours"], 24);
    let (st, again) = call(
        Method::PUT,
        Some(with(json!({ "address": "sales@alice.example.test" }))),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "an existing autoresponder needs its revision: {again}"
    );

    let (st, list) = call(Method::GET, None).await;
    assert_eq!(st, StatusCode::OK, "{list}");
    assert_eq!(list["mailboxes"], json!(["info@alice.example.test"]));
    let entry = &list["autoresponders"][0];
    assert_eq!(entry["kind"], "address");
    assert_eq!(entry["address"], "sales@alice.example.test");
    let (st, _) = call(
        Method::DELETE,
        Some(
            json!({ "address": "sales@alice.example.test", "expectedRevision": entry["revision"] }),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(saved(), json!([]));
}

#[tokio::test]
async fn webmail_vacation_and_filters_belong_to_the_mailbox_login() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_mailbox(&fix, "alice", "inbox@alice.example.test");
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xmail));
    let (st, cookie, csrf, _) = login_portal(
        &router,
        EntryPoint::Xmail,
        "inbox@alice.example.test",
        TEST_PASSWORD,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            let (st, body) = authed_request(
                router,
                EntryPoint::Xmail,
                method,
                path,
                cookie,
                Some(csrf),
                body,
            )
            .await;
            (st, data(body))
        }
    };

    let (st, empty) = call(Method::GET, "/api/webmail/vacation", None).await;
    assert_eq!(st, StatusCode::OK, "{empty}");
    assert_eq!(empty["vacation"], Value::Null);
    assert_eq!(empty["application"]["state"], "applied");
    let vacation = json!({
        "enabled": true, "subject": "Away", "body": "Back on Monday.", "htmlBody": "",
        "startDate": null, "endDate": null, "replyIntervalHours": 48,
    });
    let mut stale = vacation.clone();
    stale["expectedRevision"] = json!("0".repeat(64));
    let (st, _) = call(Method::PUT, "/api/webmail/vacation", Some(stale)).await;
    assert_eq!(st, StatusCode::CONFLICT);
    let mut put = vacation.clone();
    put["expectedRevision"] = empty["revision"].clone();
    let (st, saved) = call(Method::PUT, "/api/webmail/vacation", Some(put)).await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["application"]["state"], "applied");
    assert!(
        saved["vacation"]["compiledSieve"]
            .as_str()
            .is_some_and(|s| s.contains("vacation :days 2")),
        "{saved}"
    );
    let file = saved_json(
        &fix,
        "accounts/alice/mail/alice.example.test/vacations/inbox%40alice.example.test.json",
    );
    let alice = fix.base_state.store.get_account("alice").unwrap().unwrap();
    assert_eq!(file["subject"], "Away");
    assert_eq!(file["ownerAuthority"]["accountId"], alice.id.as_str());
    assert!(
        file["ownerAuthority"]["serviceUserId"].is_string(),
        "{file}"
    );
    let (_, read) = call(Method::GET, "/api/webmail/autoresponder", None).await;
    assert_eq!(read["revision"], saved["revision"]);
    assert_eq!(read["vacation"]["replyIntervalHours"], 48);

    // filters: the mailbox's own scope only
    let (st, global) = call(
        Method::POST,
        "/api/webmail/filters",
        Some(json!({ "scope": "global", "name": "All", "conditions": [], "actions": [{ "type": "keep" }] })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{global}");
    let (st, created) = call(
        Method::POST,
        "/api/webmail/filters",
        Some(json!({ "name": "News", "conditions": [{ "field": "subject", "comparator": "contains", "value": "news" }],
            "actions": [{ "type": "fileinto", "target": "News" }] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    let rules = saved_mail(&fix, "filters");
    assert_eq!(rules[0]["mailbox"], "inbox@alice.example.test");
    assert_eq!(rules[0]["accountId"], alice.id.as_str());
    let (st, list) = call(Method::GET, "/api/webmail/filters", None).await;
    assert_eq!(st, StatusCode::OK, "{list}");
    assert_eq!(list["context"]["scope"], "mailbox");
    assert_eq!(list["filters"][0]["name"], "News");
}

fn test_store(fix: &TestFixture) -> StateStore {
    StateStore::new(StateStoreConfig {
        root: fix._sandbox.root.clone(),
        state_gid: None,
    })
}

fn agent_log(fix: &TestFixture) -> String {
    std::fs::read_to_string(fix._sandbox.root.join("agent-drops.log")).unwrap_or_default()
}

#[tokio::test]
async fn server_database_pages_are_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (st, cookie, csrf, body) =
        login_portal(&router, EntryPoint::Xwhm, "resellera", TEST_PASSWORD).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for (method, path, body) in [
        (Method::GET, "/api/server/databases/settings", None),
        (Method::GET, "/api/server/databases/access-hosts", None),
        (
            Method::PUT,
            "/api/server/databases/settings",
            Some(
                json!({ "autotuneLimits": false, "innodbBufferPoolByRam": true, "expectedRevision": "x" }),
            ),
        ),
        (
            Method::POST,
            "/api/server/databases/ownership",
            Some(json!({ "account": "alice", "databases": ["alice_legacy"], "users": [] })),
        ),
        (
            Method::POST,
            "/api/server/databases/postgresql/roles",
            Some(json!({})),
        ),
        (
            Method::POST,
            "/api/server/databases/tuning/apply",
            Some(json!({})),
        ),
    ] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            method,
            path,
            &cookie,
            Some(&csrf),
            body,
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st} {res}"
        );
    }
    let store = test_store(&fix);
    assert!(
        store
            .server_settings()
            .read_value_if_exists("tweak-settings.json")
            .unwrap()
            .is_none()
    );
    assert!(
        !agent_log(&fix).contains("/host/databases/"),
        "nothing reached the host"
    );
}

#[tokio::test]
async fn sql_tweak_settings_are_saved_with_revision_checks_and_applied() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let path = "/api/server/databases/settings";
    let (st, view) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        path,
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["state"], json!("read"));
    assert_eq!(view["autotuneLimits"], json!(true));
    let put = |revision: Value| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xwhm,
                Method::PUT,
                path,
                cookie,
                Some(csrf),
                Some(json!({
                    "autotuneLimits": false,
                    "innodbBufferPoolByRam": true,
                    "expectedRevision": revision,
                })),
            )
            .await
        }
    };
    let (st, saved) = put(view["revision"].clone()).await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["application"]["status"], json!("applied"));
    assert_ne!(saved["revision"], view["revision"]);
    let file = test_store(&fix)
        .server_settings()
        .read_value_if_exists("tweak-settings.json")
        .unwrap()
        .unwrap();
    assert_eq!(file["sql.autotuneLimits"], json!(false));
    assert_eq!(file["sql.innodbBufferPoolByRam"], json!(true));
    assert!(
        agent_log(&fix).contains("POST /state/apply"),
        "applied on the host"
    );
    let (st, stale) = put(view["revision"].clone()).await;
    assert_eq!(st, StatusCode::CONFLICT, "{stale}");
}

#[tokio::test]
async fn access_hosts_are_saved_and_pushed_to_every_active_account() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xwhm,
                method,
                path,
                cookie,
                Some(csrf),
                body,
            )
            .await
        }
    };
    let (st, refused) = call(
        Method::POST,
        "/api/server/databases/access-hosts/push",
        Some(json!({})),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::PRECONDITION_FAILED,
        "nothing to push: {refused}"
    );
    let (_, view) = call(Method::GET, "/api/server/databases/access-hosts", None).await;
    assert_eq!(view["hosts"], json!([]));
    let (st, saved) = call(
        Method::PUT,
        "/api/server/databases/access-hosts",
        Some(json!({
            "hosts": [{ "host": "203.0.113.7", "comment": "office" }],
            "expectedRevision": view["revision"],
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["hosts"][0]["host"], json!("203.0.113.7"));
    let (st, report) = call(
        Method::POST,
        "/api/server/databases/access-hosts/push",
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{report}");
    let rows = report["accounts"].as_array().unwrap();
    assert!(rows.iter().any(|r| r["account"] == json!("alice")
        && r["state"] == json!("applied")
        && r["added"] == json!(["203.0.113.7"])));
    let store = test_store(&fix);
    let alice = store.get_account("alice").unwrap().unwrap();
    assert!(
        alice
            .database_remote_access
            .unwrap_or_default()
            .iter()
            .any(|e| e.host == "203.0.113.7")
    );
    assert!(agent_log(&fix).contains("POST /state/apply"));
    let (_, again) = call(
        Method::POST,
        "/api/server/databases/access-hosts/push",
        Some(json!({})),
    )
    .await;
    assert!(
        again["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["state"] == json!("unchanged")),
        "{again}"
    );
}

#[tokio::test]
async fn database_map_adopts_server_databases_and_users_into_an_account() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let map = |body: Value| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xwhm,
                Method::POST,
                "/api/server/databases/ownership",
                cookie,
                Some(csrf),
                Some(body),
            )
            .await
        }
    };
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/databases/ownership/inspect",
        &cookie,
        Some(&csrf),
        Some(json!({ "username": "alice", "databases": [], "users": ["alice_lu"] })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::NOT_FOUND,
        "stored hashes stay inside the API"
    );
    let (st, res) =
        map(json!({ "account": "bob", "databases": ["alice_legacy"], "users": [] })).await;
    assert!(st.is_client_error(), "outside bob's prefix: {st} {res}");
    let (st, res) =
        map(json!({ "account": "alice", "databases": ["alice_missing"], "users": [] })).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "not on the server: {res}");
    let (st, res) =
        map(json!({ "account": "alice", "databases": [], "users": ["alice_lu"] })).await;
    assert_eq!(
        st,
        StatusCode::PRECONDITION_FAILED,
        "the user's grant is on a database alice does not own yet: {res}"
    );
    let (st, res) = map(json!({
        "account": "alice",
        "databases": ["alice_legacy"],
        "users": ["alice_lu"],
    }))
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["account"], json!("alice"));
    let store = test_store(&fix);
    let alice = store.get_account("alice").unwrap().unwrap();
    let db = store
        .list_databases(Some(&alice.id))
        .unwrap()
        .into_iter()
        .find(|d| d.name == "alice_legacy")
        .expect("database adopted");
    let user = store
        .list_stored_database_users(Some(&alice.id))
        .unwrap()
        .into_iter()
        .find(|u| u.name == "alice_lu")
        .expect("user adopted");
    assert_eq!(
        user.auth_string,
        "*0123456789ABCDEF0123456789ABCDEF01234567"
    );
    assert_eq!(user.grants.len(), 1);
    assert_eq!(user.grants[0].database_id, db.id);
    let log = agent_log(&fix);
    assert!(
        log.contains("POST /host/databases/ownership/inspect"),
        "{log}"
    );
    assert!(log.contains("POST /state/apply"), "{log}");
    let (st, res) =
        map(json!({ "account": "alice", "databases": ["alice_legacy"], "users": [] })).await;
    assert_eq!(st, StatusCode::CONFLICT, "already owned: {res}");
    assert_eq!(res["reason"], json!("database_name_taken"), "{res}");
}

#[tokio::test]
async fn postgresql_roles_are_created_for_accounts_without_one() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let store = test_store(&fix);
    let (st, view) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/databases/postgresql",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["running"], json!(true));
    let listed = view["accountsWithoutRole"].as_array().unwrap();
    assert!(
        listed.contains(&json!("alice")) && listed.contains(&json!("bob")),
        "{view}"
    );
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/databases/postgresql/roles",
        &cookie,
        Some(&csrf),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert!(res["created"].as_array().unwrap().contains(&json!("alice")));
    assert_eq!(res["application"]["status"], json!("applied"));
    assert!(store.accounts_without_postgresql_role().unwrap().is_empty());
    let alice = store.get_account("alice").unwrap().unwrap();
    let role = store.list_stored_postgresql_users(Some(&alice.id)).unwrap();
    assert_eq!(role[0].name, "alice_owner");
    assert!(role[0].auth_string.starts_with("SCRAM-SHA-256$4096:"));
    let log = agent_log(&fix);
    assert!(log.contains("GET /host/databases/postgresql"), "{log}");
    assert!(log.contains("POST /state/apply"), "{log}");
}

#[tokio::test]
async fn postgresql_superuser_password_reaches_the_host_with_its_verifier_only_from_root() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let path = "/api/server/databases/postgresql/superuser-password";
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        path,
        &cookie,
        Some(&csrf),
        Some(json!({ "password": "short" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        path,
        &cookie,
        Some(&csrf),
        Some(json!({ "password": "pencil-sharp-9" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let log = agent_log(&fix);
    let line = log
        .lines()
        .find(|l| l.starts_with("POST /host/databases/postgresql/superuser-password"))
        .expect("sent to the host");
    assert!(
        line.contains(r#""verifier":"SCRAM-SHA-256$4096:"#),
        "{line}"
    );
}

#[tokio::test]
async fn ssl_storage_generates_keys_and_requests_and_shows_keys_only_to_their_account() {
    use std::os::unix::fs::PermissionsExt;
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: &str, body: Option<Value>| {
        let (router, cookie, csrf, path) = (&router, &cookie, &csrf, path.to_owned());
        async move {
            let (st, body) = authed_request(
                router,
                EntryPoint::Xpanel,
                method,
                &path,
                cookie,
                Some(csrf),
                body,
            )
            .await;
            (st, data(body))
        }
    };

    let (st, made) = call(
        Method::POST,
        "/api/accounts/alice/ssl/keys",
        Some(json!({ "keyType": "ecdsa-prime256v1", "label": "Main key" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{made}");
    assert!(!made.to_string().contains("PRIVATE KEY"), "{made}");
    let key = &made["keys"][0];
    assert_eq!(key["keyType"], "ec");
    assert_eq!(key["curve"], "prime256v1");
    let key_id = key["id"].as_str().unwrap().to_owned();
    assert_eq!(made["defaultKeyType"], "rsa-2048");

    let alice = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let store_file = fix
        ._sandbox
        .root
        .join(format!("ssl/accounts/{}/store.json", alice.id));
    let mode = fs::metadata(&store_file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    let (st, csr) = call(
        Method::POST,
        "/api/accounts/alice/ssl/csrs",
        Some(json!({ "keyId": key_id, "names": ["alice.example.test", "www.alice.example.test"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{csr}");
    assert_eq!(csr["csrs"][0]["id"], key_id.as_str());
    assert_eq!(csr["csrs"][0]["commonName"], "alice.example.test");
    assert_eq!(csr["csrs"][0]["publicKeySha256"], key["publicKeySha256"]);

    let (st, bad) = call(
        Method::POST,
        "/api/accounts/alice/ssl/csrs",
        Some(json!({ "keyType": "dsa-1024", "names": ["alice.example.test"] })),
    )
    .await;
    assert!(!st.is_success(), "{bad}");
    assert_eq!(bad["reason"], "key_strength", "{bad}");

    // The key PEM is shown to its own account, never to another one.
    let (st, shown) = call(
        Method::GET,
        &format!("/api/accounts/alice/ssl/keys/{key_id}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{shown}");
    assert!(
        shown["pem"]
            .as_str()
            .unwrap()
            .starts_with("-----BEGIN PRIVATE KEY-----")
    );
    assert!(shown["item"].get("pem").is_none());
    let (st, foreign) = call(Method::GET, "/api/accounts/bob/ssl", None).await;
    assert!(
        st == StatusCode::FORBIDDEN || st == StatusCode::NOT_FOUND,
        "{st} {foreign}"
    );

    // A rename changes only the label; a delete needs the time the item was read.
    let (st, renamed) = call(
        Method::PATCH,
        &format!("/api/accounts/alice/ssl/keys/{key_id}"),
        Some(json!({ "label": "Renamed", "publicKeySha256": "00" })),
    )
    .await;
    assert!(!st.is_success(), "{renamed}");
    let (st, stale) = call(
        Method::DELETE,
        &format!("/api/accounts/alice/ssl/keys/{key_id}"),
        Some(json!({ "modifiedAt": "2000-01-01T00:00:00.000Z" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{stale}");
    let (st, removed) = call(
        Method::DELETE,
        &format!("/api/accounts/alice/ssl/keys/{key_id}"),
        Some(json!({ "modifiedAt": key["modifiedAt"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{removed}");
    assert!(removed["keys"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn certificate_install_checks_key_and_owner_then_delete_unbinds_the_domain() {
    use std::os::unix::fs::PermissionsExt;
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: &str, body: Option<Value>| {
        let (router, cookie, csrf, path) = (&router, &cookie, &csrf, path.to_owned());
        async move {
            let (st, body) = authed_request(
                router,
                EntryPoint::Xpanel,
                method,
                &path,
                cookie,
                Some(csrf),
                body,
            )
            .await;
            (st, data(body))
        }
    };
    let revision = || fix.base_state.store.authority().unwrap().revision;
    let alice_domain = || {
        let alice = fix.base_state.store.get_account("alice").unwrap().unwrap();
        fix.base_state
            .store
            .list_domains(Some(&alice.id))
            .unwrap()
            .into_iter()
            .find(|d| d.name == "alice.example.test")
            .expect("alice's primary domain")
    };

    // A stored self-signed certificate and its key, made by the account's SSL storage.
    let (st, made) = call(
        Method::POST,
        "/api/accounts/alice/ssl/certificates",
        Some(json!({
            "keyType": "ecdsa-prime256v1",
            "names": ["alice.example.test", "www.alice.example.test"],
            "days": 30,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{made}");
    let stored_id = made["certificates"][0]["id"].as_str().unwrap().to_owned();
    let (_, shown) = call(
        Method::GET,
        &format!("/api/accounts/alice/ssl/certificates/{stored_id}"),
        None,
    )
    .await;
    let cert_pem = shown["pem"].as_str().unwrap().to_owned();
    let (_, other) = call(
        Method::POST,
        "/api/accounts/alice/ssl/keys",
        Some(json!({ "keyType": "ecdsa-prime256v1" })),
    )
    .await;
    let other_id = other["application"]["changed"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (_, other_key) = call(
        Method::GET,
        &format!("/api/accounts/alice/ssl/keys/{other_id}"),
        None,
    )
    .await;
    let other_pem = other_key["pem"].as_str().unwrap().to_owned();

    // A private key that does not match the certificate is refused and nothing is recorded.
    let (st, refused) = call(
        Method::POST,
        "/api/accounts/alice/certificates/install",
        Some(json!({
            "domain": "alice.example.test",
            "expectedRevision": revision(),
            "fullchainPem": cert_pem,
            "privateKeyPem": other_pem,
        })),
    )
    .await;
    assert!(!st.is_success(), "{refused}");
    assert_eq!(refused["reason"], "key_mismatch", "{refused}");
    assert!(!refused.to_string().contains("PRIVATE KEY"));
    assert!(
        fix.base_state
            .store
            .list_certificates(None)
            .unwrap()
            .is_empty()
    );

    // Another account's domain is not this account's to install on.
    let (st, foreign) = call(
        Method::POST,
        "/api/accounts/alice/certificates/install",
        Some(json!({
            "domain": "foreign.example.test",
            "expectedRevision": revision(),
            "storeCertificateId": stored_id,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{foreign}");
    let (st, foreign_account) = call(
        Method::POST,
        "/api/accounts/bob/certificates/install",
        Some(json!({
            "domain": "foreign.example.test",
            "expectedRevision": revision(),
            "storeCertificateId": stored_id,
        })),
    )
    .await;
    assert!(
        st == StatusCode::FORBIDDEN || st == StatusCode::NOT_FOUND,
        "{st} {foreign_account}"
    );

    // A certificate naming a domain of another account is refused as well.
    let (_, wide) = call(
        Method::POST,
        "/api/accounts/alice/ssl/certificates",
        Some(json!({
            "keyType": "ecdsa-prime256v1",
            "names": ["alice.example.test", "foreign.example.test"],
        })),
    )
    .await;
    let wide_id = wide["application"]["changed"][1]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (st, wide_refused) = call(
        Method::POST,
        "/api/accounts/alice/certificates/install",
        Some(json!({
            "domain": "alice.example.test",
            "expectedRevision": revision(),
            "storeCertificateId": wide_id,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{wide_refused}");
    assert_eq!(wide_refused["reason"], "name_owner");

    // A stale revision is refused before anything is written.
    let (st, stale) = call(
        Method::POST,
        "/api/accounts/alice/certificates/install",
        Some(json!({
            "domain": "alice.example.test",
            "expectedRevision": revision() + 1,
            "storeCertificateId": stored_id,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{stale}");

    // The matching pair is installed: files, record and domain binding, then applied.
    let (st, installed) = call(
        Method::POST,
        "/api/accounts/alice/certificates/install",
        Some(json!({
            "domain": "alice.example.test",
            "expectedRevision": revision(),
            "storeCertificateId": stored_id,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{installed}");
    assert_eq!(installed["reconcile"]["status"], "applied");
    assert_eq!(installed["application"]["servedTlsVerified"], false);
    assert_eq!(installed["certificate"]["source"], "upload");
    assert_eq!(
        installed["certificate"]["assignedDomains"],
        json!(["alice.example.test"])
    );
    assert_eq!(
        installed["certificate"]["names"],
        json!(["alice.example.test", "www.alice.example.test"])
    );
    let cert_id = installed["certificate"]["id"].as_str().unwrap().to_owned();
    let record = saved_json(&fix, &paths::certificate(Scope::Account("alice"), &cert_id));
    assert_eq!(record["source"], "upload", "{record}");
    assert_eq!(record["autoRenew"], false);
    assert_eq!(
        record["keyPath"],
        format!("/etc/xpanel/ssl/{cert_id}/privkey.pem")
    );
    assert!(record["fingerprintSha256"].as_str().unwrap().len() == 64);
    assert_eq!(
        alice_domain().certificate_id.as_deref(),
        Some(cert_id.as_str())
    );
    let key_file = fix._sandbox.root.join(format!("ssl/{cert_id}/privkey.pem"));
    assert_eq!(
        fs::metadata(&key_file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let chain = fs::read_to_string(
        fix._sandbox
            .root
            .join(format!("ssl/{cert_id}/fullchain.pem")),
    )
    .unwrap();
    assert_eq!(chain.trim(), cert_pem.trim());
    let (_, listed) = call(Method::GET, "/api/accounts/alice/certificates", None).await;
    assert_eq!(listed["capabilities"]["install"], true);
    assert!(!listed.to_string().contains("PRIVATE KEY"));

    // Root cannot remove it through another account; the owner removes it and the domain is unbound.
    let xwhm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, root_cookie, root_csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (st, cross) = authed_request(
        &xwhm,
        EntryPoint::Xwhm,
        Method::DELETE,
        &format!("/api/accounts/bob/certificates/{cert_id}"),
        &root_cookie.unwrap(),
        Some(&root_csrf.unwrap()),
        Some(json!({ "expectedRevision": revision() })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{cross}");
    let (st, removed) = call(
        Method::DELETE,
        &format!("/api/accounts/alice/certificates/{cert_id}"),
        Some(json!({ "expectedRevision": revision() })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{removed}");
    assert_eq!(removed["removedCertificateId"], cert_id.as_str());
    assert_eq!(removed["unboundDomains"], json!(["alice.example.test"]));
    assert_eq!(removed["application"]["revocationPerformed"], false);
    assert_eq!(
        saved_json(&fix, &paths::certificate(Scope::Account("alice"), &cert_id)),
        Value::Null
    );
    assert_eq!(alice_domain().certificate_id, None);
}

fn seed_server_settings(fix: &TestFixture) {
    let settings: xpanel_state::ServerSettings = serde_json::from_value(json!({
        "hostname": "panel.example.test",
        "nameservers": ["ns1.example.test", "ns2.example.test"],
        "adminEmail": "admin@example.test",
        "engine": "apache",
        "apacheMpm": "itk",
        "panelPort": 2087,
        "sshPort": 22,
        "nginx": { "workerProcesses": "auto", "workerConnections": 1024, "workerRlimitNofile": 65535, "multiAccept": true, "keepaliveTimeoutSec": 65 },
        "apache": { "startServers": 2, "minSpareServers": 2, "maxSpareServers": 5, "maxRequestWorkers": 150, "maxConnectionsPerChild": 1000, "serverLimit": 150 },
        "backendPort": 8080,
        "backendTlsPort": 8443,
    }))
    .unwrap();
    test_store(fix)
        .save_server_settings(&settings, None, &MutationOptions::default())
        .unwrap();
}

#[tokio::test]
async fn server_php_settings_are_saved_bound_and_applied() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xwhm,
                method,
                path,
                cookie,
                Some(csrf),
                body,
            )
            .await
        }
    };
    let server = || {
        test_store(&fix)
            .get_server_settings()
            .unwrap()
            .unwrap()
            .settings
    };

    let (st, manage) = call(Method::GET, "/api/server/php/manage", None).await;
    assert_eq!(st, StatusCode::OK, "{manage}");
    assert_eq!(manage["revision"], json!("host-php-rev"));
    assert_eq!(manage["defaultVersion"], json!("8.3"));
    assert_eq!(manage["domains"][0]["name"], json!("alice.example.test"));
    assert_eq!(manage["domains"][0]["inherited"], json!(true));
    let v83 = manage["versions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["version"] == json!("8.3"))
        .unwrap();
    assert_eq!(v83["domainCount"], json!(2));

    // Assignment is bound to the host observation and needs PHP-FPM for the version.
    let (st, stale) = call(
        Method::POST,
        "/api/server/php/assign",
        Some(json!({ "account": "alice", "version": "8.2", "expectedRevision": "old" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{stale}");
    let (st, cli_only) = call(
        Method::POST,
        "/api/server/php/assign",
        Some(json!({ "account": "alice", "version": "8.1", "expectedRevision": "host-php-rev" })),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{cli_only}");
    let (st, assigned) = call(
        Method::POST,
        "/api/server/php/assign",
        Some(json!({ "account": "alice", "version": "8.2", "expectedRevision": "host-php-rev" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{assigned}");
    assert_eq!(assigned["changed"], json!(["alice.example.test"]));
    let store = test_store(&fix);
    let alice = store.get_account("alice").unwrap().unwrap();
    assert_eq!(
        store.list_domains(Some(&alice.id)).unwrap()[0].php.version,
        "8.2"
    );
    let bob = store.get_account("bob").unwrap().unwrap();
    assert_eq!(
        store.list_domains(Some(&bob.id)).unwrap()[0].php.version,
        "8.3"
    );

    // Pool defaults, with a revision check.
    let (_, summary) = call(Method::GET, "/api/server/php/pool-defaults", None).await;
    let pool = json!({ "mode": "dynamic", "maxChildren": 8, "startServers": 2, "minSpareServers": 1, "maxSpareServers": 4, "maxRequests": 1000, "processIdleTimeoutSec": 20 });
    let mut put = pool.clone();
    put["expectedRevision"] = summary["poolDefaults"]["revision"].clone();
    let (st, saved) = call(
        Method::PUT,
        "/api/server/php/pool-defaults",
        Some(put.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(
        serde_json::to_value(server().php_pool_defaults).unwrap(),
        pool
    );
    let (st, _) = call(Method::PUT, "/api/server/php/pool-defaults", Some(put)).await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Server php.ini values: checked by the directive rules, blanks dropped.
    let (_, ini) = call(Method::GET, "/api/server/php/ini", None).await;
    assert_eq!(ini["version"], json!("8.3"));
    let (st, bad) = call(Method::POST, "/api/server/php/ini/apply", Some(json!({ "version": "8.3", "ini": { "open_basedir": "/" }, "expectedRevision": ini["revision"] }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}");
    let (st, applied) = call(Method::POST, "/api/server/php/ini/apply", Some(json!({ "version": "8.3", "ini": { "memory_limit": "256M", "display_errors": "" }, "expectedRevision": ini["revision"] }))).await;
    assert_eq!(st, StatusCode::OK, "{applied}");
    assert_eq!(
        server().php_ini.unwrap()["8.3"],
        BTreeMap::from([("memory_limit".to_owned(), "256M".to_owned())])
    );

    // Function exceptions: granted, then revoked, each bound to the list read.
    let (_, manage) = call(Method::GET, "/api/server/php/manage", None).await;
    let (st, granted) = call(Method::POST, "/api/server/php/exceptions", Some(json!({ "account": "alice", "functions": ["exec"], "reason": "image tool", "expectedRevision": manage["exceptionsRevision"] }))).await;
    assert_eq!(st, StatusCode::OK, "{granted}");
    assert_eq!(
        server().php_function_exceptions.unwrap()[0].functions,
        vec!["exec".to_owned()]
    );
    let (st, _) = call(Method::POST, "/api/server/php/exceptions", Some(json!({ "account": "alice", "functions": ["eval"], "reason": "x", "expectedRevision": granted["exceptionsRevision"] }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, revoked) = call(
        Method::DELETE,
        "/api/server/php/exceptions/alice",
        Some(json!({ "expectedRevision": granted["exceptionsRevision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{revoked}");
    assert!(server().php_function_exceptions.unwrap().is_empty());

    let log = agent_log(&fix);
    assert!(log.contains("GET /host/php/manage"), "{log}");
    assert_eq!(log.matches("POST /state/apply").count(), 5, "{log}");
}

#[tokio::test]
async fn server_php_settings_are_root_only_and_account_ini_is_the_owners() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for (method, path, body) in [
        (
            Method::POST,
            "/api/server/php/assign",
            json!({ "account": "alice", "version": "8.2", "expectedRevision": "host-php-rev" }),
        ),
        (Method::PUT, "/api/server/php/pool-defaults", json!({})),
        (Method::POST, "/api/server/php/ini/apply", json!({})),
        (Method::POST, "/api/server/php/exceptions", json!({})),
    ] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            method,
            path,
            &cookie,
            Some(&csrf),
            Some(body),
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st} {res}"
        );
    }
    assert!(!agent_log(&fix).contains("/state/apply"), "nothing applied");

    // The account owner edits the values of its own pool.
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let (st, view) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/account/php/ini",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["domainName"], json!("alice.example.test"));
    let (st, over) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/php/ini/apply",
        &cookie,
        Some(&csrf),
        Some(json!({ "domainId": view["domainId"], "ini": { "memory_limit": "4G" } })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "above the plan memory: {over}");
    let (st, applied) = authed_request(&router, EntryPoint::Xpanel, Method::POST, "/api/account/php/ini/apply", &cookie, Some(&csrf), Some(json!({ "domainId": view["domainId"], "ini": { "memory_limit": "256M", "max_execution_time": "60" } }))).await;
    assert_eq!(st, StatusCode::OK, "{applied}");
    let store = test_store(&fix);
    let alice = store.get_account("alice").unwrap().unwrap();
    let ini = &store.list_domains(Some(&alice.id)).unwrap()[0].php.ini;
    assert_eq!(ini.get("memory_limit").map(String::as_str), Some("256M"));
    assert_eq!(
        ini.get("max_execution_time").map(String::as_str),
        Some("60")
    );
    let bob = store.get_account("bob").unwrap().unwrap();
    let foreign = store.list_domains(Some(&bob.id)).unwrap()[0].id.clone();
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/php/ini/apply",
        &cookie,
        Some(&csrf),
        Some(json!({ "domainId": foreign, "ini": { "memory_limit": "128M" } })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{res}");
    assert!(
        store.list_domains(Some(&bob.id)).unwrap()[0]
            .php
            .ini
            .is_empty()
    );
}

#[tokio::test]
async fn backup_schedule_runs_and_restores_reach_the_agent_for_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let req = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };

    let (st, ws) = req(Method::GET, "/api/backups/workspace", None).await;
    assert_eq!(st, StatusCode::OK, "{ws}");
    assert_eq!(ws["application"]["schedulerVerified"], json!(true));
    let rev = ws["revision"].as_str().unwrap().to_owned();

    let schedule = |extra: Value| {
        let mut body = json!({
            "expectedRevision": rev,
            "enabled": true,
            "frequency": "daily",
            "retentionCount": 5,
            "includeDatabases": true,
            "includeMail": false,
            "selectedAccounts": ["alice"],
            "destinationIds": [],
        });
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        body
    };
    let (st, _) = req(
        Method::PUT,
        "/api/backups/workspace/schedule",
        Some(schedule(json!({ "expectedRevision": "stale" }))),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, _) = req(
        Method::PUT,
        "/api/backups/workspace/schedule",
        Some(schedule(json!({ "frequency": "fortnightly" }))),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, gated) = req(
        Method::PUT,
        "/api/backups/workspace/schedule",
        Some(schedule(json!({ "destinationIds": ["d1"] }))),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{gated}");
    assert!(gated.to_string().contains("unknown destination"), "{gated}");
    let (st, saved) = req(
        Method::PUT,
        "/api/backups/workspace/schedule",
        Some(schedule(json!({}))),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["schedule"]["selectedAccounts"], json!(["alice"]));
    let alice = test_store(&fix).get_account("alice").unwrap().unwrap();
    let file: Value = serde_json::from_str(
        &std::fs::read_to_string(fix._sandbox.root.join("server/backups/schedule.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(file["selectedAccountIds"], json!([alice.id]));
    assert_eq!(file["retentionCount"], json!(5));
    assert_eq!(file["includeMail"], json!(false));

    // The schedule page's cron, retention tiers, codec and content switches are stored as sent.
    let (st, bad) = req(
        Method::PUT,
        "/api/backups/workspace/schedule",
        Some(schedule(
            json!({ "expectedRevision": saved["revision"], "cron": "61 2 * * *" }),
        )),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}");
    let (st, saved) = req(
        Method::PUT,
        "/api/backups/workspace/schedule",
        Some(schedule(json!({
            "expectedRevision": saved["revision"], "cron": "0 3 * * 1", "retentionWeekly": 4,
            "retentionMonthly": 2, "compress": "zstd", "includeDns": false, "includeControl": true,
        }))),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["schedule"]["cron"], json!("0 3 * * 1"));
    assert_eq!(saved["schedule"]["compress"], json!("zstd"));
    let file: Value = serde_json::from_str(
        &std::fs::read_to_string(fix._sandbox.root.join("server/backups/schedule.json")).unwrap(),
    )
    .unwrap();
    for (k, v) in [
        ("cron", json!("0 3 * * 1")),
        ("retentionWeekly", json!(4)),
        ("retentionMonthly", json!(2)),
        ("compress", json!("zstd")),
        ("includeDns", json!(false)),
        ("includeControl", json!(true)),
    ] {
        assert_eq!(file[k], v, "{k}");
    }

    // Snapshots are the archives on disk, listed by the agent per visible account.
    let (st, snaps) = req(Method::GET, "/api/backups/snapshots", None).await;
    assert_eq!(st, StatusCode::OK, "{snaps}");
    assert_eq!(
        snaps["snapshots"][0]["file"],
        json!("xpanel-backup-alice-20261216T020000Z.tar.gz")
    );
    assert_eq!(
        snaps["snapshots"][0]["createdAt"],
        json!("2026-12-16T02:00:00Z")
    );
    assert!(agent_log(&fix).contains("GET /accounts/alice/backups HTTP"));

    let (st, runs) = req(Method::GET, "/api/backups/workspace/runs", None).await;
    assert_eq!(st, StatusCode::OK, "{runs}");
    assert_eq!(runs["revision"], json!("runs-rev"));
    assert_eq!(runs["runs"][0]["accounts"][0]["username"], json!("alice"));
    let (st, started) = req(
        Method::POST,
        "/api/backups/workspace/runs",
        Some(json!({ "expectedRevision": saved["revision"], "expectedRunsRevision": "runs-rev" })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{started}");
    assert_eq!(started["runId"], json!("r2"));
    assert!(
        agent_log(&fix).contains(r#"POST /host/backups/runs HTTP/1.1 {"usernames":["alice"]}"#),
        "{}",
        agent_log(&fix)
    );

    let (st, accounts) = req(Method::GET, "/api/backups/files", None).await;
    assert_eq!(st, StatusCode::OK, "{accounts}");
    assert!(
        accounts["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["username"] == json!("alice"))
    );
    let (st, archives) = req(Method::GET, "/api/backups/files/alice", None).await;
    assert_eq!(st, StatusCode::OK, "{archives}");
    assert_eq!(archives["archives"][0]["integrity"], json!("unverified"));
    let (st, _) = req(
        Method::POST,
        "/api/backups/components/alice/parts",
        Some(json!({ "file": "xpanel-backup-alice-20261216T020000Z.tar.gz", "expectedArchiveSha256": "x", "databases": ["alice_wp"], "zones": [] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(agent_log(&fix).contains("POST /accounts/alice/backups/components/parts"));

    // A reseller sees none of root's accounts and cannot touch the schedule or their archives.
    let (_, rcookie, rcsrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (rcookie, rcsrf) = (rcookie.unwrap(), rcsrf.unwrap());
    let (st, mine) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/backups/files",
        &rcookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(mine["accounts"], json!([]));
    let before = agent_log(&fix);
    for (method, path) in [
        (Method::PUT, "/api/backups/workspace/schedule"),
        (Method::POST, "/api/backups/workspace/runs"),
        (Method::POST, "/api/backups/files/alice/restore"),
        (Method::POST, "/api/backups/components/alice/parts"),
    ] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            method,
            path,
            &rcookie,
            Some(&rcsrf),
            Some(json!({})),
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st} {res}"
        );
    }
    assert_eq!(agent_log(&fix), before, "nothing reached the agent");

    // The account owner backs up its own account, and only its own.
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, ucookie, ucsrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (ucookie, ucsrf) = (ucookie.unwrap(), ucsrf.unwrap());
    let before = agent_log(&fix);
    let (st, own) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/backups/snapshots",
        &ucookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{own}");
    assert!(
        own["snapshots"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["username"] == json!("alice"))
    );
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/backups/snapshots",
        &ucookie,
        Some(&ucsrf),
        Some(json!({ "account": "bob" })),
    )
    .await;
    assert!(
        matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{st}"
    );
    let (st, made) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/backups/snapshots",
        &ucookie,
        Some(&ucsrf),
        Some(json!({ "includeMail": false })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{made}");
    let log = agent_log(&fix);
    assert!(
        log.contains(
            r#"POST /accounts/alice/backups HTTP/1.1 {"excludeDatabases":false,"excludeMail":true}"#
        ),
        "{log}"
    );
    assert!(!log[before.len()..].contains("/accounts/bob/"), "{log}");
}

#[tokio::test]
async fn software_pull_and_addon_control_are_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let pull = json!({ "account": "alice", "path": "/home/alice/site", "expectedHead": "abc", "expectedRevision": "r" });
    let control = json!({ "serviceId": "memcached", "action": "restart", "expectedRevision": "r" });
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for (path, body) in [
        ("/api/server/software/deployments/pull", pull.clone()),
        (
            "/api/server/software/addon-services/action",
            control.clone(),
        ),
    ] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            Method::POST,
            path,
            &cookie,
            Some(&csrf),
            Some(body),
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st} {res}"
        );
    }
    assert!(
        !agent_log(&fix).contains("/host/software/"),
        "nothing reached the agent"
    );
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for (path, body) in [
        ("/api/server/software/deployments/pull", pull),
        ("/api/server/software/addon-services/action", control),
    ] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            Method::POST,
            path,
            &cookie,
            Some(&csrf),
            Some(body),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{path}: {res}");
    }
    let log = agent_log(&fix);
    assert!(
        log.contains(r#"POST /host/software/deployments/pull HTTP/1.1 {"account":"alice""#),
        "{log}"
    );
    assert!(
        log.contains(r#"POST /host/software/addon-services/action HTTP/1.1 {"#),
        "{log}"
    );
}

#[tokio::test]
async fn package_and_php_version_changes_reach_the_agent_for_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let rev = "a".repeat(64);
    let php = json!({ "operation": "install-version", "version": "8.4", "expectedRevision": rev });
    let pkg = json!({ "action": "install", "componentIds": ["git"], "expectedRevision": rev });
    let (_, rcookie, rcsrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (rcookie, rcsrf) = (rcookie.unwrap(), rcsrf.unwrap());
    let before = agent_log(&fix);
    for (path, body) in [
        ("/api/server/php/manage/apply", php.clone()),
        ("/api/server/software-center/apply", pkg.clone()),
        ("/api/server/software/distro-packages/apply", pkg.clone()),
        (
            "/api/server/databases/upgrade/apply",
            json!({ "expectedRevision": rev }),
        ),
    ] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            Method::POST,
            path,
            &rcookie,
            Some(&rcsrf),
            Some(body),
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st} {res}"
        );
    }
    assert_eq!(agent_log(&fix), before, "nothing reached the agent");

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/software-center?page=runtime",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    for (path, body) in [
        ("/api/server/php/manage/apply", php),
        ("/api/server/software-center/apply", pkg.clone()),
        ("/api/server/software/distro-packages/apply", pkg),
    ] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            Method::POST,
            path,
            &cookie,
            Some(&csrf),
            Some(body),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{path}: {res}");
    }
    let log = agent_log(&fix);
    assert!(
        log.contains("GET /host/software-center?page=runtime HTTP"),
        "{log}"
    );
    assert!(
        log.contains(r#"POST /host/php/manage/apply HTTP/1.1 {"expectedRevision":"#),
        "{log}"
    );
    assert!(log.contains(r#""operation":"install-version""#), "{log}");
    assert!(
        log.contains("POST /host/software-center/apply HTTP"),
        "{log}"
    );
    assert!(
        log.contains("POST /host/software/distro-packages/apply HTTP"),
        "{log}"
    );
}

#[tokio::test]
async fn host_jobs_read_back_with_their_steps_for_root_only() {
    use xpanel_db::repos::jobs::{EnqueueDurableJobInput, enqueue_durable_job, update_job_detail};
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let db = fix.base_state.db.as_ref().unwrap().clone();
    let job = enqueue_durable_job(
        &db,
        &EnqueueDurableJobInput {
            id: None,
            kind: "packages.install".into(),
            account_id: None,
            actor: "root".into(),
            summary: Some("Install git".into()),
            detail: BTreeMap::new(),
            log_path: None,
            idempotency_key: None,
            request_fingerprint: None,
            target_revision: None,
            max_attempts: Some(1),
        },
    )
    .unwrap()
    .job;
    let detail: BTreeMap<String, Value> = [
        ("runner".to_owned(), json!("host-jobs")),
        ("steps".to_owned(), json!([{ "id": "install-packages", "title": "Install the packages", "state": "running", "exitCode": null }])),
        ("logBytes".to_owned(), json!(5)),
        ("log".to_owned(), json!("$ apt")),
    ]
    .into_iter()
    .collect();
    update_job_detail(&db, &job.id, &detail).unwrap();
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, _, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let cookie = cookie.unwrap();
    let path = format!("/api/jobs/{}", job.id);
    let (st, got) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        &path,
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{got}");
    assert_eq!(got["job"]["steps"][0]["id"], json!("install-packages"));
    assert_eq!(got["job"]["logBytes"], json!(5));
    assert_eq!(got["job"]["cancelRequested"], json!(false));
    assert!(got["job"]["detail"].get("log").is_none(), "{got}");
    let (st, list) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/jobs?kindPrefix=packages.",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{list}");
    assert_eq!(list["jobs"][0]["steps"][0]["state"], json!("running"));
    let (_, rcookie, _, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        &path,
        &rcookie.unwrap(),
        None,
        None,
    )
    .await;
    assert!(
        matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{st}"
    );
}

#[tokio::test]
async fn mailing_lists_reach_the_routing_files_and_stay_within_the_account() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_mailbox(&fix, "alice", "info@alice.example.test");
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: String, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            let path: &'static str = Box::leak(path.into_boxed_str());
            let (st, body) = authed_request(
                router,
                EntryPoint::Xpanel,
                method,
                path,
                cookie,
                Some(csrf),
                body,
            )
            .await;
            (st, data(body))
        }
    };
    let lists = || saved_mail(&fix, "mailingLists");
    let list_path = "/api/mail/mailing-lists".to_owned();

    let (st, created) = call(
        Method::POST,
        list_path.clone(),
        Some(json!({ "name": "team", "domain": "Alice.example.test",
            "members": ["a@remote.test", "B@Remote.test"], "moderation": "open" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    let saved = lists();
    assert_eq!(saved[0]["address"], "team@alice.example.test");
    assert_eq!(
        saved[0]["members"],
        json!(["a@remote.test", "b@remote.test"])
    );
    assert_eq!(saved[0]["moderation"], "open");
    assert!(
        agent_log(&fix).contains("POST /state/apply "),
        "the list is applied on the host"
    );
    let alice_id = saved[0]["id"].as_str().unwrap().to_owned();

    for (body, status) in [
        (
            json!({ "address": "x@foreign.example.test", "members": ["a@remote.test"] }),
            StatusCode::NOT_FOUND,
        ),
        (
            json!({ "address": "team@alice.example.test", "members": [] }),
            StatusCode::CONFLICT,
        ),
        (
            json!({ "address": "info@alice.example.test", "members": ["a@remote.test"] }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "address": "loop@alice.example.test", "members": ["loop@alice.example.test"] }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "address": "x@alice.example.test", "memberAuthorities": {} }),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (st, refused) = call(Method::POST, list_path.clone(), Some(body)).await;
        assert_eq!(st, status, "{refused}");
    }
    assert_eq!(lists().as_array().unwrap().len(), 1);

    // a list of another account is invisible and untouchable
    let bob = fix.base_state.store.get_account("bob").unwrap().unwrap();
    let mut both = lists();
    both.as_array_mut().unwrap().push(json!({
        "id": "5d0c8f43-8a8e-4f6b-9a37-3c9c8f9b7a10", "accountId": bob.id, "name": "staff",
        "domain": "foreign.example.test", "address": "staff@foreign.example.test",
        "members": ["z@remote.test"], "moderation": "open", "archiveEnabled": true,
        "selfSubscription": "closed", "createdAt": "2026-12-16T00:00:00.000Z",
    }));
    fix.base_state
        .store
        .update_mail_routing(&Default::default(), |r| {
            r.mailing_lists = both.as_array().cloned();
            Ok(())
        })
        .unwrap();
    let bob_list = "5d0c8f43-8a8e-4f6b-9a37-3c9c8f9b7a10";
    let (st, view) = call(Method::GET, list_path.clone(), None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["mailingLists"].as_array().unwrap().len(), 1, "{view}");
    for (method, path, body) in [
        (
            Method::GET,
            format!("{list_path}/{bob_list}/moderation"),
            None,
        ),
        (
            Method::PUT,
            format!("{list_path}/{bob_list}/moderation"),
            Some(json!({ "moderation": "open", "expectedRevision": "0" })),
        ),
        (
            Method::PUT,
            format!("{list_path}/{bob_list}/password"),
            Some(json!({ "password": "list-secret-42" })),
        ),
        (Method::DELETE, format!("{list_path}/{bob_list}"), None),
    ] {
        let (st, refused) = call(method, path, body).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{refused}");
    }
    assert_eq!(lists().as_array().unwrap().len(), 2);

    let moderation = format!("{list_path}/{alice_id}/moderation");
    let (st, before) = call(Method::GET, moderation.clone(), None).await;
    assert_eq!(st, StatusCode::OK, "{before}");
    assert_eq!(before["gated"], false);
    let (st, _) = call(
        Method::PUT,
        moderation.clone(),
        Some(json!({ "moderation": "moderated", "expectedRevision": "0".repeat(64) })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, after) = call(
        Method::PUT,
        moderation.clone(),
        Some(json!({
            "moderation": "moderated", "expectedRevision": before["revision"],
            "policy": { "moderators": ["Mod@Remote.test"], "moderatedMembers": [],
                "maxMessageBytes": 2048, "blockAutomated": true },
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{after}");
    assert_eq!(after["gated"], true);
    assert_eq!(after["policy"]["maxMessageBytes"], 2048);
    let policy = &lists()[0]["policy"];
    assert_eq!(policy["moderators"], json!(["mod@remote.test"]));
    assert_eq!(policy["maxMessageKb"], 2);
    assert_eq!(lists()[0]["moderation"], "moderated");

    let (st, pw) = call(
        Method::PUT,
        format!("{list_path}/{alice_id}/password"),
        Some(json!({ "password": "list-secret-42" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{pw}");
    assert_eq!(pw["passwordSet"], true);
    let secrets = saved_json(&fix, "server/mail/mailing-list-passwords.json");
    let hash = secrets[alice_id.as_str()]["hash"].as_str().unwrap();
    assert!(hash.starts_with("$argon2id$"));
    assert!(!secrets.to_string().contains("list-secret-42"));

    let (st, _) = call(Method::DELETE, format!("{list_path}/{alice_id}"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(lists()[0]["id"], bob_list);
    assert_eq!(lists().as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn spam_policies_and_mailbox_forwarders_reach_the_routing_files() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_mailbox(&fix, "alice", "inbox@alice.example.test");
    let policies = || saved_mail(&fix, "spamPolicies");

    // the account's Spam Filters settings, within the caller's account
    let panel = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let bob = fix.base_state.store.get_account("bob").unwrap().unwrap();
    let foreign: &'static str =
        Box::leak(format!("/api/mail/spam-settings?accountId={}", bob.id).into_boxed_str());
    for (method, body) in [
        (Method::GET, None),
        (Method::PUT, Some(json!({ "spamBoxEnabled": false }))),
    ] {
        let (st, refused) = authed_request(
            &panel,
            EntryPoint::Xpanel,
            method,
            foreign,
            &cookie,
            Some(&csrf),
            body,
        )
        .await;
        assert!(
            matches!(st, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN),
            "{st} {refused}"
        );
    }
    assert_eq!(policies(), json!([]));
    let (st, put) = authed_request(
        &panel,
        EntryPoint::Xpanel,
        Method::PUT,
        "/api/mail/spam-settings",
        &cookie,
        Some(&csrf),
        Some(json!({ "autoDeleteSpam": true, "autoDeleteScore": 9, "blocklist": ["Bad@X.test"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{put}");
    assert_eq!(data(put)["settings"]["blocklist"], json!(["bad@x.test"]));
    assert_eq!(policies()[0]["scope"], "account");
    assert_eq!(policies()[0]["autoDeleteScore"], 9.0);
    let (st, bad) = authed_request(
        &panel,
        EntryPoint::Xpanel,
        Method::PUT,
        "/api/mail/spam-settings",
        &cookie,
        Some(&csrf),
        Some(json!({ "rejectScore": 500 })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}");

    // the mailbox's own preferences and forwarder, from its webmail login
    let mail = build_router(fix.base_state.with_entry_point(EntryPoint::Xmail));
    let (st, cookie, csrf, _) = login_portal(
        &mail,
        EntryPoint::Xmail,
        "inbox@alice.example.test",
        TEST_PASSWORD,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: &'static str, body: Option<Value>| {
        let (mail, cookie, csrf) = (&mail, &cookie, &csrf);
        async move {
            let (st, body) = authed_request(
                mail,
                EntryPoint::Xmail,
                method,
                path,
                cookie,
                Some(csrf),
                body,
            )
            .await;
            (st, data(body))
        }
    };
    let (st, view) = call(Method::GET, "/api/webmail/spam-preferences", None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["inherited"]["autoDeleteFloor"], 9);
    let prefs = json!({
        "inherit": false, "enabled": true, "addHeaderScore": 5, "spamBoxEnabled": true,
        "autoDeleteScore": 4, "allowlist": [], "blocklist": ["Spam@Y.test"],
    });
    let mut below = prefs.clone();
    below["expectedRevision"] = view["revision"].clone();
    let (st, _) = call(Method::PUT, "/api/webmail/spam-preferences", Some(below)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "below the account floor");
    let mut put = prefs.clone();
    put["autoDeleteScore"] = json!(20);
    put["expectedRevision"] = view["revision"].clone();
    let (st, saved) = call(Method::PUT, "/api/webmail/spam-preferences", Some(put)).await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["effective"]["source"], "mailbox");
    let rec = &policies()[1];
    assert_eq!(rec["mailbox"], "inbox@alice.example.test");
    assert_eq!(rec["blocklist"], json!(["spam@y.test"]));
    let alice = fix.base_state.store.get_account("alice").unwrap().unwrap();
    assert_eq!(rec["ownerAuthority"]["accountId"], alice.id);
    assert!(agent_log(&fix).contains("POST /state/apply "));

    let (st, fwd) = call(Method::GET, "/api/webmail/forwarders", None).await;
    assert_eq!(st, StatusCode::OK, "{fwd}");
    assert_eq!(fwd["forwarding"], Value::Null);
    let (st, _) = call(
        Method::PUT,
        "/api/webmail/forwarders",
        Some(json!({ "destinations": ["x@remote.test"], "keepCopy": false, "expectedRevision": fwd["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, fwd) = call(
        Method::PUT,
        "/api/webmail/forwarders",
        Some(json!({ "destinations": ["X@Remote.test"], "keepCopy": true, "expectedRevision": fwd["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{fwd}");
    let saved = saved_mail(&fix, "forwarders");
    assert_eq!(saved[0]["sourceAddress"], "inbox@alice.example.test");
    assert_eq!(saved[0]["destinations"], json!(["x@remote.test"]));
    let (st, cleared) = call(
        Method::PUT,
        "/api/webmail/forwarders",
        Some(json!({ "destinations": [], "keepCopy": true, "expectedRevision": fwd["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{cleared}");
    assert_eq!(saved_mail(&fix, "forwarders"), json!([]));
}

#[tokio::test]
async fn calendar_changes_reach_the_host_only_for_the_signed_in_mailbox() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_mailbox(&fix, "alice", "inbox@alice.example.test");
    seed_mailbox(&fix, "bob", "info@foreign.example.test");
    let alice = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xmail));
    let (st, cookie, csrf, _) = login_portal(
        &router,
        EntryPoint::Xmail,
        "inbox@alice.example.test",
        TEST_PASSWORD,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            let (st, body) = authed_request(
                router,
                EntryPoint::Xmail,
                method,
                path,
                cookie,
                Some(csrf),
                body,
            )
            .await;
            (st, data(body))
        }
    };

    let (st, _) = call(Method::GET, "/api/webmail/calendars", None).await;
    assert_eq!(st, StatusCode::OK);
    // a body naming another mailbox stays inside the body: the host op names the caller's own
    let create = json!({ "name": "Work", "color": "#112233", "timezone": "UTC",
        "mailbox": "info@foreign.example.test", "accountId": "other" });
    let (st, _) = call(Method::POST, "/api/webmail/calendars", Some(create.clone())).await;
    assert_eq!(st, StatusCode::CREATED);
    let ics = json!({ "ics": "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n" });
    let (st, _) = call(
        Method::POST,
        "/api/webmail/calendars/calendar/import",
        Some(ics.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let log = agent_log(&fix);
    assert!(
        log.contains("POST /mail/op/webmail.calendars.list "),
        "{log}"
    );
    assert!(
        log.contains("POST /mail/op/webmail.calendars.create "),
        "{log}"
    );
    assert!(
        log.contains("POST /mail/op/webmail.calendars.import ")
            && log.contains(r#""id":"calendar""#),
        "{log}"
    );
    for line in log
        .lines()
        .filter(|l| l.contains("/mail/op/webmail.calendars."))
    {
        let body: Value = serde_json::from_str(line.split_once(" HTTP/1.1 ").unwrap().1).unwrap();
        assert_eq!(body["mailbox"], "inbox@alice.example.test", "{line}");
        assert_eq!(body["accountId"], alice.id.as_str(), "{line}");
    }
    let calls = log.matches("/mail/op/webmail.calendars.").count();

    // a path escape and a caller without a session are refused before the host
    let (st, _) = call(
        Method::POST,
        "/api/webmail/calendars/..%2Fx/import",
        Some(ics.clone()),
    )
    .await;
    assert!(st.is_client_error(), "{st}");
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xmail,
        Method::POST,
        "/api/webmail/calendars",
        "",
        Some(&csrf),
        Some(create),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    // the panel entry point does not serve mailbox calendars
    let panel = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (st, _) = authed_request(
        &panel,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/webmail/calendars",
        &cookie,
        Some(&csrf),
        None,
    )
    .await;
    assert!(st.is_client_error(), "{st}");
    assert_eq!(
        agent_log(&fix)
            .matches("/mail/op/webmail.calendars.")
            .count(),
        calls
    );

    // a plus addressing change reaches the host's Sieve policy through an apply
    let (st, saved) = call(
        Method::PUT,
        "/api/webmail/mailbox-settings",
        Some(json!({ "plusFolders": "create" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    let log = agent_log(&fix);
    let update = log
        .find("POST /mail/op/webmail.mailbox_settings.update ")
        .unwrap();
    assert!(log[update..].contains("POST /state/apply "), "{log}");
}

#[tokio::test]
async fn mailbox_maintenance_reaches_the_host_only_for_root() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xwhm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let job = json!({ "operation": "resync", "mailboxes": ["info@alice.example.test"] });
    let (st, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    assert_eq!(st, StatusCode::OK);
    let (st, _) = authed_request(
        &xwhm,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/mail-maintenance/jobs",
        &cookie.unwrap(),
        csrf.as_deref(),
        Some(job.clone()),
    )
    .await;
    assert!(
        matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{st}"
    );
    assert!(!agent_log(&fix).contains("/host/mail/maintenance"));

    let (st, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    assert_eq!(st, StatusCode::OK);
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let (st, _) = authed_request(
        &xwhm,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/mail-maintenance/jobs",
        &cookie,
        Some(&csrf),
        Some(job),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = authed_request(
        &xwhm,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/mail-maintenance?mailbox=info%40alice.example.test",
        &cookie,
        Some(&csrf),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let log = agent_log(&fix);
    assert!(
        log.contains(r#"POST /host/mail/maintenance/jobs HTTP/1.1 {"mailboxes":["info@alice.example.test"],"operation":"resync"}"#),
        "{log}"
    );
    assert!(
        log.contains("GET /host/mail/maintenance?mailbox=info%40alice.example.test "),
        "{log}"
    );
}

#[tokio::test]
async fn quarantine_reaches_the_host_only_for_the_callers_own_mailboxes() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_mailbox(&fix, "alice", "inbox@alice.example.test");
    seed_mailbox(&fix, "bob", "info@foreign.example.test");
    let alice = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let bob = fix.base_state.store.get_account("bob").unwrap().unwrap();
    let panel = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: String, body: Option<Value>| {
        let (panel, cookie, csrf) = (&panel, &cookie, &csrf);
        async move {
            let path: &'static str = Box::leak(path.into_boxed_str());
            let (st, body) = authed_request(
                panel,
                EntryPoint::Xpanel,
                method,
                path,
                cookie,
                Some(csrf),
                body,
            )
            .await;
            (st, data(body))
        }
    };

    let (st, page) = call(
        Method::GET,
        "/api/mail/quarantine?beforeUid=40".into(),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{page}");
    assert_eq!(page["context"]["mailbox"], "inbox@alice.example.test");
    assert_eq!(
        page["context"]["mailboxes"],
        json!(["inbox@alice.example.test"])
    );
    let log = agent_log(&fix);
    assert!(
        log.contains(&format!(
            r#"POST /host/mail/quarantine/list HTTP/1.1 {{"accountId":"{}","beforeUid":40,"mailbox":"inbox@alice.example.test"}}"#,
            alice.id
        )),
        "{log}"
    );

    // another account, another account's mailbox and unknown selectors are refused before the host
    for path in [
        format!("/api/mail/quarantine?accountId={}", bob.id),
        "/api/mail/quarantine?mailbox=info%40foreign.example.test".into(),
        "/api/mail/quarantine?folder=INBOX".into(),
        "/api/mail/quarantine?beforeUid=0".into(),
    ] {
        let (st, refused) = call(Method::GET, path.clone(), None).await;
        assert!(
            matches!(
                st,
                StatusCode::NOT_FOUND | StatusCode::FORBIDDEN | StatusCode::BAD_REQUEST
            ),
            "{path} {st} {refused}"
        );
    }
    let locator = json!({ "mailboxGuid": "0123456789abcdef0123456789abcdef", "uidValidity": 7,
        "uid": 5, "messageGuid": "fedcba9876543210fedcba9876543210" });
    let revision = "a".repeat(64);
    for body in [
        json!({ "mailbox": "info@foreign.example.test", "locator": locator, "expectedRevision": revision }),
        json!({ "mailbox": "inbox@alice.example.test", "locator": locator, "expectedRevision": "stale" }),
        json!({ "mailbox": "inbox@alice.example.test", "locator": locator, "expectedRevision": revision, "all": true }),
        json!({ "locator": locator, "expectedRevision": revision }),
    ] {
        let (st, refused) = call(
            Method::POST,
            "/api/mail/quarantine/release".into(),
            Some(body.clone()),
        )
        .await;
        assert!(
            matches!(st, StatusCode::NOT_FOUND | StatusCode::BAD_REQUEST),
            "{body} {st} {refused}"
        );
    }
    assert_eq!(agent_log(&fix).matches("/host/mail/quarantine/").count(), 1);

    let (st, released) = call(
        Method::POST,
        "/api/mail/quarantine/release".into(),
        Some(json!({ "mailbox": "Inbox@Alice.example.test", "locator": locator, "expectedRevision": revision })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{released}");
    assert_eq!(released["context"]["accountId"], alice.id);
    let (st, _) = call(
        Method::POST,
        "/api/mail/quarantine/expire".into(),
        Some(json!({ "mailbox": "inbox@alice.example.test", "expectedRevision": revision })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let log = agent_log(&fix);
    assert!(log.contains(&format!(
        r#"POST /host/mail/quarantine/release HTTP/1.1 {{"accountId":"{}","expectedRevision":"{revision}","locator":{locator},"mailbox":"inbox@alice.example.test"}}"#,
        alice.id
    )), "{log}");
    assert!(log.contains("POST /host/mail/quarantine/expire "), "{log}");
}

#[tokio::test]
async fn webmail_list_subscription_and_admin_change_the_routed_list() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_mailbox(&fix, "alice", "inbox@alice.example.test");
    let lists = || saved_mail(&fix, "mailingLists");
    let panel = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let (st, created) = authed_request(
        &panel,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/mail/mailing-lists",
        &cookie,
        Some(&csrf),
        Some(json!({ "name": "news", "domain": "alice.example.test",
            "members": ["a@remote.test"], "selfSubscription": "open" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    let id = lists()[0]["id"].as_str().unwrap().to_owned();
    let pw_path: &'static str =
        Box::leak(format!("/api/mail/mailing-lists/{id}/password").into_boxed_str());
    let (st, set) = authed_request(
        &panel,
        EntryPoint::Xpanel,
        Method::PUT,
        pw_path,
        &cookie,
        Some(&csrf),
        Some(json!({ "password": "list-admin-secret-1" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{set}");

    let mail = build_router(fix.base_state.with_entry_point(EntryPoint::Xmail));
    let (st, cookie, csrf, _) = login_portal(
        &mail,
        EntryPoint::Xmail,
        "inbox@alice.example.test",
        TEST_PASSWORD,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: String, body: Option<Value>| {
        let (mail, cookie, csrf) = (&mail, &cookie, &csrf);
        async move {
            let path: &'static str = Box::leak(path.into_boxed_str());
            let (st, body) = authed_request(
                mail,
                EntryPoint::Xmail,
                method,
                path,
                cookie,
                Some(csrf),
                body,
            )
            .await;
            (st, data(body))
        }
    };
    let (st, view) = call(Method::GET, "/api/webmail/mailing-lists".into(), None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    let row = &view["lists"][0];
    assert_eq!(row["membership"], "not_subscribed");
    assert_eq!(row["canSubscribe"], true);
    let sub = format!("/api/webmail/mailing-lists/{id}/subscription");
    let (st, _) = call(
        Method::PUT,
        sub.clone(),
        Some(json!({ "subscribed": true, "expectedRevision": "0".repeat(64) })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, joined) = call(
        Method::PUT,
        sub.clone(),
        Some(json!({ "subscribed": true, "expectedRevision": row["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{joined}");
    assert_eq!(joined["lists"][0]["membership"], "subscribed");
    assert_eq!(
        lists()[0]["members"],
        json!(["a@remote.test", "inbox@alice.example.test"])
    );
    let su = fix
        .base_state
        .store
        .get_service_user_by_login("inbox@alice.example.test")
        .unwrap()
        .unwrap();
    assert_eq!(
        lists()[0]["memberAuthorities"]["inbox@alice.example.test"]["serviceUserId"],
        su.id
    );

    // list administration needs the list password; a wrong one counts toward the lock
    let admin = |password: &str, op: &str, member: Value| json!({ "list": "news@alice.example.test", "password": password, "op": op, "member": member });
    let (st, wrong) = call(
        Method::POST,
        "/api/webmail/mailing-lists/admin".into(),
        Some(admin("not-the-password", "read", Value::Null)),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{wrong}");
    let secrets = saved_json(&fix, "server/mail/mailing-list-passwords.json");
    assert_eq!(secrets[&id]["failures"], 1);
    let (st, refused) = call(
        Method::POST,
        "/api/webmail/mailing-lists/admin".into(),
        Some(json!({ "list": "staff@foreign.example.test", "password": "x", "op": "read", "member": null })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{refused}");
    let (st, read) = call(
        Method::POST,
        "/api/webmail/mailing-lists/admin".into(),
        Some(admin("list-admin-secret-1", "read", Value::Null)),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{read}");
    assert_eq!(read["members"].as_array().unwrap().len(), 2);
    let secrets = saved_json(&fix, "server/mail/mailing-list-passwords.json");
    assert_eq!(secrets[&id]["failures"], 0);
    let (st, removed) = call(
        Method::POST,
        "/api/webmail/mailing-lists/admin".into(),
        Some(admin(
            "list-admin-secret-1",
            "remove",
            json!("inbox@alice.example.test"),
        )),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{removed}");
    assert_eq!(lists()[0]["members"], json!(["a@remote.test"]));
    assert_eq!(lists()[0]["memberAuthorities"], json!({}));
    assert!(agent_log(&fix).matches("POST /state/apply ").count() >= 3);
}

fn state_applies(fix: &TestFixture) -> usize {
    agent_log(fix)
        .lines()
        .filter(|l| l.starts_with("POST /state/apply "))
        .count()
}

#[tokio::test]
async fn firewall_changes_are_validated_applied_and_reverted_unless_confirmed() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            let (st, b) = authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await;
            (st, data(b))
        }
    };

    let (st, view) = call(Method::GET, "/api/firewall", None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["pending"], Value::Null);
    assert_eq!(view["confirmWindowSeconds"], json!(120));
    let rev0 = view["revision"].as_str().unwrap().to_owned();

    // A bad CIDR and a comment that would break out of the nft string are refused, nothing saved.
    for bad in [
        json!({ "kind": "ip", "action": "deny", "protocol": null, "port": null, "source": "10.0.0.1/8", "forwardTo": null, "list": null, "comment": "", "enabled": true }),
        json!({ "kind": "port", "action": "allow", "protocol": "tcp", "port": "22", "source": null, "forwardTo": null, "list": null, "comment": "x\" accept", "enabled": true }),
    ] {
        let (st, body) = call(Method::POST, "/api/firewall/rules", Some(bad)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    }
    assert_eq!(
        saved_json(&fix, &paths::server_record(ServerRecord::Firewall)),
        Value::Null
    );
    assert_eq!(state_applies(&fix), 0);

    let rule = json!({ "kind": "ip", "action": "deny", "protocol": null, "port": null,
        "source": "198.51.100.0/24", "forwardTo": null, "list": null, "comment": "abuse",
        "enabled": true, "expectedRevision": rev0 });
    let (st, created) = call(Method::POST, "/api/firewall/rules", Some(rule.clone())).await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    assert_eq!(created["rule"]["action"], json!("deny"));
    assert_eq!(created["rule"]["source"], json!("198.51.100.0/24"));
    let pending_id = created["confirmation"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created["pending"]["id"], json!(pending_id));
    let saved = saved_json(&fix, &paths::server_record(ServerRecord::Firewall));
    assert_eq!(saved["rules"][0]["source"], json!("198.51.100.0/24"));
    assert_eq!(saved["enabled"], json!(false));
    assert_eq!(state_applies(&fix), 1, "the change reaches the host");

    // A stale revision is a conflict.
    let (st, body) = call(Method::POST, "/api/firewall/rules", Some(rule)).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");

    let (st, body) = call(
        Method::POST,
        "/api/firewall/confirm",
        Some(json!({ "id": "nope" })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{body}");
    let (st, confirmed) = call(
        Method::POST,
        "/api/firewall/confirm",
        Some(json!({ "id": pending_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{confirmed}");
    assert_eq!(confirmed["confirmed"], json!(true));
    assert_eq!(confirmed["pending"], Value::Null);

    // Switch the firewall on, leave it unconfirmed and let the window pass: it reverts.
    let rev1 = confirmed["revision"].as_str().unwrap().to_owned();
    let (st, on) = call(
        Method::PUT,
        "/api/firewall/policy",
        Some(json!({ "enabled": true, "blockPing": true, "expectedRevision": rev1 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{on}");
    assert_eq!(
        saved_json(&fix, &paths::server_record(ServerRecord::Firewall))["enabled"],
        json!(true)
    );
    let pending_rel = "server/firewall/pending.json";
    let mut pending = saved_json(&fix, pending_rel);
    assert_eq!(pending["previous"]["enabled"], json!(false));
    pending["deadline"] = json!("2000-01-01T00:00:00Z");
    fs::write(fix._sandbox.root.join(pending_rel), pending.to_string()).unwrap();
    let before = state_applies(&fix);
    let (st, view) = call(Method::GET, "/api/firewall", None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(
        view["enabled"],
        json!(false),
        "an unconfirmed change reverts"
    );
    assert_eq!(view["revision"], json!(rev1));
    assert_eq!(view["pending"], Value::Null);
    assert_eq!(
        state_applies(&fix),
        before + 1,
        "the revert is applied on the host"
    );

    // Prefix list upload with an action adds its rule at the top; export and import round-trip.
    let (st, listed) = call(
        Method::PUT,
        "/api/firewall/prefix-lists/office",
        Some(json!({ "entries": ["203.0.113.0/24", "2001:db8::/32"], "action": "allow" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{listed}");
    assert_eq!(listed["rules"][0]["id"], json!("list-office"));
    assert_eq!(
        listed["prefixLists"][0]["entries"][1],
        json!("2001:db8::/32")
    );
    let (st, bad_list) = call(
        Method::PUT,
        "/api/firewall/prefix-lists/office",
        Some(json!({ "entries": ["203.0.113.1/24"] })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{bad_list}");
    let (st, bundle) = call(Method::GET, "/api/firewall/export", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bundle["format"], json!("xpanel.firewall"));
    let rev2 = listed["revision"].as_str().unwrap().to_owned();
    let (st, dry) = call(
        Method::POST,
        "/api/firewall/import",
        Some(json!({ "document": bundle.to_string(), "dryRun": true, "expectedRevision": rev2 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{dry}");
    assert_eq!(dry["valid"], json!(true));

    // Staged draft, then apply.
    let (st, staged) = call(
        Method::PUT,
        "/api/firewall/staged",
        Some(json!({ "rules": [], "expectedRevision": rev2 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{staged}");
    assert_eq!(staged["staged"]["stale"], json!(false));
    let (st, applied) = call(
        Method::POST,
        "/api/firewall/staged/apply",
        Some(json!({ "expectedRevision": rev2 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{applied}");
    assert_eq!(applied["rules"], json!([]));
    assert_eq!(applied["staged"], Value::Null);

    // Only root reaches the firewall.
    let (_, rc, rcsrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (rc, rcsrf) = (rc.unwrap(), rcsrf.unwrap());
    for (method, path, body) in [
        (Method::GET, "/api/firewall", None),
        (
            Method::PUT,
            "/api/firewall/policy",
            Some(json!({ "enabled": false, "blockPing": false })),
        ),
        (
            Method::POST,
            "/api/firewall/confirm",
            Some(json!({ "id": "x" })),
        ),
        (
            Method::PUT,
            "/api/firewall/staged",
            Some(json!({ "rules": [] })),
        ),
    ] {
        let (st, body) = authed_request(
            &router,
            EntryPoint::Xwhm,
            method,
            path,
            &rc,
            Some(&rcsrf),
            body,
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{path}: {body}");
    }
}

#[tokio::test]
async fn directory_privacy_reaches_the_account_helper_with_hashed_passwords_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());

    let (st, body) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/web-features/alice/directory-privacy?path=public_html/private",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let log = agent_log(&fix);
    assert!(
        log.contains(r#"POST /accounts/alice/directory-privacy HTTP/1.1 {"op":"read","path":"public_html/private"}"#),
        "{log}"
    );

    let save = json!({
        "path": "public_html/private",
        "expectedRevision": "a".repeat(64),
        "enabled": true,
        "authName": "Staff",
        "users": [{ "username": "carol", "password": "FolderSecret!77" }, { "username": "dave" }],
    });
    let (st, body) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::PUT,
        "/api/web-features/alice/directory-privacy",
        &cookie,
        Some(&csrf),
        Some(save.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let log = agent_log(&fix);
    let line = log
        .lines()
        .find(|l| l.contains(r#""op":"save""#))
        .expect("the save reaches the agent");
    assert!(
        !line.contains("FolderSecret"),
        "plaintext must not leave the API: {line}"
    );
    assert!(line.contains(r#"{"passwordHash":"$6$"#), "{line}");
    assert!(line.contains(r#""username":"carol"}"#), "{line}");
    assert!(
        line.contains(r#"{"passwordHash":null,"username":"dave"}"#),
        "{line}"
    );

    // Unknown fields and other accounts are refused before the agent.
    let mut extra = save.clone();
    extra["owner"] = json!("root");
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::PUT,
        "/api/web-features/alice/directory-privacy",
        &cookie,
        Some(&csrf),
        Some(extra),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let before = agent_log(&fix).lines().count();
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::PUT,
        "/api/web-features/bob/directory-privacy",
        &cookie,
        Some(&csrf),
        Some(save),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(agent_log(&fix).lines().count(), before);
}

#[tokio::test]
async fn ip_blocker_saves_canonical_blocks_and_applies_them() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let alice = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let get = || async {
        let (st, body) = authed_request(
            &router,
            EntryPoint::Xpanel,
            Method::GET,
            "/api/account/ip-blocker",
            &cookie,
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{body}");
        data(body)
    };
    let view = get().await;
    assert_eq!(view["entries"], json!([]));
    assert_eq!(view["limit"], json!(1000));

    let post = |payload: Value| {
        let router = router.clone();
        let (cookie, csrf) = (cookie.clone(), csrf.clone());
        async move {
            let (st, b) = authed_request(
                &router,
                EntryPoint::Xpanel,
                Method::POST,
                "/api/account/ip-blocker",
                &cookie,
                Some(&csrf),
                Some(payload),
            )
            .await;
            (st, data(b))
        }
    };
    let applies_before = agent_log(&fix).matches("POST /state/apply ").count();
    let (st, body) =
        post(json!({ "expectedRevision": view["revision"], "add": "203.0.113.1-203.0.113.6" }))
            .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(
        body["entries"],
        json!([
            { "entry": "203.0.113.1", "first": "203.0.113.1", "last": "203.0.113.1" },
            { "entry": "203.0.113.2/31", "first": "203.0.113.2", "last": "203.0.113.3" },
            { "entry": "203.0.113.4/31", "first": "203.0.113.4", "last": "203.0.113.5" },
            { "entry": "203.0.113.6", "first": "203.0.113.6", "last": "203.0.113.6" },
        ])
    );
    let saved: Value = serde_json::from_slice(
        &std::fs::read(
            fix.base_state
                .store
                .root()
                .join(xpanel_state::paths::account_setting(
                    &alice.username,
                    xpanel_state::paths::AccountSetting::WebExtras,
                )),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        saved["ipBlocker"],
        json!([
            "203.0.113.1",
            "203.0.113.2/31",
            "203.0.113.4/31",
            "203.0.113.6"
        ])
    );
    assert_eq!(
        agent_log(&fix).matches("POST /state/apply ").count(),
        applies_before + 1,
        "the blocks reach the sites through one apply"
    );

    // A stale revision, loopback and a duplicate are refused without a save.
    let (st, _) =
        post(json!({ "expectedRevision": view["revision"], "add": "198.51.100.1" })).await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, body) = post(json!({ "expectedRevision": "b".repeat(64), "add": "127.0.0.1" })).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    let rev = get().await["revision"].clone();
    let (st, _) = post(json!({ "expectedRevision": rev, "add": "203.0.113.6" })).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) =
        post(json!({ "expectedRevision": rev, "add": "203.0.113.9", "remove": "203.0.113.6" }))
            .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // The traffic monitor blocks one address into the same list.
    let (st, body) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/traffic-monitor/block-ip",
        &cookie,
        Some(&csrf),
        Some(json!({ "expectedRevision": rev, "ip": "2001:db8::7" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let rev = data(body)["revision"].clone();
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/traffic-monitor/block-ip",
        &cookie,
        Some(&csrf),
        Some(json!({ "expectedRevision": rev, "ip": "203.0.113.20-30" })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "ranges are IP Blocker input only"
    );

    let (st, body) = post(json!({ "expectedRevision": rev, "remove": "203.0.113.2/31" })).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["entries"].as_array().unwrap().len(), 4);

    // RBAC: the server administrator has no hosting account to block for.
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let before = agent_log(&fix).lines().count();
    let (st, body) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/account/ip-blocker",
        &rc.unwrap(),
        rx.as_deref(),
        Some(json!({ "expectedRevision": rev, "add": "192.0.2.1" })),
    )
    .await;
    assert!(st.is_client_error(), "{st} {body}");
    assert_eq!(agent_log(&fix).lines().count(), before);
}

#[tokio::test]
async fn firewall_rules_move_and_read_back_in_the_page_vocabulary() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            let (st, b) = authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await;
            (st, data(b))
        }
    };
    let rule = |id: &str, action: &str, port: &str| {
        json!({ "id": id, "kind": "port", "action": action, "protocol": "tcp", "port": port, "source": null,
            "forwardTo": null, "list": null, "comment": "", "enabled": true })
    };
    let (_, view) = call(Method::GET, "/api/firewall", None).await;
    let mut rev = view["revision"].clone();
    for r in [rule("web", "allow", "8000"), rule("drop", "deny", "9000")] {
        let mut r = r;
        r["expectedRevision"] = rev;
        let (st, v) = call(Method::POST, "/api/firewall/rules", Some(r)).await;
        assert_eq!(st, StatusCode::CREATED, "{v}");
        rev = v["revision"].clone();
    }
    let (st, v) = call(
        Method::POST,
        "/api/firewall/rules/drop/move",
        Some(json!({ "position": 0, "expectedRevision": rev })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let order: Vec<(&str, &str)> = v["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["id"].as_str().unwrap(), r["action"].as_str().unwrap()))
        .collect();
    assert_eq!(order, [("drop", "deny"), ("web", "allow")]);
    let saved: Value = serde_json::from_slice(
        &std::fs::read(
            fix.base_state
                .store
                .root()
                .join(paths::server_record(ServerRecord::Firewall)),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        saved["rules"][0]["action"],
        json!("drop"),
        "stored form is unchanged"
    );

    let (st, _) = call(
        Method::POST,
        "/api/firewall/rules/drop/move",
        Some(json!({ "position": 2, "expectedRevision": v["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "out-of-range position");

    // RBAC: an account owner cannot reorder the server firewall.
    let xpanel = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, ac, ax, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (st, _) = authed_request(
        &xpanel,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/firewall/rules/drop/move",
        &ac.unwrap(),
        ax.as_deref(),
        Some(json!({ "position": 1, "expectedRevision": v["revision"] })),
    )
    .await;
    assert!(st.is_client_error());
}

#[tokio::test]
async fn database_limits_watchdog_and_scheduler_runs_reach_the_host_only_for_root() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let quota = json!({ "database": "alice_db", "limitMb": 5, "expectedRevision": "r1" });
    let watchdog = json!({ "budgetPerHour": 2, "services": {}, "expectedRevision": "r2" });

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for (method, path, body) in [
        (
            Method::PUT,
            "/api/server/databases/quota",
            Some(quota.clone()),
        ),
        (Method::GET, "/api/server/schedulers", None),
        (
            Method::PUT,
            "/api/server/host-tools/watchdog",
            Some(watchdog.clone()),
        ),
    ] {
        let csrf = (method != Method::GET).then_some(csrf.as_str());
        let (st, res) =
            authed_request(&router, EntryPoint::Xwhm, method, path, &cookie, csrf, body).await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st} {res}"
        );
    }
    assert_eq!(agent_log(&fix), "", "nothing reached the host");

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/server/databases/quota",
        &cookie,
        Some(&csrf),
        Some(quota),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/schedulers",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let log = agent_log(&fix);
    assert!(
        log.contains(r#"PUT /host/databases/quota HTTP/1.1 {"database":"alice_db","expectedRevision":"r1","limitMb":5}"#),
        "{log}"
    );
    assert!(log.contains("GET /host/schedulers HTTP/1.1"), "{log}");
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/server/host-tools/watchdog",
        &cookie,
        Some(&csrf),
        Some(watchdog),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert!(
        agent_log(&fix).contains(r#"PUT /host/watchdog HTTP/1.1 {"budgetPerHour":2,"expectedRevision":"r2","services":{}}"#),
        "{}",
        agent_log(&fix)
    );
}

#[tokio::test]
async fn alert_rules_are_saved_with_a_revision_and_evaluated_by_the_host_for_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for (method, path) in [
        (Method::PUT, "/api/server/monitoring-alerts"),
        (Method::POST, "/api/server/monitoring-alerts/evaluate"),
    ] {
        let body = (method == Method::PUT).then(|| json!({}));
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            method,
            path,
            &cookie,
            Some(&csrf),
            body,
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st} {res}"
        );
    }
    assert_eq!(agent_log(&fix), "", "nothing reached the host");

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let (st, view) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/monitoring-alerts",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["state"], "default");
    assert_eq!(
        view["rules"][0],
        json!({ "id": "load", "enabled": true, "threshold": 1.0 })
    );
    assert_eq!(view["bounds"]["certificates"]["max"], 14.0);
    let first = view["revision"].as_str().unwrap().to_owned();

    let mut rules = view["rules"].clone();
    rules[0]["threshold"] = json!(2.5);
    rules[8]["enabled"] = json!(false);
    let put = |rules: Value, rev: &str| json!({ "rules": rules, "quiet": { "start": "22:00", "end": "06:00" }, "expectedRevision": rev });
    let mut bad = rules.clone();
    bad[1]["threshold"] = json!(80);
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/server/monitoring-alerts",
        &cookie,
        Some(&csrf),
        Some(put(bad, &first)),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    let (st, saved) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/server/monitoring-alerts",
        &cookie,
        Some(&csrf),
        Some(put(rules.clone(), &first)),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(
        (
            saved["state"].as_str(),
            saved["rules"][0]["threshold"].as_f64()
        ),
        (Some("saved"), Some(2.5))
    );
    let file = saved_json(&fix, "server/monitoring/alerts.json");
    assert_eq!(file["quiet"], json!({ "start": "22:00", "end": "06:00" }));
    assert_eq!(
        (
            file["rules"][8]["enabled"].as_bool(),
            file["updatedBy"].as_str()
        ),
        (Some(false), Some("root"))
    );
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/server/monitoring-alerts",
        &cookie,
        Some(&csrf),
        Some(put(rules, &first)),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "a stale revision is refused: {res}"
    );

    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/monitoring-alerts/evaluate",
        &cookie,
        Some(&csrf),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["state"], "saved");
    assert!(
        agent_log(&fix).starts_with("POST /host/monitoring-alerts/evaluate "),
        "{}",
        agent_log(&fix)
    );
}

#[tokio::test]
async fn edge_cache_switches_and_purges_with_revision_checks_and_applies() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let alice = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let call = |method: Method, payload: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            let (st, b) = authed_request(
                &router,
                EntryPoint::Xpanel,
                method,
                "/api/account/edge-cache",
                &cookie,
                Some(&csrf),
                payload,
            )
            .await;
            (st, data(b))
        }
    };
    let (st, view) = call(Method::GET, None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(
        view["enabled"],
        json!(true),
        "no saved record: the cache is on"
    );
    assert_eq!(view["purgedAt"], Value::Null);

    let applies = || agent_log(&fix).matches("POST /state/apply ").count();
    let before = applies();
    let (st, off) = call(
        Method::POST,
        Some(json!({ "expectedRevision": view["revision"], "op": "disable" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{off}");
    assert_eq!(off["enabled"], json!(false));
    let rel = xpanel_state::paths::account_setting(
        &alice.username,
        xpanel_state::paths::AccountSetting::EdgeCache,
    );
    assert_eq!(saved_json(&fix, &rel)["enabled"], json!(false));
    assert_eq!(applies(), before + 1);

    let (st, purged) = call(
        Method::POST,
        Some(json!({ "expectedRevision": off["revision"], "op": "purge" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{purged}");
    let saved = saved_json(&fix, &rel);
    assert!(saved["epoch"].as_str().is_some_and(|e| !e.is_empty()));
    assert_eq!(purged["purgedAt"], saved["purgedAt"]);
    assert_eq!(saved["enabled"], json!(false), "a purge keeps the switch");

    // A stale revision, a repeated switch and an unknown op change nothing.
    let (st, _) = call(
        Method::POST,
        Some(json!({ "expectedRevision": off["revision"], "op": "enable" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, _) = call(
        Method::POST,
        Some(json!({ "expectedRevision": purged["revision"], "op": "disable" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = call(
        Method::POST,
        Some(json!({ "expectedRevision": purged["revision"], "op": "flush" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(saved_json(&fix, &rel), saved);

    // RBAC: the server administrator has no hosting account here.
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (st, body) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/account/edge-cache",
        &rc.unwrap(),
        rx.as_deref(),
        Some(json!({ "expectedRevision": purged["revision"], "op": "enable" })),
    )
    .await;
    assert!(st.is_client_error(), "{st} {body}");
    assert_eq!(saved_json(&fix, &rel), saved);
}

#[tokio::test]
async fn cloudflare_list_and_purge_reach_the_agent_for_the_signed_in_account_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let (st, body) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/account/sec/cloudflare",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (st, body) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/sec/cloudflare/purge",
        &cookie,
        Some(&csrf),
        Some(json!({ "domain": "alice.example.test" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let log = agent_log(&fix);
    assert!(log.contains("GET /accounts/alice/cloudflare "), "{log}");
    assert!(
        log.contains(
            r#"POST /accounts/alice/cloudflare/purge HTTP/1.1 {"domain":"alice.example.test"}"#
        ),
        "{log}"
    );

    // RBAC: the server administrator has no hosting account to purge for.
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let before = agent_log(&fix).lines().count();
    let (st, body) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/account/sec/cloudflare/purge",
        &rc.unwrap(),
        rx.as_deref(),
        Some(json!({ "domain": "alice.example.test" })),
    )
    .await;
    assert!(st.is_client_error(), "{st} {body}");
    assert_eq!(agent_log(&fix).lines().count(), before);
}

#[tokio::test]
async fn web_templates_save_per_scope_with_revision_checks_and_publish() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let session = |user: &'static str| {
        let whm = whm.clone();
        async move {
            let (_, c, x, _) = login_portal(&whm, EntryPoint::Xwhm, user, TEST_PASSWORD).await;
            (c.unwrap(), x.unwrap())
        }
    };
    let call = |auth: (String, String), method: Method, path: &'static str, body: Option<Value>| {
        let whm = whm.clone();
        async move {
            let (st, b) = authed_request(
                &whm,
                EntryPoint::Xwhm,
                method,
                path,
                &auth.0,
                Some(&auth.1),
                body,
            )
            .await;
            (st, data(b))
        }
    };
    let root = session("root").await;
    let (st, view) = call(
        root.clone(),
        Method::GET,
        "/api/accounts/web-templates",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["scope"], json!("root"));
    assert_eq!(view["pages"]["default"]["state"], json!("shipped"));
    assert!(
        view["pages"]["suspended"]["html"]
            .as_str()
            .unwrap()
            .contains("%contact%")
    );

    let applies = || agent_log(&fix).matches("POST /state/apply ").count();
    let before = applies();
    let html = "<h1>Coming soon</h1><p>%contact%</p>\n";
    let (st, saved) = call(
        root.clone(),
        Method::PUT,
        "/api/accounts/web-templates/default",
        Some(json!({ "html": html, "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["pages"]["default"]["state"], json!("custom"));
    assert_eq!(saved["pages"]["default"]["html"], json!(html));
    let file = saved_json(&fix, "server/accounts/web-templates/root.json");
    assert_eq!(file["default"]["html"], json!(html));
    assert_eq!(file["default"]["updatedBy"], json!("root"));
    assert_eq!(
        applies(),
        before + 1,
        "the pages are published through one apply"
    );

    // A stale revision and an empty page are refused without a save.
    let (st, _) = call(
        root.clone(),
        Method::PUT,
        "/api/accounts/web-templates/suspended",
        Some(json!({ "html": "<p>x</p>", "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, _) = call(
        root.clone(),
        Method::PUT,
        "/api/accounts/web-templates/suspended",
        Some(json!({ "html": "  ", "expectedRevision": saved["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // A reseller edits only its own scope.
    let reseller = session("resellera").await;
    let (st, own) = call(
        reseller.clone(),
        Method::GET,
        "/api/accounts/web-templates",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{own}");
    assert_ne!(own["scope"], json!("root"));
    assert_eq!(own["pages"]["default"]["state"], json!("shipped"));
    let (st, body) = call(
        reseller,
        Method::PUT,
        "/api/accounts/web-templates/suspended",
        Some(json!({ "html": "<p>Paused</p>", "expectedRevision": own["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let scope = own["scope"].as_str().unwrap();
    assert_eq!(
        saved_json(&fix, &format!("server/accounts/web-templates/{scope}.json"))["suspended"]["html"],
        json!("<p>Paused</p>")
    );
    assert_eq!(
        saved_json(&fix, "server/accounts/web-templates/root.json"),
        file
    );

    let (st, reverted) = call(
        root,
        Method::DELETE,
        "/api/accounts/web-templates/default",
        Some(json!({ "expectedRevision": saved["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{reverted}");
    assert_eq!(reverted["pages"]["default"]["state"], json!("shipped"));

    // RBAC: a hosting account owner has no web templates.
    let xpanel = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, ac, ax, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (st, body) = authed_request(
        &xpanel,
        EntryPoint::Xpanel,
        Method::PUT,
        "/api/accounts/web-templates/default",
        &ac.unwrap(),
        ax.as_deref(),
        Some(json!({ "html": "<p>x</p>", "expectedRevision": reverted["revision"] })),
    )
    .await;
    assert!(st.is_client_error(), "{st} {body}");
}

#[tokio::test]
async fn nfs_shares_are_saved_then_applied_with_both_revisions_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, c, x, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (c.unwrap(), x.unwrap());
    let call = |method: Method, path: &'static str, body: Option<Value>| {
        let (whm, cookie, csrf) = (whm.clone(), cookie.clone(), csrf.clone());
        async move {
            let (st, b) = authed_request(
                &whm,
                EntryPoint::Xwhm,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await;
            (st, data(b))
        }
    };
    let (st, view) = call(Method::GET, "/api/server/file-sharing", None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["config"], json!({ "shares": [] }));
    assert_eq!(
        view["observed"]["state"],
        json!("read"),
        "the host observation is merged"
    );
    assert_eq!(view["savedRevision"], view["activeRevision"]);

    let applies = || agent_log(&fix).matches("POST /state/apply ").count();
    let before = applies();
    let share = json!({ "path": "/srv/shares/team", "clients": [{ "host": "10.0.0.0/24", "permission": "rw", "squashRoot": true, "subtreeCheck": false }] });
    let (st, saved) = call(
        Method::PUT,
        "/api/server/file-sharing",
        Some(json!({ "config": { "shares": [share] }, "expectedSavedRevision": view["savedRevision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    let id = saved["config"]["shares"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(id.starts_with("shr_") && id.len() == 20, "{id}");
    assert_eq!(
        saved_json(&fix, "server/file-sharing/shares.json")["shares"][0]["id"],
        json!(id)
    );
    assert_ne!(saved["savedRevision"], saved["activeRevision"]);
    assert_eq!(applies(), before, "saving does not touch active exports");

    // A path outside the managed roots and a stale revision are refused.
    let (st, _) = call(
        Method::PUT,
        "/api/server/file-sharing",
        Some(json!({ "config": { "shares": [{ "path": "/etc", "clients": share["clients"] }] }, "expectedSavedRevision": saved["savedRevision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = call(
        Method::POST,
        "/api/server/file-sharing/apply",
        Some(json!({ "expectedRevision": view["savedRevision"], "expectedActiveRevision": saved["activeRevision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(
        saved_json(&fix, "server/file-sharing/applied.json"),
        Value::Null
    );

    let (st, applied) = call(
        Method::POST,
        "/api/server/file-sharing/apply",
        Some(json!({ "expectedRevision": saved["savedRevision"], "expectedActiveRevision": saved["activeRevision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{applied}");
    assert_eq!(applied["appliedRevision"], saved["savedRevision"]);
    assert_eq!(applied["active"]["state"], json!("read"));
    assert_eq!(
        saved_json(&fix, "server/file-sharing/applied.json"),
        saved["config"]
    );
    assert_eq!(applies(), before + 1);

    // RBAC: a reseller cannot change server exports.
    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, body) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/file-sharing/apply",
        &rc.unwrap(),
        rx.as_deref(),
        Some(json!({ "expectedRevision": saved["savedRevision"], "expectedActiveRevision": saved["savedRevision"] })),
    )
    .await;
    assert!(st.is_client_error(), "{st} {body}");
    assert_eq!(applies(), before + 1);
}

#[tokio::test]
async fn anonymous_ftp_is_saved_within_the_server_settings_after_public_ftp_is_ready() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let alice = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let call = |method: Method, payload: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            let (st, b) = authed_request(
                &router,
                EntryPoint::Xpanel,
                method,
                "/api/account/ftp/anonymous",
                &cookie,
                Some(&csrf),
                payload,
            )
            .await;
            (st, data(b))
        }
    };
    let (st, view) = call(Method::GET, None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["enabled"], json!(false));
    assert_eq!(view["logins"], json!(["anonymous@alice.example.test"]));
    assert_eq!(view["server"]["anonymous"], json!(false));

    // The server does not allow anonymous FTP yet: refused before anything reaches the host.
    let before = agent_log(&fix).lines().count();
    let turn_on = |rev: &Value, uploads: bool| json!({ "enabled": true, "uploads": uploads, "welcome": "Hello\nfiles", "expectedRevision": rev });
    let (st, body) = call(Method::PUT, Some(turn_on(&view["revision"], false))).await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{body}");
    assert_eq!(agent_log(&fix).lines().count(), before);

    seed_server_settings(&fix);
    let store = test_store(&fix);
    let mut settings = store.get_server_settings().unwrap().unwrap().settings;
    settings.ftp = Some(
        serde_json::from_value(json!({
            "enabled": true, "tls": "required", "tlsCipherSuite": "HIGH", "anonymous": true, "anonymousUploads": false,
            "maxIdleMinutes": 15, "maxConnections": 150, "maxConnectionsPerIp": 8,
            "passivePorts": { "min": 30000, "max": 35000 }, "brokenClients": false, "listingLimit": 10000
        }))
        .unwrap(),
    );
    store
        .save_server_settings(&settings, None, &MutationOptions::default())
        .unwrap();

    let (st, body) = call(Method::PUT, Some(turn_on(&view["revision"], true))).await;
    assert_eq!(
        st,
        StatusCode::PRECONDITION_FAILED,
        "uploads stay off on this server: {body}"
    );
    let applies = || agent_log(&fix).matches("POST /state/apply ").count();
    let applied_before = applies();
    let (st, saved) = call(Method::PUT, Some(turn_on(&view["revision"], false))).await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["enabled"], json!(true));
    let log = agent_log(&fix);
    assert!(
        log.contains(r#"PUT /accounts/alice/ftp/anonymous-welcome HTTP/1.1 {"uploads":false,"welcome":"Hello\nfiles"}"#),
        "{log}"
    );
    assert_eq!(
        saved_json(&fix, "server/panel/ftp-anonymous.json")[alice.id.as_str()],
        json!({ "enabled": true, "uploads": false })
    );
    assert_eq!(applies(), applied_before + 1);

    // A stale revision is refused; turning it off drops the entry.
    let (st, _) = call(Method::PUT, Some(turn_on(&view["revision"], false))).await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, off) = call(
        Method::PUT,
        Some(json!({ "enabled": false, "uploads": false, "welcome": "", "expectedRevision": saved["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{off}");
    assert_eq!(
        saved_json(&fix, "server/panel/ftp-anonymous.json"),
        json!({})
    );

    // RBAC: the server administrator has no hosting account here.
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let before = agent_log(&fix).lines().count();
    let (st, body) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/account/ftp/anonymous",
        &rc.unwrap(),
        rx.as_deref(),
        Some(turn_on(&off["revision"], false)),
    )
    .await;
    assert!(st.is_client_error(), "{st} {body}");
    assert_eq!(agent_log(&fix).lines().count(), before);
}

#[tokio::test]
async fn waf_rules_and_antivirus_reach_the_agent_for_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (rc, rx) = (rc.unwrap(), rx.unwrap());
    let calls: [(Method, &str, Value, &str); 4] = [
        (
            Method::PUT,
            "/api/server/sec/waf-rules",
            json!({ "expectedRevision": "r", "policy": { "engine": "On" } }),
            "PUT /host/security-tools/waf-rules ",
        ),
        (
            Method::POST,
            "/api/server/sec/waf-rules/deploy",
            json!({ "expectedRevision": "r" }),
            "POST /host/security-tools/waf-rules/deploy ",
        ),
        (
            Method::POST,
            "/api/server/security-tools/antivirus/scan",
            json!({ "account": "alice" }),
            "POST /host/security-tools/antivirus/scan ",
        ),
        (
            Method::POST,
            "/api/server/security-tools/antivirus/quarantine",
            json!({ "account": "alice", "path": "public_html/x.php" }),
            "POST /host/security-tools/antivirus/quarantine ",
        ),
    ];
    for (method, path, body, agent) in &calls {
        let (st, b) = authed_request(
            &router,
            EntryPoint::Xwhm,
            method.clone(),
            path,
            &rc,
            Some(&rx),
            Some(body.clone()),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{path} {b}");
        let log = agent_log(&fix);
        let line = log
            .lines()
            .find(|l| l.starts_with(agent))
            .unwrap_or_else(|| panic!("{agent} missing from {log}"));
        assert!(line.ends_with(&body.to_string()), "{line}");
    }

    // A reseller reaches none of them.
    let (_, ac, ax, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let before = agent_log(&fix).lines().count();
    for (method, path, body, _) in calls {
        let (st, _) = authed_request(
            &router,
            EntryPoint::Xwhm,
            method,
            path,
            ac.as_deref().unwrap(),
            ax.as_deref(),
            Some(body),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{path}");
    }
    assert_eq!(agent_log(&fix).lines().count(), before);
}

#[tokio::test]
async fn account_modsecurity_switches_are_saved_per_owned_domain_and_applied() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let alice = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let (st, body) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/account/sec/waf",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let view = data(body);
    assert!(
        view["domains"]
            .as_array()
            .unwrap()
            .contains(&json!({ "domain": "alice.example.test", "modsecurity": true }))
    );
    let put = |payload: Value| {
        let router = router.clone();
        let (cookie, csrf) = (cookie.clone(), csrf.clone());
        async move {
            let (st, b) = authed_request(
                &router,
                EntryPoint::Xpanel,
                Method::PUT,
                "/api/account/sec/waf",
                &cookie,
                Some(&csrf),
                Some(payload),
            )
            .await;
            (st, data(b))
        }
    };
    let applies = state_applies(&fix);
    let (st, body) = put(
        json!({ "domain": "alice.example.test", "modsecurity": false,
        "expectedRevision": view["revision"] }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(
        body["domains"]
            .as_array()
            .unwrap()
            .contains(&json!({ "domain": "alice.example.test", "modsecurity": false }))
    );
    assert_eq!(state_applies(&fix), applies + 1);
    let saved: Value = serde_json::from_slice(
        &std::fs::read(
            fix.base_state
                .store
                .root()
                .join("server/sec-waf-sites.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        saved["policy"]["sites"],
        json!({ "alice.example.test": { "accountId": alice.id, "modsecurity": false } })
    );

    // A stale revision, a domain of another account and extra fields change nothing.
    let (st, _) = put(json!({ "domain": "alice.example.test", "modsecurity": true,
        "expectedRevision": view["revision"] }))
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, _) = put(json!({ "domain": "bob.example.test", "modsecurity": false,
        "expectedRevision": body["revision"] }))
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = put(json!({ "domain": "alice.example.test", "modsecurity": true,
        "expectedRevision": body["revision"], "accountId": "x" }))
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(state_applies(&fix), applies + 1);

    // Turning it back on removes the entry: on is the default.
    let (st, body) = put(json!({ "domain": "alice.example.test", "modsecurity": true,
        "expectedRevision": body["revision"] }))
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let saved: Value = serde_json::from_slice(
        &std::fs::read(
            fix.base_state
                .store
                .root()
                .join("server/sec-waf-sites.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(saved["policy"]["sites"], json!({}));

    // The server administrator has no hosting account here.
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (st, _) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/account/sec/waf",
        &rc.unwrap(),
        rx.as_deref(),
        Some(
            json!({ "domain": "alice.example.test", "modsecurity": false,
            "expectedRevision": body["revision"] }),
        ),
    )
    .await;
    assert!(st.is_client_error());
}

#[tokio::test]
async fn application_changes_reach_the_agent_only_for_their_owner_and_root() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let op = json!({ "op": "app.start", "expectedRevision": "0".repeat(64), "name": "blog" });

    let user = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (st, res) = authed_request(
        &user,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/runtime",
        &cookie.unwrap(),
        Some(&csrf.unwrap()),
        Some(op.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert!(
        agent_log(&fix).contains("POST /accounts/alice/runtime HTTP/1.1 {\"expectedRevision\""),
        "the owner's operation reaches the agent for its own account only: {}",
        agent_log(&fix)
    );

    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let project = json!({ "account": "alice", "op": op });
    let (st, res) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/application-projects",
        &cookie.unwrap(),
        Some(&csrf.unwrap()),
        Some(project.clone()),
    )
    .await;
    assert!(
        matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "a reseller never drives projects: {st} {res}"
    );
    assert!(!agent_log(&fix).contains("/host/application-projects"));

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (st, res) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/application-projects",
        &cookie.unwrap(),
        Some(&csrf.unwrap()),
        Some(project),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert!(
        agent_log(&fix).contains("POST /host/application-projects HTTP/1.1 {\"account\":\"alice\"")
    );
}

#[tokio::test]
async fn backup_destinations_are_sent_to_only_after_a_probe_proves_them() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: String, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xwhm,
                method,
                &path,
                cookie,
                Some(csrf),
                body,
            )
            .await
        }
    };
    let revision = || async {
        call(
            Method::GET,
            "/api/backups/workspace/destination-lifecycle".into(),
            None,
        )
        .await
        .1["revision"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let target = json!({
        "name": "Offsite", "kind": "sftp", "endpoint": "sftp://backup.example.test:2222",
        "bucket": null, "region": null, "pathPrefix": "/srv/backups", "username": "bk",
        "retentionDays": 30, "credentialRef": "offsite",
    });
    let mut bad = target.clone();
    bad["endpoint"] = json!("-oProxyCommand=x");
    bad["expectedRevision"] = json!(revision().await);
    let (st, res) = call(
        Method::POST,
        "/api/backups/workspace/destinations".into(),
        Some(bad),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");

    let mut body = target.clone();
    body["expectedRevision"] = json!(revision().await);
    let (st, res) = call(
        Method::POST,
        "/api/backups/workspace/destinations".into(),
        Some(body),
    )
    .await;
    assert!(st.is_success(), "{res}");
    let id = res["destination"]["id"].as_str().unwrap().to_owned();
    assert_eq!(res["destination"]["state"], "unverified");
    let saved = test_store(&fix)
        .server_settings()
        .get_backup_destination(&id)
        .unwrap()
        .unwrap();
    assert_eq!(
        (saved.host.as_str(), saved.username.as_deref()),
        ("sftp://backup.example.test:2222", Some("bk"))
    );

    // Unverified, it can neither be activated nor scheduled.
    let (st, _) = call(
        Method::POST,
        format!("/api/backups/workspace/destinations/{id}/activate"),
        Some(json!({ "expectedRevision": revision().await })),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED);

    // The probe goes to the agent bound to the digest of what was read.
    let digest = xpanel_state::backup_target::target_digest(&saved);
    let (st, res) = call(
        Method::POST,
        format!("/api/backups/workspace/destinations/{id}/test"),
        Some(json!({ "expectedRevision": revision().await })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert!(agent_log(&fix).contains(&format!(
        "POST /host/backups/destinations/{id}/test HTTP/1.1 {{\"expectedTargetDigest\":\"{digest}\"}}"
    )));

    // The agent's proof makes it active; an edit of the target makes it unverified again.
    let proof = json!({ "targetDigest": digest, "credentialRef": "offsite", "credentialRevision": "r", "verifiedAt": "2026-12-16T00:00:00Z", "hostKeys": ["SHA256:x (ED25519)"] });
    let dir = fix._sandbox.root.join("server/backups/proofs");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{id}.json")), proof.to_string()).unwrap();
    let (st, res) = call(
        Method::POST,
        format!("/api/backups/workspace/destinations/{id}/activate"),
        Some(json!({ "expectedRevision": revision().await })),
    )
    .await;
    assert!(st.is_success(), "{res}");
    assert_eq!(res["outcome"], "active");
    let schedule = |ids: Value, rev: String| json!({ "expectedRevision": rev, "enabled": true, "frequency": "daily", "retentionCount": 7, "destinationIds": ids });
    let (st, res) = call(
        Method::PUT,
        "/api/backups/workspace/schedule".into(),
        Some(schedule(json!([id]), revision().await)),
    )
    .await;
    assert!(st.is_success(), "{res}");
    assert_eq!(
        test_store(&fix)
            .server_settings()
            .get_backup_schedule()
            .unwrap()
            .destination_ids,
        std::slice::from_ref(&id)
    );

    let mut edited = target;
    edited["pathPrefix"] = json!("/srv/other");
    edited["expectedRevision"] = json!(revision().await);
    let (st, res) = call(
        Method::PATCH,
        format!("/api/backups/workspace/destinations/{id}"),
        Some(edited),
    )
    .await;
    assert!(st.is_success(), "{res}");
    assert_eq!(res["destination"]["state"], "unverified");

    // Delete reads the revision from its body: a stale one is refused, the current one deletes.
    let (st, _) = call(
        Method::DELETE,
        format!("/api/backups/workspace/destinations/{id}"),
        Some(json!({ "expectedRevision": "0".repeat(64) })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, res) = call(
        Method::DELETE,
        format!("/api/backups/workspace/destinations/{id}"),
        Some(json!({ "expectedRevision": revision().await })),
    )
    .await;
    assert!(st.is_success(), "{res}");
    let (_, view) = call(
        Method::GET,
        "/api/backups/workspace/destination-lifecycle".into(),
        None,
    )
    .await;
    assert!(!view.to_string().contains(id.as_str()), "{view}");

    // A reseller reaches none of it.
    let (_, rc, rcsrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/backups/workspace/credentials",
        &rc.unwrap(),
        Some(&rcsrf.unwrap()),
        Some(json!({ "ref": "x", "label": "x" })),
    )
    .await;
    assert!(matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND));
    assert!(!agent_log(&fix).contains("POST /host/backups/credentials"));
}

#[tokio::test]
async fn htaccess_and_web_directives_reach_the_account_editor_and_php_moves_to_the_domain() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let store = &fix.base_state.store;
    let alice = store.get_account("alice").unwrap().unwrap();
    let domain = store.list_domains(Some(&alice.id)).unwrap()[0].clone();
    let bob = store.get_account("bob").unwrap().unwrap();
    let foreign = store.list_domains(Some(&bob.id)).unwrap()[0].id.clone();
    let rev = "a".repeat(64);
    let call = |method: Method, path: String, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            let token = (method != Method::GET).then_some(csrf);
            authed_request(
                &router,
                EntryPoint::Xpanel,
                method,
                &path,
                &cookie,
                token.as_deref(),
                body,
            )
            .await
        }
    };

    let (st, body) = call(
        Method::GET,
        format!("/api/domains/{}/htaccess", domain.id),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let view = body;
    let php_rev = view["phpRevision"]
        .as_str()
        .expect("a PHP site can migrate")
        .to_owned();
    assert_eq!(view["capabilities"]["canMigrate"], true);
    let (st, body) = call(
        Method::PUT,
        format!("/api/domains/{}/htaccess", domain.id),
        Some(json!({ "content": "Options -Indexes\n", "expectedRevision": rev })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (st, _) = call(
        Method::POST,
        format!("/api/domains/{}/htaccess/restore", domain.id),
        Some(json!({ "versionId": "v", "expectedRevision": rev })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, body) = call(
        Method::PUT,
        format!("/api/domains/{}/web-directives/redirects", domain.id),
        Some(json!({ "expectedRevision": rev, "model": { "entries": [] } })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let log = agent_log(&fix);
    let path = format!("POST /accounts/alice/htaccess/{} HTTP/1.1", domain.id);
    for request in [
        r#"{"op":"read"}"#.to_owned(),
        format!(r#"{{"content":"Options -Indexes\n","expectedRevision":"{rev}","op":"save"}}"#),
        format!(r#"{{"expectedRevision":"{rev}","op":"restore","versionId":"v"}}"#),
        format!(
            r#"{{"expectedRevision":"{rev}","feature":"redirects","model":{{"entries":[]}},"op":"directive"}}"#
        ),
    ] {
        assert!(
            log.contains(&format!("{path} {request}")),
            "{request}\n{log}"
        );
    }

    // The PHP lines move into the domain's PHP settings, then the file is saved without them.
    let (st, body) = call(
        Method::POST,
        format!("/api/domains/{}/htaccess/migrate-php", domain.id),
        Some(json!({ "content": "Options -Indexes\nphp_value memory_limit 256M\n", "expectedRevision": rev, "expectedPhpRevision": php_rev })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let migrated = body;
    assert_eq!(migrated["migration"]["status"], "applied");
    assert_eq!(migrated["migration"]["keys"], json!(["memory_limit"]));
    let saved = store.get_domain_by_id(&domain.id).unwrap().unwrap();
    assert_eq!(
        saved.php.ini.get("memory_limit").map(String::as_str),
        Some("256M")
    );
    assert!(agent_log(&fix).contains(&format!(
        r#"{path} {{"content":"Options -Indexes\n","expectedRevision":"{rev}","op":"save"}}"#
    )));
    let (st, _) = call(
        Method::POST,
        format!("/api/domains/{}/htaccess/migrate-php", domain.id),
        Some(json!({ "content": "x", "expectedRevision": rev, "expectedPhpRevision": php_rev })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "the PHP revision moved on");

    // The operation comes from the route, other accounts' domains are refused before the agent.
    let before = agent_log(&fix).lines().count();
    let (st, _) = call(
        Method::PUT,
        format!("/api/domains/{}/htaccess", domain.id),
        Some(json!({ "op": "restore", "content": "", "expectedRevision": rev })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = call(
        Method::GET,
        format!("/api/domains/{foreign}/htaccess"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = call(
        Method::PUT,
        format!("/api/domains/{foreign}/web-directives/hotlink"),
        Some(json!({ "expectedRevision": rev, "model": {} })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(agent_log(&fix).lines().count(), before);
}

#[tokio::test]
async fn leech_protection_saves_canonical_folders_and_applies_them_as_the_owner() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let alice = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let (st, view) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/account/leech-protection",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["state"], "default");
    let rev = view["revision"].as_str().unwrap().to_owned();
    assert_eq!(rev, hex::encode(Sha256::digest(b"null")));
    let folder = json!({ "path": "public_html/members", "maxLogins": 3, "redirectUrl": "https://example.com", "alertEmail": null, "disableUsers": true });
    let (st, body) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/leech-protection",
        &cookie,
        Some(&csrf),
        Some(json!({ "expectedRevision": rev, "folder": folder })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "saved");
    let saved: Value = fix
        .base_state
        .store
        .read_json_value(&xpanel_state::paths::account_setting(
            &alice.username,
            xpanel_state::paths::AccountSetting::EdgeLeech,
        ))
        .unwrap()
        .unwrap_or(Value::Null);
    // The record keeps the agent's canonical folder, not the request's spelling.
    assert_eq!(saved["folders"][0]["redirectUrl"], "https://example.com/");
    let log = agent_log(&fix);
    assert!(
        log.contains(r#"POST /accounts/alice/leech-protection HTTP/1.1 {"folder":"#),
        "{log}"
    );
    assert!(log.contains(r#"POST /accounts/alice/leech-protection HTTP/1.1 {"op":"apply","path":"public_html/members"}"#), "{log}");
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/leech-protection",
        &cookie,
        Some(&csrf),
        Some(json!({ "expectedRevision": rev, "remove": "public_html/members" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "a stale revision is refused");
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/leech-protection",
        &cookie,
        Some(&csrf),
        Some(json!({ "expectedRevision": body["revision"], "remove": "public_html/other" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Only a hosting account owner reaches it: root on the server panel is refused before the agent.
    let before = agent_log(&fix).lines().count();
    let xwhm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, root_cookie, _, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (st, _) = authed_request(
        &xwhm,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/account/leech-protection",
        &root_cookie.unwrap(),
        None,
        None,
    )
    .await;
    assert!(
        st == StatusCode::FORBIDDEN || st == StatusCode::NOT_FOUND,
        "{st}"
    );
    assert_eq!(agent_log(&fix).lines().count(), before);
}

#[tokio::test]
async fn notification_settings_keep_secrets_and_test_through_the_host_for_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let routes = [
        (Method::GET, "/api/server/panel/notifications"),
        (Method::PUT, "/api/server/panel/notifications"),
        (Method::POST, "/api/server/panel/notifications/webhook-key"),
        (Method::POST, "/api/server/panel/notifications/test"),
        (Method::POST, "/api/server/panel/notifications/reset"),
        (Method::POST, "/api/server/notification-templates/test"),
    ];
    for (ep, who) in [
        (EntryPoint::Xwhm, "resellera"),
        (EntryPoint::Xpanel, "alice"),
    ] {
        let router = build_router(fix.base_state.with_entry_point(ep));
        let (st, cookie, csrf, res) = login_portal(&router, ep, who, TEST_PASSWORD).await;
        assert_eq!(st, StatusCode::OK, "{who}: {res}");
        let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
        for (method, path) in routes.clone() {
            let body = (method == Method::PUT).then(|| json!({}));
            let (st, res) =
                authed_request(&router, ep, method, path, &cookie, Some(&csrf), body).await;
            assert!(
                matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
                "{who} {path}: {st} {res}"
            );
        }
    }
    assert_eq!(agent_log(&fix), "", "nothing reached the host");

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            let csrf = (method != Method::GET).then_some(csrf);
            authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                path,
                &cookie,
                csrf.as_deref(),
                body,
            )
            .await
        }
    };
    let (st, view) = call(Method::GET, "/api/server/panel/notifications", None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(
        (&view["state"], &view["settings"], &view["signingKey"]),
        (&json!("default"), &Value::Null, &Value::Null)
    );
    let first = view["revision"].as_str().unwrap().to_owned();
    let put = |webhook: Value, telegram: Value, rev: &str| {
        json!({ "recipients": ["Ops@Example.com"], "events": ["monitoring.alert"], "webhook": webhook,
                "emailMinimumSeverity": "critical", "telegram": telegram, "expectedRevision": rev })
    };
    let hook = json!({ "url": "https://hooks.example.com/x", "enabled": true });
    let token = "123456:SECRET-bot-token";
    let (st, res) = call(
        Method::PUT,
        "/api/server/panel/notifications",
        Some(put(
            hook.clone(),
            json!({ "chatId": "42", "botToken": token }),
            &first,
        )),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "a webhook needs a key first: {res}"
    );

    let (st, created) = call(
        Method::POST,
        "/api/server/panel/notifications/webhook-key",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{created}");
    let key = created["createdSigningKey"].as_str().unwrap().to_owned();
    assert!(key.starts_with("whsec_") && key.len() == 49, "{key}");
    let key_file = fix
        ._sandbox
        .root
        .join("server/panel/notification-signing-key.json");
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&key_file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert_eq!(
        saved_json(&fix, "server/panel/notification-signing-key.json")["key"],
        key
    );
    let fingerprint = created["signingKey"]["fingerprint"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(fingerprint.len(), 16);

    let (st, saved) = call(
        Method::PUT,
        "/api/server/panel/notifications",
        Some(put(
            hook.clone(),
            json!({ "chatId": "42", "botToken": token }),
            &first,
        )),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["state"], "saved");
    assert_eq!(
        saved["settings"]["telegram"],
        json!({ "chatId": "42", "enabled": true, "tokenSet": true })
    );
    let file = saved_json(&fix, "server/panel/notifications.json");
    assert_eq!(file["recipients"], json!(["ops@example.com"]));
    assert_eq!(file["webhook"], hook);
    assert_eq!(
        file["telegram"],
        json!({ "botToken": token, "chatId": "42", "enabled": true })
    );
    assert_eq!(file["updatedBy"], "root");
    let channels = xpanel_state::monitoring_alerts::channels_of(&file, None);
    assert_eq!(
        channels.telegram,
        Some((Some(token.to_owned()), "42".to_owned()))
    );

    // Omitting botToken keeps it; a stale revision is refused; null clears it.
    let rev = saved["revision"].as_str().unwrap().to_owned();
    let (st, res) = call(
        Method::PUT,
        "/api/server/panel/notifications",
        Some(put(hook.clone(), json!({ "chatId": "43" }), &first)),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    let (st, kept) = call(
        Method::PUT,
        "/api/server/panel/notifications",
        Some(put(hook.clone(), json!({ "chatId": "43" }), &rev)),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{kept}");
    assert_eq!(
        saved_json(&fix, "server/panel/notifications.json")["telegram"]["botToken"],
        token
    );

    let (st, tested) = call(Method::POST, "/api/server/panel/notifications/test", None).await;
    assert!(
        !st.is_success() && tested["code"] == "ENGINE_UNAVAILABLE",
        "a refused channel is reported: {st} {tested}"
    );
    assert!(
        tested.to_string().contains("webhook (rejected_status)"),
        "{tested}"
    );
    assert!(agent_log(&fix).contains("POST /host/notifications/test "));

    let (st, view) = call(Method::GET, "/api/server/panel/notifications", None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["signingKey"]["fingerprint"], fingerprint.as_str());
    let rev = view["revision"].as_str().unwrap().to_owned();
    let db = fix.base_state.db.clone().unwrap();
    let audit = xpanel_db::repos::audit::list_audit(&db, &Default::default()).unwrap();
    let audit = serde_json::to_string(&audit).unwrap();
    assert!(audit.contains("server.notifications.webhook_key_created"));
    assert!(audit.contains("server.notifications.tested"));
    for (what, text) in [
        ("GET", view.to_string()),
        ("audit", audit),
        ("PUT", kept.to_string()),
    ] {
        assert!(
            !text.contains("SECRET-bot-token"),
            "{what} shows the bot token"
        );
        assert!(!text.contains(&key), "{what} shows the signing key");
    }

    let (st, reset) = call(
        Method::POST,
        "/api/server/panel/notifications/reset",
        Some(json!({ "expectedRevision": rev })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{reset}");
    assert_eq!(reset["state"], "default");
    assert!(
        !fix._sandbox
            .root
            .join("server/panel/notifications.json")
            .exists()
    );

    // Templates: a save keeps both versions, a preview fills them, a test reaches the host.
    let (st, tpl) = call(Method::GET, "/api/server/notification-templates", None).await;
    assert_eq!(st, StatusCode::OK, "{tpl}");
    assert_eq!(tpl["events"][0]["state"], "default");
    let save = json!({ "event": "account.provisioned", "expectedRevision": tpl["revision"],
        "en": { "subject": "Ready: {account}", "body": "{domain} on {server}" },
        "ar": { "subject": "جاهز: {account}", "body": "{domain} على {server}" } });
    let (st, saved) = call(
        Method::POST,
        "/api/server/notification-templates/save",
        Some(save),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["events"][0]["state"], "custom");
    assert_eq!(
        saved_json(&fix, "server/notification-templates.json")["templates"]["account.provisioned"]
            ["ar"]["subject"],
        "جاهز: {account}"
    );
    let (st, preview) = call(
        Method::POST,
        "/api/server/notification-templates/preview",
        Some(json!({ "event": "account.provisioned", "locale": "ar" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{preview}");
    assert_eq!(preview["subject"], "جاهز: alice");
    let (st, sent) = call(
        Method::POST,
        "/api/server/notification-templates/test",
        Some(json!({ "event": "account.provisioned" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{sent}");
    assert!(
        agent_log(&fix).contains(r#"POST /host/notifications/admin-mail HTTP/1.1 {"subject":"Ready: alice","text":"example.com on server.example.com"}"#)
            || agent_log(&fix).contains(r#""subject":"Ready: alice""#),
        "{}",
        agent_log(&fix)
    );
}

#[tokio::test]
async fn account_dynamic_dns_saves_only_hashes_and_host_ddns_is_root_only() {
    use std::os::unix::fs::PermissionsExt;
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let store = StateStore::new(StateStoreConfig {
        root: fix._sandbox.root.clone(),
        state_gid: None,
    });
    let alice = store.get_account("alice").unwrap().unwrap();
    let bob = store.get_account("bob").unwrap().unwrap();
    for (owner, name) in [
        (&alice.id, "alice.example.test"),
        (&bob.id, "foreign.example.test"),
    ] {
        store
            .upsert_zone(
                &xpanel_state::DnsZoneState {
                    id: Uuid::new_v4().to_string(),
                    account_id: Some(owner.clone()),
                    name: name.into(),
                    serial: 1,
                    records: vec![],
                    replica: None,
                },
                &MutationOptions::default(),
            )
            .unwrap();
    }
    let db = fix.base_state.db.clone().unwrap();
    create_user_principal(
        &db,
        None,
        "bob",
        TEST_PASSWORD_HASH.get().unwrap(),
        &bob.id,
        Some(false),
        false,
    )
    .unwrap();
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let session = |who: &'static str| {
        let router = router.clone();
        async move {
            let (st, cookie, csrf, res) =
                login_portal(&router, EntryPoint::Xpanel, who, TEST_PASSWORD).await;
            assert_eq!(st, StatusCode::OK, "{who}: {res}");
            (cookie.unwrap(), csrf.unwrap())
        }
    };
    let call = |auth: (String, String), method: Method, path: String, body: Option<Value>| {
        let router = router.clone();
        async move {
            let csrf = (method != Method::GET).then_some(auth.1);
            authed_request(
                &router,
                EntryPoint::Xpanel,
                method,
                &path,
                &auth.0,
                csrf.as_deref(),
                body,
            )
            .await
        }
    };
    let registry = || -> Value { saved_json(&fix, "server/dynamic-dns.json") };
    let base = "/api/account/dynamic-dns".to_owned();
    let al = session("alice").await;

    let (st, view) = call(al.clone(), Method::GET, base.clone(), None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(
        (&view["entries"], &view["zones"], &view["limit"]),
        (
            &json!([]),
            &json!([{ "name": "alice.example.test" }]),
            &json!(25)
        )
    );
    let r0 = view["revision"].as_str().unwrap().to_owned();
    let create = |rev: &str, zone: &str, host: &str| json!({ "expectedRevision": rev, "zone": zone, "hostname": host, "type": "A", "description": "router" });
    let (st, res) = call(
        al.clone(),
        Method::POST,
        base.clone(),
        Some(create(
            &r0,
            "foreign.example.test",
            "home.foreign.example.test",
        )),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::NOT_FOUND,
        "a foreign zone is refused: {res}"
    );
    let (st, made) = call(
        al.clone(),
        Method::POST,
        base.clone(),
        Some(create(&r0, "alice.example.test", "home.alice.example.test")),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{made}");
    let id = made["issued"]["id"].as_str().unwrap().to_owned();
    let secret = made["issued"]["secret"].as_str().unwrap().to_owned();
    assert!(id.starts_with("ddns_") && id.len() == 27 && secret.len() == 43);
    assert_eq!(made["entries"][0]["pending"], json!(false));
    assert!(made["entries"][0].get("secretHash").is_none());
    let file = fix._sandbox.root.join("server/dynamic-dns.json");
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(!fs::read_to_string(&file).unwrap().contains(&secret));
    let saved = registry();
    assert_eq!(saved[0]["secretHash"], json!(sha256_hex(&secret)));
    assert_eq!(
        (
            &saved[0]["hostname"],
            &saved[0]["accountId"],
            &saved[0]["zone"]
        ),
        (
            &json!("home.alice.example.test"),
            &json!(alice.id),
            &json!("alice.example.test")
        )
    );

    // A stale revision changes nothing.
    let (st, res) = call(
        al.clone(),
        Method::POST,
        base.clone(),
        Some(create(&r0, "alice.example.test", "nas.alice.example.test")),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    assert_eq!(registry(), saved);

    let r1 = made["revision"].as_str().unwrap().to_owned();
    let (st, rotated) = call(
        al.clone(),
        Method::POST,
        format!("{base}/{id}/rotate"),
        Some(json!({ "expectedRevision": r1 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{rotated}");
    let fresh = rotated["issued"]["secret"].as_str().unwrap().to_owned();
    assert_ne!(fresh, secret);
    assert_eq!(registry()[0]["secretHash"], json!(sha256_hex(&fresh)));
    let r2 = rotated["revision"].as_str().unwrap().to_owned();

    // Another account owner sees nothing of it and cannot remove it.
    let bo = session("bob").await;
    let (st, bob_view) = call(bo.clone(), Method::GET, base.clone(), None).await;
    assert_eq!(st, StatusCode::OK, "{bob_view}");
    assert_eq!(bob_view["entries"], json!([]));
    let (st, res) = call(
        bo,
        Method::DELETE,
        format!("{base}/{id}"),
        Some(json!({ "expectedRevision": bob_view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{res}");
    assert_eq!(registry()[0]["secretHash"], json!(sha256_hex(&fresh)));

    // A reseller has no account-owner session for a hosting account here.
    let (st, cookie, csrf, _) =
        login_portal(&router, EntryPoint::Xpanel, "resellera", TEST_PASSWORD).await;
    if st == StatusCode::OK {
        let (st, res) = call(
            (cookie.unwrap(), csrf.unwrap()),
            Method::POST,
            base.clone(),
            Some(create(&r2, "alice.example.test", "nas.alice.example.test")),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{res}");
    }
    assert_eq!(registry().as_array().unwrap().len(), 1);

    let (st, gone) = call(
        al,
        Method::DELETE,
        format!("{base}/{id}"),
        Some(json!({ "expectedRevision": r2 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{gone}");
    assert_eq!(
        (gone["entries"].clone(), registry()),
        (json!([]), json!([]))
    );

    // Server dynamic DNS is root's: nothing a reseller or an account owner sends reaches the host.
    let host_routes = [
        (Method::GET, "/api/server/host-tools/ddns"),
        (Method::POST, "/api/server/host-tools/ddns"),
        (Method::PUT, "/api/server/host-tools/ddns/abc123def456"),
        (Method::DELETE, "/api/server/host-tools/ddns/abc123def456"),
        (Method::GET, "/api/server/host-tools/ddns-settings"),
        (Method::PUT, "/api/server/host-tools/ddns-settings"),
        (Method::POST, "/api/server/host-tools/ddns/check"),
    ];
    for (ep, who) in [
        (EntryPoint::Xwhm, "resellera"),
        (EntryPoint::Xpanel, "alice"),
    ] {
        let router = build_router(fix.base_state.with_entry_point(ep));
        let (st, cookie, csrf, res) = login_portal(&router, ep, who, TEST_PASSWORD).await;
        assert_eq!(st, StatusCode::OK, "{who}: {res}");
        let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
        for (method, path) in host_routes.clone() {
            let body = (method != Method::GET).then(|| json!({ "secret": "x" }));
            let (st, res) =
                authed_request(&router, ep, method, path, &cookie, Some(&csrf), body).await;
            assert!(
                matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
                "{who} {path}: {st} {res}"
            );
        }
    }
    assert_eq!(agent_log(&fix), "", "nothing reached the host");

    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (st, res) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/host-tools/ddns",
        &cookie.unwrap(),
        csrf.as_deref(),
        Some(json!({ "expectedRevision": "r", "hostname": "h.example.com", "provider": "local" })),
    )
    .await;
    assert_eq!(
        (st, &res["id"]),
        (StatusCode::OK, &json!("abc123def456")),
        "{res}"
    );
    assert!(
        agent_log(&fix).starts_with("POST /host/ddns "),
        "{}",
        agent_log(&fix)
    );
}

fn sha256_hex(value: &str) -> String {
    Sha256::digest(value.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// One xWHM root request on a fresh router; returns the status and the unwrapped body.
async fn whm_root(
    fix: &TestFixture,
) -> impl Fn(
    Method,
    String,
    Option<Value>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = (StatusCode, Value)>>> {
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    move |method: Method, path: String, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        Box::pin(async move {
            let (st, b) = authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                &path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await;
            (st, data(b))
        })
    }
}

#[tokio::test]
async fn domain_bulk_actions_apply_each_site_and_report_every_outcome() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let store = test_store(&fix);
    let alice = store.get_account("alice").unwrap().unwrap();
    let dom = store.list_domains(Some(&alice.id)).unwrap()[0].clone();
    let root = whm_root(&fix).await;
    let applies = state_applies(&fix);

    let (st, body) = root(
        Method::POST,
        "/api/domains/bulk-actions".into(),
        Some(json!({ "action": "stop", "domains": [{ "id": dom.id }] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(
        body["summary"],
        json!({ "applied": 1, "refused": 0, "reviewRequired": 0, "notAttempted": 0 })
    );
    assert_eq!(body["results"][0]["name"], json!(dom.name));
    let saved = saved_json(&fix, &format!("accounts/alice/domains/{}.json", dom.name));
    assert_eq!(saved["suspended"], json!(true));
    assert_eq!(state_applies(&fix), applies + 1);

    // A primary cannot be deleted; a wrong typed name is refused before anything changes.
    let (st, body) = root(
        Method::POST,
        "/api/domains/bulk-actions".into(),
        Some(json!({ "action": "delete", "domains": [{ "id": dom.id, "confirmName": "wrong.example.test" }] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["results"][0]["outcome"], json!("refused"));
    assert_eq!(state_applies(&fix), applies + 1);

    let (st, body) = root(
        Method::POST,
        "/api/domains/bulk-actions".into(),
        Some(
            json!({ "action": "expiry", "expiresAt": "2027-01-31", "domains": [{ "id": dom.id }] }),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(
        saved_json(&fix, &format!("accounts/alice/domains/{}.json", dom.name))["expiresAt"],
        json!("2027-01-31T00:00:00.000Z")
    );

    // Reseller and account owners never reach the bulk route.
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellerb");
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/domains/bulk-actions",
        &cookie.unwrap(),
        csrf.as_deref(),
        Some(json!({ "action": "start", "domains": [{ "id": dom.id }] })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn nginx_proxy_rules_are_saved_per_account_with_revision_checks() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let alice = test_store(&fix).get_account("alice").unwrap().unwrap();
    let root = whm_root(&fix).await;
    let path = "/api/server/nginx-proxy/domains/alice.example.test".to_owned();
    let (st, view) = root(Method::GET, path.clone(), None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["state"], json!("default"));
    assert_eq!(view["limit"], json!(64));

    let add = json!({ "path": "/api", "target": "http://203.0.113.50:9080", "websocket": true, "hostHeader": "client" });
    let (st, body) = root(
        Method::POST,
        path.clone(),
        Some(json!({ "expectedRevision": view["revision"], "add": add })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("saved"));
    assert_eq!(body["rules"][0]["path"], json!("/api"));
    assert_eq!(body["rules"][0]["refusal"], Value::Null);
    let saved = saved_json(
        &fix,
        &xpanel_state::paths::account_setting(
            &alice.username,
            xpanel_state::paths::AccountSetting::EdgeProxyRules,
        ),
    );
    assert_eq!(saved["rules"][0]["domain"], json!("alice.example.test"));
    assert_eq!(saved["rules"][0]["options"]["hostHeader"], json!("client"));

    // The read revision is stale now; the server's own address and panel ports are refused.
    let (st, _) = root(
        Method::POST,
        path.clone(),
        Some(json!({ "expectedRevision": view["revision"], "remove": "/api" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let own = json!({ "path": "/own", "target": "http://203.0.113.10:9080", "websocket": false, "hostHeader": "client" });
    let (st, body) = root(
        Method::POST,
        path.clone(),
        Some(json!({ "expectedRevision": body["revision"], "add": own })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    let (_, overview) = root(Method::GET, "/api/server/nginx-proxy".into(), None).await;
    let row = overview["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["username"] == "alice")
        .cloned()
        .unwrap();
    assert_eq!(row["rules"], json!(1));
}

#[tokio::test]
async fn domain_forwards_take_a_free_pool_address_and_are_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let store = test_store(&fix);
    let mut pool = store.get_ip_pool().unwrap();
    let mut free = pool[0].clone();
    free.id = Uuid::new_v4().to_string();
    free.address = "203.0.113.40".into();
    free.is_primary = false;
    pool.push(free);
    store
        .save_ip_pool(&pool, &MutationOptions::default())
        .unwrap();
    let root = whm_root(&fix).await;
    let (st, list) = root(Method::GET, "/api/server/domain-forwards".into(), None).await;
    assert_eq!(st, StatusCode::OK, "{list}");
    assert_eq!(list["forwards"], json!([]));
    let applies = state_applies(&fix);

    let (st, body) = root(
        Method::POST,
        "/api/server/domain-forwards".into(),
        Some(json!({ "domain": "alice.example.test", "url": "https://example.org/", "expectedRevision": list["revision"] })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "a hosted domain is never forwarded: {body}"
    );
    let (st, body) = root(
        Method::POST,
        "/api/server/domain-forwards".into(),
        Some(json!({ "domain": "old.example.org", "url": "https://new.example.org/landing", "expectedRevision": list["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["forward"]["ip"], json!("203.0.113.40"));
    assert_eq!(state_applies(&fix), applies + 1);
    let saved = saved_json(&fix, "server/ops-domain-forwards.json");
    assert_eq!(
        saved["forwards"][0]["url"],
        json!("https://new.example.org/landing")
    );

    let (st, cert) = root(
        Method::POST,
        "/api/server/domain-forwards/old.example.org/certificate".into(),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{cert}");
    assert_eq!(cert["notAfter"], json!("2027-03-16T00:00:00.000Z"));
    assert!(
        agent_log(&fix).contains(r#"POST /host/domain-forwards/certificate HTTP/1.1"#)
            || agent_log(&fix).contains("/host/domain-forwards/certificate")
    );

    let (st, body) = root(
        Method::DELETE,
        "/api/server/domain-forwards/old.example.org".into(),
        Some(json!({ "expectedRevision": list["revision"] })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "a stale revision changes nothing: {body}"
    );
    let (st, body) = root(
        Method::DELETE,
        "/api/server/domain-forwards/old.example.org".into(),
        Some(json!({ "expectedRevision": saved_revision(&root).await })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["forwards"], json!([]));

    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellerb");
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/domain-forwards",
        &cookie.unwrap(),
        csrf.as_deref(),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

async fn saved_revision(
    root: &impl Fn(
        Method,
        String,
        Option<Value>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = (StatusCode, Value)>>>,
) -> Value {
    root(Method::GET, "/api/server/domain-forwards".into(), None)
        .await
        .1["revision"]
        .clone()
}

#[tokio::test]
async fn primary_domain_rename_moves_domains_mail_and_zone_and_keeps_an_alias() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_mailbox(&fix, "alice", "info@alice.example.test");
    let store = test_store(&fix);
    let alice = store.get_account("alice").unwrap().unwrap();
    store
        .upsert_zone(
            &xpanel_state::DnsZoneState {
                id: Uuid::new_v4().to_string(),
                account_id: Some(alice.id.clone()),
                name: "alice.example.test".into(),
                serial: 2026121601,
                records: vec![xpanel_state::DnsRecord {
                    id: Uuid::new_v4().to_string(),
                    zone: "alice.example.test".into(),
                    name: "www".into(),
                    r#type: xpanel_state::DnsRecordType::Cname,
                    ttl: 14400,
                    content: "alice.example.test.".into(),
                    priority: None,
                }],
                replica: None,
            },
            &MutationOptions::default(),
        )
        .expect("seed zone");
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let post = |body: Value| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            let (st, b) = authed_request(
                &router,
                EntryPoint::Xpanel,
                Method::POST,
                "/api/account/domains/rename-primary",
                &cookie,
                Some(&csrf),
                Some(body),
            )
            .await;
            (st, data(b))
        }
    };
    let (st, _) = post(json!({ "newDomain": "alice-new.example.test", "confirmCurrentDomain": "wrong.example.test" })).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = post(json!({ "newDomain": "foreign.example.test", "confirmCurrentDomain": "alice.example.test" })).await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "another account's domain is never taken"
    );

    let applies = state_applies(&fix);
    let (st, body) = post(json!({ "newDomain": "alice-new.example.test", "confirmCurrentDomain": "alice.example.test", "keepOldAsAlias": true })).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["primaryDomain"], json!("alice-new.example.test"));
    assert_eq!(body["aliasCreated"]["name"], json!("alice.example.test"));
    assert_eq!(state_applies(&fix), applies + 1);
    assert_eq!(
        saved_json(&fix, "accounts/alice/account.json")["primaryDomain"],
        json!("alice-new.example.test")
    );
    assert_eq!(
        saved_json(&fix, "accounts/alice/domains/alice-new.example.test.json")["kind"],
        json!("primary")
    );
    assert_eq!(
        saved_json(&fix, "accounts/alice/domains/alice.example.test.json")["kind"],
        json!("alias")
    );
    let zone = saved_json(
        &fix,
        &paths::zone(Scope::Account("alice"), "alice-new.example.test"),
    );
    assert_eq!(zone["name"], json!("alice-new.example.test"));
    assert_eq!(
        zone["records"][0]["content"],
        json!("alice-new.example.test.")
    );
    assert_eq!(
        saved_json(
            &fix,
            &paths::zone(Scope::Account("alice"), "alice.example.test")
        ),
        Value::Null
    );
    let users = store.list_stored_service_users(Some(&alice.id)).unwrap();
    assert_eq!(users[0].login, "info@alice-new.example.test");
    // The Maildir moves as the account through the confined file helper.
    assert!(
        agent_log(&fix).contains(r#""destination":"mail/alice-new.example.test""#),
        "{}",
        agent_log(&fix)
    );
}

#[tokio::test]
async fn integrations_metrics_export_and_error_reporting_are_saved_with_revisions_for_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for (method, path) in [
        (Method::PUT, "/api/server/integrations"),
        (Method::POST, "/api/server/integrations/test"),
        (Method::PUT, "/api/server/metrics-export"),
        (Method::POST, "/api/server/error-reporting/test"),
    ] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            method,
            path,
            &cookie,
            Some(&csrf),
            Some(json!({})),
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st} {res}"
        );
    }
    assert_eq!(agent_log(&fix), "", "nothing reached the host");

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let req = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };

    // Webhooks: a new endpoint gets an id and a secret kept on the server only.
    let (st, view) = req(Method::GET, "/api/server/integrations", None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["events"].as_array().map(Vec::len), Some(6));
    let rev = view["savedRevision"].as_str().unwrap().to_owned();
    let (st, res) = req(
        Method::PUT,
        "/api/server/integrations",
        Some(json!({ "config": { "endpoints": [{ "url": "http://localhost/x", "events": ["job.failed"], "active": true }] }, "expectedSavedRevision": rev })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    let (st, saved) = req(
        Method::PUT,
        "/api/server/integrations",
        Some(json!({ "config": { "endpoints": [{ "url": "https://hooks.example.com/in", "events": ["job.failed", "account.created"], "active": true }] }, "expectedSavedRevision": rev })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    let id = saved["endpoints"][0]["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("whk_"), "{saved}");
    assert_eq!(saved["endpoints"][0]["secretPresent"], true);
    let file = saved_json(&fix, "server/integrations.json");
    assert_eq!(file["endpoints"][0]["id"], id.as_str());
    let secrets = saved_json(&fix, "server/integrations-secrets.json");
    let secret = secrets[id.as_str()].as_str().unwrap().to_owned();
    assert!(secret.starts_with("whsec_") && secret.len() >= 32);
    assert!(
        !saved.to_string().contains(&secret),
        "the secret never leaves the server"
    );
    let mode = std::os::unix::fs::PermissionsExt::mode(
        &std::fs::metadata(fix._sandbox.root.join("server/integrations-secrets.json"))
            .unwrap()
            .permissions(),
    );
    assert_eq!(mode & 0o077, 0, "secrets file mode {mode:o}");
    let (st, res) = req(
        Method::PUT,
        "/api/server/integrations",
        Some(json!({ "config": { "endpoints": [] }, "expectedSavedRevision": rev })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "a stale revision is refused: {res}"
    );
    let (st, res) = req(
        Method::POST,
        "/api/server/integrations/test",
        Some(json!({ "id": id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert!(
        agent_log(&fix).contains(&format!(
            r#"POST /host/integrations/test HTTP/1.1 {{"id":"{id}"}}"#
        )),
        "{}",
        agent_log(&fix)
    );
    assert!(
        !agent_log(&fix).contains("/state/apply"),
        "panel settings need no host apply"
    );

    // Metrics export: off by default, then limited to one source address.
    let (st, res) = req(Method::GET, "/api/metrics", None).await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{res}");
    let (st, view) = req(Method::GET, "/api/server/metrics-export", None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(
        (view["config"]["enabled"].as_bool(), view["path"].as_str()),
        (Some(false), Some("/api/metrics"))
    );
    let (st, res) = req(
        Method::PUT,
        "/api/server/metrics-export",
        Some(json!({ "config": { "enabled": true, "allow": ["192.0.2.0/24"] }, "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    let (st, view) = req(
        Method::PUT,
        "/api/server/metrics-export",
        Some(json!({ "config": { "enabled": true, "allow": ["192.0.2.1"] }, "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(
        saved_json(&fix, "server/metrics-export.json"),
        json!({ "enabled": true, "allow": ["192.0.2.1"] })
    );
    let (st, res) = req(Method::GET, "/api/metrics", None).await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "another source is refused: {res}"
    );
    let (st, _) = req(
        Method::PUT,
        "/api/server/metrics-export",
        Some(json!({ "config": { "enabled": true, "allow": [] }, "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, res) = req(Method::GET, "/api/metrics", None).await;
    assert_eq!(st, StatusCode::OK, "{res}");

    // Error reporting: a valid DSN is saved, then the host sends the test event.
    let (st, view) = req(Method::GET, "/api/server/error-reporting", None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["config"]["dsn"], Value::Null);
    let dsn = "https://0123456789abcdef@o1.ingest.example.com/42";
    let (st, res) = req(
        Method::PUT,
        "/api/server/error-reporting",
        Some(json!({ "config": { "dsn": "https://o1.ingest.example.com/42", "environment": "production", "sampleRate": 0.1 }, "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    let (st, saved) = req(
        Method::PUT,
        "/api/server/error-reporting",
        Some(json!({ "config": { "dsn": dsn, "environment": "production", "sampleRate": 0.1 }, "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["config"]["dsn"], dsn);
    assert_eq!(
        saved_json(&fix, "server/error-reporting.json")["sampleRate"],
        0.1
    );
    let (st, res) = req(Method::POST, "/api/server/error-reporting/test", None).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert!(agent_log(&fix).contains("POST /host/error-reporting/test "));
}

#[tokio::test]
async fn site_software_offer_and_security_tool_policies_are_truthful() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for path in [
        "/api/server/site-software",
        "/api/server/security-tools/isolation/policy",
    ] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            Method::PUT,
            path,
            &cookie,
            Some(&csrf),
            Some(json!({})),
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st} {res}"
        );
    }
    assert_eq!(agent_log(&fix), "");

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let req = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };
    let (st, res) = req(
        Method::PUT,
        "/api/server/security-tools/isolation/policy",
        Some(json!({ "policy": { "shell": "jailed" }, "expectedRevision": "r1" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert!(
        agent_log(&fix).contains(r#"PUT /host/security-tools/isolation/policy HTTP/1.1 {"expectedRevision":"r1","policy":{"shell":"jailed"}}"#),
        "{}",
        agent_log(&fix)
    );
}

#[tokio::test]
async fn config_as_code_exports_without_secrets_and_applies_previewed_changes() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/config-as-code/export",
        &cookie.clone().unwrap(),
        None,
        None,
    )
    .await;
    assert!(matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND));
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/config-as-code/apply",
        &cookie.unwrap(),
        Some(&csrf.unwrap()),
        Some(json!({ "files": {} })),
    )
    .await;
    assert!(matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND));

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let (st, export) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/config-as-code/export",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{export}");
    let files = export["files"].as_object().unwrap();
    assert!(files.contains_key("plans/StandardPlan.json"), "{files:?}");
    assert!(
        files.keys().any(|k| k == "accounts/alice.json"),
        "{files:?}"
    );
    let text = export.to_string().to_ascii_lowercase();
    assert!(
        !text.contains("password") && !text.contains("hash"),
        "no secret is exported"
    );

    let mut plan: Value =
        serde_json::from_str(files["plans/StandardPlan.json"].as_str().unwrap()).unwrap();
    plan["resources"]["memoryMb"] = json!(1024);
    let mut account: Value =
        serde_json::from_str(files["accounts/alice.json"].as_str().unwrap()).unwrap();
    account["status"] = json!("suspended");
    let changed = json!({ "files": {
        "plans/StandardPlan.json": plan.to_string(),
        "accounts/alice.json": account.to_string(),
    } });
    let (st, preview) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/config-as-code/preview",
        &cookie,
        Some(&csrf),
        Some(changed.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{preview}");
    assert_eq!(preview["applicable"], false);
    assert_eq!(preview["revision"], export["revision"]);
    let changes = preview["changes"].as_array().unwrap();
    let account_change = changes
        .iter()
        .find(|c| c["path"] == "accounts/alice.json")
        .unwrap();
    assert_eq!(account_change["reason"], "account_change_not_importable");
    let plan_change = changes
        .iter()
        .find(|c| c["path"] == "plans/StandardPlan.json")
        .unwrap();
    assert_eq!(
        plan_change["fields"],
        json!([{ "field": "resources.memoryMb", "from": 512, "to": 1024 }])
    );
    let mut body = changed.clone();
    body["expectedRevision"] = export["revision"].clone();
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/config-as-code/apply",
        &cookie,
        Some(&csrf),
        Some(body),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{res}");

    let only_plan = json!({ "files": { "plans/StandardPlan.json": plan.to_string() }, "expectedRevision": "0".repeat(64) });
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/config-as-code/apply",
        &cookie,
        Some(&csrf),
        Some(only_plan.clone()),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "a stale preview is refused: {res}"
    );
    let mut only_plan = only_plan;
    only_plan["expectedRevision"] = export["revision"].clone();
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/config-as-code/apply",
        &cookie,
        Some(&csrf),
        Some(only_plan),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["applied"], 1);
    let saved = test_store(&fix)
        .get_plan(&fix.global_plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(saved.resources.memory_mb, Limit::Bounded(1024));
    assert!(
        agent_log(&fix).contains("POST /state/apply "),
        "{}",
        agent_log(&fix)
    );
}

#[tokio::test]
async fn api_shell_runs_a_listed_function_as_the_signed_in_root() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let call = json!({ "module": "server", "fn": "integrations_get", "params": {} });
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/panel/developer/call",
        &cookie.unwrap(),
        Some(&csrf.unwrap()),
        Some(call.clone()),
    )
    .await;
    assert!(matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND));

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let (st, functions) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/panel/developer/functions",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{functions}");
    assert!(
        functions["functions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["module"] == "server" && f["fn"] == "integrations_get")
    );
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/panel/developer/call",
        &cookie,
        Some(&csrf),
        Some(call),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["status"], 200, "{res}");
    assert_eq!(res["request"]["path"], "/api/server/integrations");
    assert_eq!(res["json"]["signatureScheme"], "hmac-sha256-t-v1");
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/panel/developer/call",
        &cookie,
        Some(&csrf),
        Some(json!({ "module": "panel", "fn": "developer_call", "params": {} })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::NOT_FOUND,
        "the shell cannot call itself: {res}"
    );
}

#[tokio::test]
async fn plugin_generator_returns_a_checked_package_and_root_clones_the_built_in_theme() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48"><rect width="48" height="48" fill="#0a7"/></svg>"##;
    let icon = json!({
        "type": "image/svg+xml",
        "data": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, svg),
    });
    let item = json!({ "id": "docs", "name": "Docs", "group": "Help", "priority": 10, "uri": "https://docs.example.com/", "feature": null, "icon": icon });
    let body = json!({ "name": "help-links", "items": [item], "overwrite": false });
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/plugin-generator",
        &cookie.unwrap(),
        Some(&csrf.unwrap()),
        Some(body.clone()),
    )
    .await;
    assert!(matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND));

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let (st, pkg) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/plugin-generator",
        &cookie,
        Some(&csrf),
        Some(body.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{pkg}");
    assert_eq!(
        (
            pkg["format"].as_str(),
            pkg["name"].as_str(),
            pkg["items"][0]["icon"]["type"].as_str()
        ),
        (
            Some("xpanel-plugin-package-v1"),
            Some("help-links"),
            Some("image/svg+xml")
        )
    );
    assert_eq!(
        saved_json(&fix, "server/plugins/installed.json"),
        Value::Null,
        "nothing is installed"
    );
    let mut bad = body.clone();
    bad["items"][0]["uri"] = json!("javascript:alert(1)");
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/plugin-generator",
        &cookie,
        Some(&csrf),
        Some(bad),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    assert_eq!(res["details"]["reason"], "plugin_item_uri", "{res}");

    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/themes/standard/clone",
        &cookie,
        Some(&csrf),
        Some(json!({ "id": "mine", "name": "Mine" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{res}");
    assert_eq!(data(res)["themes"][2]["id"], "mine");
}

fn seed_zone(fix: &TestFixture, name: &str, account: Option<&str>, records: Value) {
    let zone: xpanel_state::DnsZoneState = serde_json::from_value(json!({
        "id": Uuid::new_v4().to_string(),
        "accountId": account,
        "name": name,
        "serial": 7,
        "records": records,
    }))
    .unwrap();
    test_store(fix)
        .upsert_zone(&zone, &MutationOptions::default())
        .unwrap();
}

#[tokio::test]
async fn dns_zone_file_exports_the_published_zone_and_previews_an_import_without_saving() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let alice_id = test_store(&fix).get_account("alice").unwrap().unwrap().id;
    seed_zone(
        &fix,
        "alice.example.test",
        Some(&alice_id),
        json!([
            { "id": "55555555-5555-4555-8555-555555555555", "zone": "alice.example.test", "name": "@", "type": "NS", "ttl": 300, "content": "ns1.example.test." },
            { "id": "11111111-1111-4111-8111-111111111111", "zone": "alice.example.test", "name": "www", "type": "A", "ttl": 300, "content": "203.0.113.10" },
            { "id": "22222222-2222-4222-8222-222222222222", "zone": "alice.example.test", "name": "old", "type": "A", "ttl": 300, "content": "203.0.113.11" }
        ]),
    );
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (st, cookie, csrf, body) =
        login_portal(&router, EntryPoint::Xpanel, "alice", TEST_PASSWORD).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());

    let (st, out) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/dns/zones/alice.example.test/zone-file",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let out = data(out);
    assert_eq!(out["fileName"], "alice.example.test.db");
    let text = out["text"].as_str().unwrap();
    assert!(
        text.contains("SOA") && text.contains("ns1.example.test.") && text.contains(" 7 "),
        "{text}"
    );
    assert!(text.contains("203.0.113.10"), "{text}");

    let before = saved_json(
        &fix,
        &paths::zone(Scope::Account("alice"), "alice.example.test"),
    );
    let import = "$ORIGIN alice.example.test.\n$TTL 300\n@ 3600 IN SOA ns1.example.test. hostmaster.alice.example.test. 9 3600 1800 1209600 3600\n@ 300 IN NS ns1.example.test.\nwww 600 IN A 203.0.113.10\nmail 300 IN A 203.0.113.12\n";
    let (st, preview) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/dns/zones/alice.example.test/zone-file",
        &cookie,
        Some(&csrf),
        Some(json!({ "text": import })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{preview}");
    let preview = data(preview);
    let actions: Vec<(String, String)> = preview["differences"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            (
                d["name"].as_str().unwrap().to_owned(),
                d["action"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert!(
        actions.contains(&("www".into(), "change".into())),
        "{preview}"
    );
    assert!(
        actions.contains(&("mail".into(), "add".into())),
        "{preview}"
    );
    assert!(
        actions.contains(&("old".into(), "remove".into())),
        "{preview}"
    );
    assert_eq!(preview["revision"].as_str().unwrap().len(), 64);
    let www = preview["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "www")
        .unwrap();
    assert_eq!(
        www["id"], "11111111-1111-4111-8111-111111111111",
        "a kept record keeps its id"
    );
    assert_eq!(
        saved_json(
            &fix,
            &paths::zone(Scope::Account("alice"), "alice.example.test")
        ),
        before,
        "a preview saves nothing"
    );
    assert!(
        !agent_log(&fix).contains("POST /state/apply"),
        "a preview applies nothing"
    );

    // Another account's zone stays closed.
    seed_zone(&fix, "foreign.example.test", None, json!([]));
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/dns/zones/foreign.example.test/zone-file",
        &cookie,
        None,
        None,
    )
    .await;
    assert!(
        matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{st}"
    );
}

#[tokio::test]
async fn dnssec_changes_run_in_the_agent_and_rollovers_are_recorded() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_zone(&fix, "alice.example.test", None, json!([]));
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (st, cookie, csrf, body) =
        login_portal(&router, EntryPoint::Xwhm, "root", TEST_PASSWORD).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let path = "/api/dns/zones/alice.example.test/dnssec";

    let (st, view) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        path,
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(data(view)["view"]["signing"], "signed");
    assert!(
        agent_log(&fix)
            .contains(r#"POST /host/dns/dnssec/alice.example.test HTTP/1.1 {"op":"read"}"#),
        "{}",
        agent_log(&fix)
    );

    // Turning DNSSEC off needs the zone typed back; nothing reaches the agent otherwise.
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        path,
        &cookie,
        Some(&csrf),
        Some(json!({ "op": "disable", "confirm": "other.test" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(!agent_log(&fix).contains(r#""op":"disable""#));

    let (st, out) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        path,
        &cookie,
        Some(&csrf),
        Some(json!({ "op": "rollover-start", "keyId": 1 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let out = data(out);
    assert_eq!(out["rollovers"][0]["newKeyId"], 2);
    assert_eq!(out["rollovers"][0]["ready"], false);
    let saved = saved_json(&fix, "server/dns/dnssec/alice.example.test.json");
    assert_eq!(saved["rollovers"][0]["keyId"], 1);
    assert_eq!(saved["rollovers"][0]["type"], "CSK");
    assert!(
        agent_log(&fix).contains(r#"{"keyId":1,"op":"rollover-start"}"#)
            || agent_log(&fix).contains(r#"{"op":"rollover-start","keyId":1}"#),
        "{}",
        agent_log(&fix)
    );

    // A second start of the same key, and an early finish, are refused before the agent.
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        path,
        &cookie,
        Some(&csrf),
        Some(json!({ "op": "rollover-start", "keyId": 1 })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, wait) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        path,
        &cookie,
        Some(&csrf),
        Some(json!({ "op": "rollover-finish", "keyId": 1, "newKeyId": 2, "dsUpdated": true })),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{wait}");
    assert!(wait.to_string().contains("rollover_wait"), "{wait}");
    assert!(!agent_log(&fix).contains("rollover-finish"));

    // A user of another account cannot read this zone's keys.
    let xpanel = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, bob_cookie, _, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    seed_zone(&fix, "foreign.example.test", None, json!([]));
    let (st, _) = authed_request(
        &xpanel,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/dns/zones/foreign.example.test/dnssec",
        &bob_cookie.unwrap(),
        None,
        None,
    )
    .await;
    assert!(
        matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{st}"
    );
}

#[tokio::test]
async fn dns_tools_change_ttls_by_revision_and_read_the_host_for_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_zone(
        &fix,
        "alice.example.test",
        None,
        json!([
            { "id": "33333333-3333-4333-8333-333333333333", "zone": "alice.example.test", "name": "www", "type": "A", "ttl": 300, "content": "203.0.113.10" }
        ]),
    );
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());

    let (st, overview) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/dns-tools",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{overview}");
    let overview = data(overview);
    let zone = overview["zones"]
        .as_array()
        .unwrap()
        .iter()
        .find(|z| z["zone"] == "alice.example.test")
        .unwrap()
        .clone();
    assert_eq!(zone["minTtl"], 300);

    let (st, preview) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/dns-tools/ttl/preview",
        &cookie,
        Some(&csrf),
        Some(json!({ "ttl": 3600, "zones": ["alice.example.test", "missing.test"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{preview}");
    let preview = data(preview);
    assert_eq!(preview["zones"][0]["state"], "ready");
    assert_eq!(preview["zones"][0]["changes"], 1);
    assert_eq!(preview["zones"][1]["state"], "not-found");

    let revision = zone["revision"].as_str().unwrap();
    let (st, applied) = authed_request(&router, EntryPoint::Xwhm, Method::POST, "/api/server/dns-tools/ttl/apply", &cookie, Some(&csrf), Some(json!({ "ttl": 3600, "zones": [{ "zone": "alice.example.test", "expectedZoneRevision": revision }] }))).await;
    assert_eq!(st, StatusCode::OK, "{applied}");
    assert_eq!(data(applied)["results"][0]["state"], "applied");
    let saved = saved_json(&fix, &paths::zone(Scope::Server, "alice.example.test"));
    assert_eq!(saved["records"][0]["ttl"], 3600);
    assert_eq!(saved["serial"], 8);
    assert!(agent_log(&fix).contains("POST /state/apply"));

    // The same revision again is stale now.
    let (_, again) = authed_request(&router, EntryPoint::Xwhm, Method::POST, "/api/server/dns-tools/ttl/apply", &cookie, Some(&csrf), Some(json!({ "ttl": 600, "zones": [{ "zone": "alice.example.test", "expectedZoneRevision": revision }] }))).await;
    assert_eq!(data(again)["results"][0]["state"], "conflict");
    assert_eq!(
        saved_json(&fix, &paths::zone(Scope::Server, "alice.example.test"))["records"][0]["ttl"],
        3600
    );

    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/dns-tools/compare?page=1",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        agent_log(&fix).contains("GET /host/dns-tools/compare?page=1 "),
        "{}",
        agent_log(&fix)
    );

    // A reseller reaches none of it.
    let (_, r_cookie, r_csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (r_cookie, r_csrf) = (r_cookie.unwrap(), r_csrf.unwrap());
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/dns-tools",
        &r_cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = authed_request(&router, EntryPoint::Xwhm, Method::POST, "/api/server/dns-tools/ttl/apply", &r_cookie, Some(&r_csrf), Some(json!({ "ttl": 60, "zones": [{ "zone": "alice.example.test", "expectedZoneRevision": revision }] }))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn dns_ops_add_the_hostname_record_clean_up_and_publish_spf() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let alice_id = test_store(&fix).get_account("alice").unwrap().unwrap().id;
    seed_zone(&fix, "example.test", None, json!([]));
    seed_zone(
        &fix,
        "alice.example.test",
        Some(&alice_id),
        json!([
            { "id": "44444444-4444-4444-8444-444444444444", "zone": "alice.example.test", "name": "@", "type": "TXT", "ttl": 300, "content": "v=spf1 +a +mx ~all" }
        ]),
    );
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());

    let (st, out) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/dns-ops/hostname-a-record",
        &cookie,
        Some(&csrf),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let out = data(out);
    assert_eq!(out["zone"], "example.test");
    assert_eq!(out["ip"], "203.0.113.10");
    assert_eq!(out["created"], false);
    assert_eq!(out["verified"], true);
    let saved = saved_json(&fix, &paths::zone(Scope::Server, "example.test"));
    assert!(
        saved["records"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["name"] == "panel" && r["type"] == "A" && r["content"] == "203.0.113.10"),
        "{saved}"
    );
    assert!(agent_log(&fix).contains("GET /host/dns-ops/lookup?name=panel.example.test "));

    let (st, cleaned) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/dns-ops/cleanup",
        &cookie,
        Some(&csrf),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{cleaned}");
    assert!(agent_log(&fix).contains("POST /host/dns-ops/cleanup "));

    let (st, spf) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/dns-ops/mail-auth",
        &cookie,
        Some(&csrf),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{spf}");
    assert_eq!(data(spf)["job"]["detail"]["updated"], 1);
    let zone = saved_json(
        &fix,
        &paths::zone(Scope::Account("alice"), "alice.example.test"),
    );
    assert_eq!(
        zone["records"][0]["content"],
        "v=spf1 +a +mx +ip4:203.0.113.10 ~all"
    );
    let unowned = saved_json(&fix, &paths::zone(Scope::Server, "example.test"));
    assert!(
        !unowned.to_string().contains("spf1"),
        "server zones keep their own policy"
    );

    let (_, r_cookie, r_csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/dns-ops/cleanup",
        &r_cookie.unwrap(),
        Some(&r_csrf.unwrap()),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn system_resolvers_are_saved_by_revision_then_applied_by_the_agent() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());

    let (st, view) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/resolvers",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    let view = data(view);
    assert_eq!(view["resolvers"], Value::Null);
    let revision = view["revision"].as_str().unwrap().to_owned();

    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/server/resolvers",
        &cookie,
        Some(&csrf),
        Some(json!({ "resolvers": ["9.9.9.9", "9.9.9.9"], "expectedRevision": revision })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(saved_json(&fix, "server/ops-resolvers.json"), Value::Null);

    let (st, out) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/server/resolvers",
        &cookie,
        Some(&csrf),
        Some(json!({ "resolvers": ["9.9.9.9", "1.1.1.1"], "expectedRevision": revision })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let out = data(out);
    assert_eq!(out["applied"], true);
    assert_eq!(out["refused"], Value::Null);
    assert_eq!(out["resolvers"], json!(["9.9.9.9", "1.1.1.1"]));
    assert_eq!(
        saved_json(&fix, "server/ops-resolvers.json")["resolvers"],
        json!(["9.9.9.9", "1.1.1.1"])
    );
    assert!(agent_log(&fix).contains("POST /host/server/resolvers/apply "));

    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/server/resolvers",
        &cookie,
        Some(&csrf),
        Some(json!({ "resolvers": ["8.8.8.8", "1.1.1.1"], "expectedRevision": revision })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    let (_, r_cookie, r_csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/server/resolvers",
        &r_cookie.unwrap(),
        Some(&r_csrf.unwrap()),
        Some(json!({ "resolvers": ["8.8.8.8", "1.1.1.1"], "expectedRevision": out["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

/// A request from the management client at `client`, as the ingress reports it.
async fn request_from(
    router: &Router,
    method: Method,
    path: &str,
    cookie: &str,
    csrf: &str,
    client: &str,
    body: Value,
) -> (StatusCode, Value) {
    let origin = origin_for(EntryPoint::Xwhm);
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, origin.strip_prefix("https://").unwrap())
        .header(header::ORIGIN, origin)
        .header(header::COOKIE, cookie)
        .header("x-xpanel-ingress-secret", INGRESS_SECRET)
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-for", client)
        .header("x-csrf-token", csrf)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 256 * 1024).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn whm_network_settings_save_apply_and_refuse_resellers() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };
    let applies = || agent_log(&fix).matches("POST /state/apply ").count();

    // Panel TLS: the page reads { revision, saved, policy } and saves through the generation.
    let (st, tls) = call(Method::GET, "/api/server/panel-tls", None).await;
    assert_eq!(st, StatusCode::OK, "{tls}");
    assert_eq!(
        (tls["saved"].as_bool(), tls["policy"]["protocols"].clone()),
        (Some(false), json!(["TLSv1.2", "TLSv1.3"]))
    );
    let body = json!({ "protocols": ["TLSv1.3"], "ciphers": "HIGH:!aNULL", "expectedRevision": tls["revision"] });
    let (st, saved) = call(Method::PUT, "/api/server/panel-tls", Some(body.clone())).await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["policy"]["protocols"], json!(["TLSv1.3"]));
    assert_eq!(
        saved_json(&fix, "server/panel-tls.json"),
        json!({ "protocols": ["TLSv1.3"], "ciphers": "HIGH:!aNULL" })
    );
    assert_eq!(applies(), 1);
    let (st, res) = call(Method::PUT, "/api/server/panel-tls", Some(body)).await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "a stale revision is refused: {res}"
    );
    let (st, res) = call(
        Method::PUT,
        "/api/server/panel-tls",
        Some(json!({ "protocols": ["SSLv3"], "ciphers": "ALL", "expectedRevision": saved["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");

    // Remote service IPs: SMTP relays reach Postfix; nameservers are reported host-gated.
    let (st, res) = call(
        Method::PUT,
        "/api/server/remote-service-ips",
        Some(
            json!({ "smtp": ["198.51.100.7", "2001:db8::/32"], "nameservers": ["203.0.113.0/24"] }),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(
        res["lists"]["smtp"],
        json!(["198.51.100.7", "2001:db8::/32"])
    );
    assert_eq!(res["dns"]["reason"], "host_gated");
    assert_eq!(
        saved_json(&fix, "server/remote-service-ips.json")["nameservers"],
        json!(["203.0.113.0/24"])
    );
    assert_eq!(applies(), 2);

    // Server profile: review, then save; disabling web while accounts exist is refused.
    let (st, roles) = call(Method::GET, "/api/server/role-profile", None).await;
    assert_eq!(st, StatusCode::OK, "{roles}");
    assert_eq!(roles["state"]["profile"], "full");
    let (st, res) = call(
        Method::POST,
        "/api/server/role-profile/review",
        Some(json!({ "profile": "dns-only", "optional": [] })),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{res}");
    assert_eq!(res["details"]["reason"], "role_in_use", "{res}");
    let (st, res) = call(
        Method::PUT,
        "/api/server/role-profile",
        Some(json!({ "profile": "full", "optional": ["postgresql"], "expectedRevision": roles["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(
        res["changes"],
        json!([{ "role": "postgresql", "change": "enable" }])
    );
    assert_eq!(res["savedOnly"], res["changes"]);
    let (st, res) = call(
        Method::PUT,
        "/api/server/service-selection",
        Some(json!({ "dnsServer": "disabled", "ftpServer": "disabled", "expectedRevision": res["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(
        res["applied"],
        json!([{ "role": "dns", "change": "disable" }, { "role": "ftp", "change": "disable" }])
    );
    assert_eq!(
        saved_json(&fix, "server/service-roles.json")["ftpServer"],
        "disabled"
    );
    assert_eq!(applies(), 4);

    // Panel job schedule: weekday 7 is refused; the updater time is saved without an apply.
    let (st, sched) = call(Method::GET, "/api/server/maintenance-schedule", None).await;
    assert_eq!(
        (st, sched["updater"].as_str()),
        (StatusCode::OK, Some("30 3 * * *"))
    );
    let (st, res) = call(
        Method::PUT,
        "/api/server/maintenance-schedule",
        Some(json!({ "updater": "0 4 * * 7", "expectedRevision": sched["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    let (st, res) = call(
        Method::PUT,
        "/api/server/maintenance-schedule",
        Some(json!({ "updater": "*/30 4 * * 1", "expectedRevision": sched["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["moreThanDaily"]["updater"], true);
    assert_eq!(
        saved_json(&fix, "server/maintenance-schedule.json"),
        json!({ "updater": "*/30 4 * * 1" })
    );
    assert_eq!(applies(), 4);

    // Trusted proxies: the client may not trust itself; save, then apply against the host.
    let (st, view) = call(Method::GET, "/api/server/trusted-proxies", None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(
        (
            view["state"].as_str(),
            view["observation"]["state"].as_str()
        ),
        (Some("default"), Some("read"))
    );
    let policy = json!({ "cidrs": ["203.0.113.0/24"], "header": "X-Forwarded-For" });
    let put = json!({ "policy": policy, "expectedRevision": view["revision"] });
    let (st, res) = request_from(
        &router,
        Method::PUT,
        "/api/server/trusted-proxies",
        &cookie,
        &csrf,
        "203.0.113.9",
        put.clone(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    let (st, saved) = request_from(
        &router,
        Method::PUT,
        "/api/server/trusted-proxies",
        &cookie,
        &csrf,
        "198.51.100.9",
        put,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(
        (saved["state"].as_str(), saved["application"].as_str()),
        (Some("saved"), Some("saved_only"))
    );
    assert!(agent_log(&fix).contains("GET /host/addresses "));
    let apply = json!({
        "expectedRevision": saved["revision"],
        "expectedActiveRevision": saved["observation"]["active"]["revision"],
    });
    let (st, res) = request_from(
        &router,
        Method::POST,
        "/api/server/trusted-proxies/apply",
        &cookie,
        &csrf,
        "198.51.100.9",
        apply.clone(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["active"]["cidrs"], json!(["203.0.113.0/24"]));
    assert_eq!(
        saved_json(&fix, "server/trusted-proxies-active.json")["policy"],
        policy
    );
    assert_eq!(applies(), 5);
    let (st, res) = request_from(
        &router,
        Method::POST,
        "/api/server/trusted-proxies/apply",
        &cookie,
        &csrf,
        "198.51.100.9",
        apply,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "the active revision moved: {res}");
    let (_, view) = call(Method::GET, "/api/server/trusted-proxies", None).await;
    assert_eq!(view["application"], "applied");

    // Rebuild the IP pool: only hosting addresses bound on the host join it, once.
    let (st, res) = call(Method::POST, "/api/ips/rebuild", None).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let added: Vec<&str> = res["added"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["address"].as_str())
        .collect();
    assert_eq!(added, ["198.51.100.20"]);
    assert_eq!(res["added"][0]["role"], "dedicated");
    assert_eq!(applies(), 6);
    let (_, res) = call(Method::POST, "/api/ips/rebuild", None).await;
    assert_eq!(res["added"], json!([]));
    assert_eq!(applies(), 6);

    // Resellers reach none of it.
    let (_, rc, rcsrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (rc, rcsrf) = (rc.unwrap(), rcsrf.unwrap());
    for (method, path, body) in [
        (Method::PUT, "/api/server/panel-tls", json!({})),
        (
            Method::PUT,
            "/api/server/remote-service-ips",
            json!({ "smtp": [], "nameservers": [] }),
        ),
        (Method::PUT, "/api/server/service-selection", json!({})),
        (Method::POST, "/api/server/trusted-proxies/apply", json!({})),
        (Method::POST, "/api/ips/rebuild", json!({})),
    ] {
        let (st, _) = authed_request(
            &router,
            EntryPoint::Xwhm,
            method,
            path,
            &rc,
            Some(&rcsrf),
            Some(body),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{path}");
    }
    assert_eq!(applies(), 6);
}

#[tokio::test]
async fn whm_network_setting_refused_by_the_host_is_restored() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let sock_path = fix._sandbox.root.join("refusing-agent.sock");
    let listener = tokio::net::UnixListener::bind(&sock_path).expect("bind test unix socket");
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _ = read_request(&mut stream).await;
                let body = r#"{"code":"CONFIG_TEST_FAILED","detail":"nginx -t failed"}"#;
                let resp = format!(
                    "HTTP/1.1 422 X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    let mut cfg = fix.base_state.config.clone();
    cfg.agent_socket_path = sock_path.clone();
    let agent = Arc::new(
        AgentClient::new(sock_path, "phase4b-agent-token-32-bytes-minimum!".into())
            .unwrap()
            .with_strict_ownership(false),
    );
    let router = build_router(AppState::from_parts(
        cfg,
        Some(EntryPoint::Xwhm),
        fix.base_state.db.clone(),
        fix.base_state.store.clone(),
        agent,
        SERVER_SECRET.into(),
        Some(INGRESS_SECRET.into()),
    ));
    let (_, cookie, csrf, _) = login_portal(&router, EntryPoint::Xwhm, "root", TEST_PASSWORD).await;
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let (_, tls) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/panel-tls",
        &cookie,
        Some(&csrf),
        None,
    )
    .await;
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/server/panel-tls",
        &cookie,
        Some(&csrf),
        Some(json!({ "protocols": ["TLSv1.3"], "ciphers": "HIGH", "expectedRevision": tls["revision"] })),
    )
    .await;
    assert!(st.is_client_error() || st.is_server_error(), "{st} {res}");
    assert_eq!(res["code"], "CONFIG_TEST_FAILED", "{res}");
    assert_eq!(res["details"]["rolledBack"], true, "{res}");
    assert_eq!(saved_json(&fix, "server/panel-tls.json"), Value::Null);
}

#[tokio::test]
async fn mail_csv_import_previews_then_saves_without_passwords_reaching_the_log() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let csv = "email,password,quota\ninfo@alice.example.test,Import-Secret-77,200\nsales@alice.example.test,x@remote.test\nx@foreign.example.test,Import-Secret-77\nweak@alice.example.test,abc\n";
    let import = |dry: bool| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xpanel,
                Method::POST,
                "/api/mail/import-csv",
                cookie,
                Some(csrf),
                Some(json!({ "csv": csv, "dryRun": dry })),
            )
            .await
        }
    };
    let mailboxes = |fix: &TestFixture| {
        test_store(fix)
            .list_service_users(None)
            .unwrap()
            .into_iter()
            .filter(|u| u.login == "info@alice.example.test")
            .count()
    };
    let (st, preview) = import(true).await;
    let preview = data(preview);
    assert_eq!(st, StatusCode::OK, "{preview}");
    assert_eq!(preview["dryRun"], true);
    assert_eq!(preview["summary"]["mailboxesImported"], 1, "{preview}");
    assert_eq!(preview["summary"]["forwardersImported"], 1);
    let codes: Vec<&str> = preview["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["INVALID_ADDRESS", "WEAK_PASSWORD"]);
    assert_eq!(mailboxes(&fix), 0, "a preview saves nothing");
    assert_eq!(saved_mail(&fix, "forwarders"), json!([]));
    assert!(!agent_log(&fix).contains("/state/apply"));

    let (st, done) = import(false).await;
    let done = data(done);
    assert_eq!(st, StatusCode::OK, "{done}");
    assert_eq!(done["summary"]["mailboxesImported"], 1);
    assert_eq!(mailboxes(&fix), 1);
    let user = test_store(&fix)
        .list_stored_service_users(None)
        .unwrap()
        .into_iter()
        .find(|u| u.login == "info@alice.example.test")
        .unwrap();
    assert!(user.password_hash.starts_with("{SHA512-CRYPT}$6$"));
    assert_eq!(user.mailbox_quota_mb, Limit::Bounded(200));
    let fwd = saved_mail(&fix, "forwarders");
    assert_eq!(fwd[0]["sourceAddress"], "sales@alice.example.test", "{fwd}");
    assert_eq!(fwd[0]["destinations"][0], "x@remote.test");
    assert!(agent_log(&fix).contains("POST /state/apply "));
    assert!(!done.to_string().contains("Import-Secret-77"));
    assert!(!agent_log(&fix).contains("Import-Secret-77"));
    let (st, again) = import(false).await;
    let again = data(again);
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        again["summary"]["errorCount"], 4,
        "existing rows conflict: {again}"
    );

    // A reseller cannot import into an account it does not own.
    let xwhm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, rc, rcsrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let alice_id = test_store(&fix).get_account("alice").unwrap().unwrap().id;
    let (st, refused) = authed_request(
        &xwhm,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/mail/import-csv",
        &rc.unwrap(),
        Some(&rcsrf.unwrap()),
        Some(json!({ "csv": "a@alice.example.test,Import-Secret-77", "accountId": alice_id })),
    )
    .await;
    assert!(
        st == StatusCode::FORBIDDEN || st == StatusCode::NOT_FOUND,
        "{st} {refused}"
    );
}

#[tokio::test]
async fn reseller_email_reaches_the_host_once_per_reseller_and_is_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let (st, bad) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/resellers/email",
        &cookie,
        Some(&csrf),
        Some(json!({ "subject": "Hi\nBcc: x@y.z", "body": "text" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}");
    assert!(agent_log(&fix).is_empty());
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/resellers/email",
        &cookie,
        Some(&csrf),
        Some(json!({ "subject": "Maintenance", "body": "Tonight at 02:00 UTC." })),
    )
    .await;
    let res = data(res);
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["sent"], json!(["resellera"]));
    assert_eq!(res["failed"][0]["username"], "resellerb");
    let log = agent_log(&fix);
    assert!(log.starts_with("POST /host/resellers/email "), "{log}");
    assert!(log.contains(r#""to":"resellera@example.test""#), "{log}");
    assert!(log.contains(r#""to":"resellerb@example.test""#), "{log}");

    let (_, rc, rcsrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/resellers/email",
        &rc.unwrap(),
        Some(&rcsrf.unwrap()),
        Some(json!({ "subject": "x", "body": "y" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn account_calendars_and_collections_go_to_the_mailbox_dav_store() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let rev = "a".repeat(64);
    let calls: [(Method, &str, Option<Value>, &str); 5] = [
        (
            Method::POST,
            "/api/account/collaboration/calendars",
            Some(
                json!({ "mailbox": "info@alice.example.test", "name": "Team", "expectedRevision": rev }),
            ),
            "POST /mail/op/collaboration.calendars.create ",
        ),
        (
            Method::DELETE,
            "/api/account/collaboration/calendars/cal-1",
            Some(json!({ "mailbox": "info@alice.example.test", "expectedRevision": rev })),
            "POST /mail/op/collaboration.calendars.delete ",
        ),
        (
            Method::GET,
            "/api/account/mailx/collections",
            None,
            "POST /mail/op/collaboration.collections.get ",
        ),
        (
            Method::PUT,
            "/api/account/mailx/collections",
            Some(json!({ "mailbox": "info@alice.example.test", "expectedRevision": rev })),
            "POST /mail/op/collaboration.collections.put ",
        ),
        (
            Method::GET,
            "/api/account/collaboration",
            None,
            "POST /mail/op/collaboration.get ",
        ),
    ];
    for (method, path, body, line) in calls {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xpanel,
            method,
            path,
            &cookie,
            Some(&csrf),
            body,
        )
        .await;
        assert!(st.is_success(), "{path}: {st} {res}");
        let log = agent_log(&fix);
        let entry = log
            .lines()
            .find(|l| l.starts_with(line))
            .unwrap_or_else(|| panic!("{line} missing: {log}"));
        assert!(entry.contains(r#""accountId""#), "{entry}");
    }
    let log = agent_log(&fix);
    let delete = log
        .lines()
        .find(|l| l.contains("collaboration.calendars.delete"))
        .unwrap();
    assert!(
        delete.contains(r#""calendarId":"cal-1""#) && delete.contains("info@alice.example.test")
    );
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/account/mailx/collections?mailbox=x@foreign.example.test",
        &cookie,
        Some(&csrf),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "selectors are refused");
    // The owner routes are not served to the reseller portal.
    let xwhm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, rc, rcsrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, _) = authed_request(
        &xwhm,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/account/mailx/collections",
        &rc.unwrap(),
        Some(&rcsrf.unwrap()),
        None,
    )
    .await;
    assert!(st.is_client_error(), "{st}");
    assert_eq!(
        log.lines()
            .filter(|l| l.contains("/mail/op/collaboration."))
            .count(),
        5
    );
}

#[tokio::test]
async fn server_mail_policy_is_saved_under_its_revision_and_applied_for_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for (method, path) in [
        (Method::PUT, "/api/server/mailx/relay"),
        (Method::POST, "/api/server/mailx/apply"),
        (Method::PUT, "/api/server/mail-reports/send-limits"),
        (Method::PUT, "/api/server/system-mail"),
        (Method::POST, "/api/server/mail-quality/check"),
    ] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            method,
            path,
            &cookie,
            Some(&csrf),
            Some(json!({})),
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st} {res}"
        );
    }
    assert_eq!(agent_log(&fix), "", "nothing reached the host");

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let req = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };
    let (st, view) = req(Method::GET, "/api/server/mailx/relay", None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(
        (
            view["saved"].as_bool(),
            view["host"].as_str(),
            view["state"].as_str()
        ),
        (Some(false), Some("connected"), Some("applied"))
    );
    assert_eq!(view["policy"]["passwordSet"], false);
    let rev = view["revision"].as_str().unwrap().to_owned();

    let relay = json!({ "enabled": true, "host": "smtp.example.net", "port": 587, "username": "relay-user" });
    let (st, res) = req(
        Method::PUT,
        "/api/server/mailx/relay",
        Some(json!({ "policy": relay, "expectedRevision": rev, "password": null })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "a relay username needs a password: {res}"
    );
    let (st, saved) = req(
        Method::PUT,
        "/api/server/mailx/relay",
        Some(json!({ "policy": relay, "expectedRevision": rev, "password": "relay-secret-1" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(
        (
            saved["saved"].as_bool(),
            saved["policy"]["passwordSet"].as_bool()
        ),
        (Some(true), Some(true))
    );
    assert_eq!(saved["application"]["outcome"], "applied");
    assert!(
        !saved.to_string().contains("relay-secret-1"),
        "the password never leaves the server"
    );
    let file = saved_json(&fix, "server/mailx/relay.json");
    assert_eq!(
        (
            file["policy"]["host"].as_str(),
            file["secret"]["password"].as_str(),
            file["updatedBy"].as_str()
        ),
        (
            Some("smtp.example.net"),
            Some("relay-secret-1"),
            Some("root")
        )
    );
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(fix._sandbox.root.join("server/mailx/relay.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert_eq!(state_applies(&fix), 1);
    let (st, res) = req(
        Method::PUT,
        "/api/server/mailx/relay",
        Some(json!({ "policy": relay, "expectedRevision": rev, "password": null })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "a stale revision is refused: {res}"
    );

    let (st, res) = req(
        Method::PUT,
        "/api/server/mailx/country",
        Some(json!({ "policy": { "blocked": ["CN"] }, "expectedRevision": saved["revision"] })),
    )
    .await;
    assert_eq!(
        (st, res["reason"].as_str()),
        (StatusCode::CONFLICT, Some("host_gated")),
        "no country database: {res}"
    );
    let (st, res) = req(Method::PUT, "/api/server/mailx/routing", Some(json!({ "policy": { "domains": [{ "domain": "elsewhere.example.net", "mode": "remote" }] }, "expectedRevision": "0".repeat(64) }))).await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "only hosted domains are routed: {res}"
    );

    let (st, preview) = req(Method::POST, "/api/server/mailx/server/preview", Some(json!({ "policy": { "postfix": { "message_size_limit": "52428800" }, "dovecot": {}, "rbl": null, "certificates": { "smtp": null, "submission": null, "imap": null } }, "expectedRevision": view_revision(&router, &cookie, "server").await }))).await;
    assert_eq!(st, StatusCode::OK, "{preview}");
    assert!(
        preview["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["key"] == "message_size_limit"),
        "{preview}"
    );

    let composite = saved["compositeRevision"].as_str().unwrap().to_owned();
    let (st, res) = req(
        Method::POST,
        "/api/server/mailx/apply",
        Some(json!({ "expectedRevision": "0".repeat(64) })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    let (st, res) = req(
        Method::POST,
        "/api/server/mailx/apply",
        Some(json!({ "expectedRevision": composite })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["application"]["outcome"], "applied");
    assert_eq!(state_applies(&fix), 2);

    let (st, limits) = req(Method::GET, "/api/server/mail-reports/send-limits", None).await;
    assert_eq!(
        (st, limits),
        (
            StatusCode::OK,
            json!({ "domainHourlyLimit": 0, "deferFailPercent": 0, "deferFailMinimum": 5 })
        )
    );
    let next = json!({ "domainHourlyLimit": 300, "deferFailPercent": 40, "deferFailMinimum": 10 });
    let (st, res) = req(
        Method::PUT,
        "/api/server/mail-reports/send-limits",
        Some(json!({ "domainHourlyLimit": 300, "deferFailPercent": 140, "deferFailMinimum": 10 })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    let (st, res) = req(
        Method::PUT,
        "/api/server/mail-reports/send-limits",
        Some(next.clone()),
    )
    .await;
    assert_eq!((st, &res), (StatusCode::OK, &next));
    assert_eq!(saved_json(&fix, "server/mailx/send-limits.json"), next);

    let (st, sys) = req(Method::GET, "/api/server/system-mail", None).await;
    assert_eq!(st, StatusCode::OK, "{sys}");
    let forwards = json!({ "root": "admin@example.net", "nobody": "root", "xpanel": "alice" });
    let (st, res) = req(Method::PUT, "/api/server/system-mail", Some(json!({ "forwards": { "root": "nobody-here", "nobody": null, "xpanel": null }, "expectedRevision": sys["revision"] }))).await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "a local forward names an account: {res}"
    );
    let (st, res) = req(
        Method::PUT,
        "/api/server/system-mail",
        Some(json!({ "forwards": forwards, "expectedRevision": sys["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["forwards"], forwards);
    assert_eq!(saved_json(&fix, "server/system-mail.json"), forwards);
    assert_eq!(
        state_applies(&fix),
        3,
        "/etc/aliases is rendered by the generation"
    );

    let (st, quality) = req(Method::GET, "/api/server/mail-quality", None).await;
    assert_eq!(st, StatusCode::OK, "{quality}");
    assert_eq!(quality["maxCheck"], 50);
    assert!(
        quality["domains"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["domain"] == "alice.example.test" && d["account"] == "alice"),
        "{quality}"
    );
    let (st, res) = req(
        Method::POST,
        "/api/server/mail-quality/check",
        Some(json!({ "domains": ["elsewhere.example.net"] })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    let (st, res) = req(
        Method::POST,
        "/api/server/mail-quality/check",
        Some(json!({ "domains": ["alice.example.test"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let log = agent_log(&fix);
    let check = log
        .lines()
        .find(|l| l.starts_with("POST /host/mail-quality/check "))
        .expect("check reached the host");
    assert!(
        check.contains(r#""domain":"alice.example.test""#) && check.contains(r#""sending":["#),
        "{check}"
    );
}

async fn view_revision(router: &Router, cookie: &str, section: &str) -> String {
    let (_, view) = authed_request(
        router,
        EntryPoint::Xwhm,
        Method::GET,
        &format!("/api/server/mailx/{section}"),
        cookie,
        None,
        None,
    )
    .await;
    view["revision"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn email_authentication_repair_publishes_dkim_spf_and_dmarc_for_owned_zones_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/dns/email-auth/batch",
        &cookie,
        Some(&csrf),
        Some(json!({ "domains": ["foreign.example.test"] })),
    )
    .await;
    assert!(
        matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{st} {res}"
    );
    assert!(
        !agent_log(&fix).contains("dkim-public"),
        "no key is read for a foreign domain"
    );

    let (st, res) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/dns/email-auth/batch",
        &cookie,
        Some(&csrf),
        Some(json!({ "domains": ["alice.example.test"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert!(agent_log(&fix).contains("GET /host/dkim-public?domain=alice.example.test "));
    let item = &res["provisioned"][0];
    assert_eq!(
        item["dmarc"],
        "v=DMARC1; p=quarantine; rua=mailto:postmaster@alice.example.test"
    );
    assert!(
        item["dkim"]
            .as_str()
            .unwrap()
            .starts_with("v=DKIM1; k=rsa; p=MIIB"),
        "{item}"
    );
    let zone = fix
        .base_state
        .store
        .get_zone("alice.example.test")
        .unwrap()
        .unwrap();
    let txt = |name: &str| {
        zone.records
            .iter()
            .filter(|r| r.name == name && r.r#type == xpanel_state::DnsRecordType::Txt)
            .count()
    };
    assert_eq!((txt("xpanel._domainkey"), txt("_dmarc")), (1, 1));
    let spf = zone
        .records
        .iter()
        .filter(|r| r.content.starts_with("v=spf1"))
        .count();
    assert_eq!(spf, 1, "one SPF record at the apex");

    let (st, res) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/dns/email-auth/batch",
        &cookie,
        Some(&csrf),
        Some(json!({ "domains": ["alice.example.test"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let again = fix
        .base_state
        .store
        .get_zone("alice.example.test")
        .unwrap()
        .unwrap();
    assert_eq!(
        again.records.len(),
        zone.records.len(),
        "a repeat repair replaces, never duplicates"
    );
}

/// Logs in to WHM and answers the session cookie and CSRF token.
async fn whm_login(router: &axum::Router, user: &str) -> (String, String) {
    let (st, cookie, csrf, _) = login_portal(router, EntryPoint::Xwhm, user, TEST_PASSWORD).await;
    assert_eq!(st, StatusCode::OK, "{user} logs in");
    (cookie.unwrap(), csrf.unwrap())
}

#[tokio::test]
async fn account_creation_honours_mail_auth_ip_assignment_contact_and_password_flags() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (cookie, csrf) = whm_login(&router, "root").await;
    let create = |extra: Value| {
        let mut body = json!({
            "username": "flagged",
            "primaryDomain": "flagged.example.test",
            "planId": fix.global_plan_id,
            "password": TEST_PASSWORD,
        });
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        body
    };
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/accounts",
        &cookie,
        Some(&csrf),
        Some(create(json!({ "spf": 0, "dkim": 1, "dmarc": 1 }))),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    assert_eq!(res["details"]["reason"], "dmarc_requires_spf_dkim", "{res}");
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/accounts",
        &cookie,
        Some(&csrf),
        Some(create(json!({ "ipAssignment": "dedicated:auto" }))),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "the plan grants no dedicated IP: {res}"
    );
    assert!(test_store(&fix).get_account("flagged").unwrap().is_none());

    // A reseller's account gets the reseller's shared IPv4 and nameservers.
    let (rb_cookie, rb_csrf) = whm_login(&router, "resellerb").await;
    let mut body = create(json!({
        "spf": 0, "dkim": 1, "dmarc": 0,
        "ipAssignment": "shared",
        "forcePasswordChange": true,
    }));
    body["planId"] = json!(fix.reseller_b_plan_id);
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/accounts",
        &rb_cookie,
        Some(&rb_csrf),
        Some(body),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{res}");
    let stored = test_store(&fix).get_account("flagged").unwrap().unwrap();
    assert_eq!(stored.contact_email, "flagged@flagged.example.test");
    assert_eq!(stored.ipv4, "203.0.113.10");
    let zone = test_store(&fix)
        .get_zone("flagged.example.test")
        .unwrap()
        .expect("zone saved");
    let contents: Vec<&str> = zone.records.iter().map(|r| r.content.as_str()).collect();
    assert!(
        !contents
            .iter()
            .any(|c| c.contains("v=spf1") || c.contains("v=DMARC1")),
        "{contents:?}"
    );
    assert!(
        zone.records
            .iter()
            .any(|r| serde_json::to_value(r.r#type).unwrap() == "MX"),
        "mail records stay"
    );
    let principal = xpanel_db::repos::principals::find_principal_by_username(
        fix.base_state.db.as_ref().unwrap(),
        "flagged",
    )
    .unwrap()
    .expect("principal");
    assert!(principal.force_password_change);
}

#[tokio::test]
async fn bulk_termination_runs_each_account_through_its_own_checks() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (cookie, csrf) = whm_login(&router, "root").await;
    let mut created = Vec::new();
    for name in ["bulkc", "bulkd"] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            Method::POST,
            "/api/accounts",
            &cookie,
            Some(&csrf),
            Some(json!({
                "username": name,
                "primaryDomain": format!("{name}.example.test"),
                "planId": fix.global_plan_id,
                "password": TEST_PASSWORD,
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "{res}");
        created.push(res["account"]["id"].as_str().unwrap().to_owned());
    }
    let alice = test_store(&fix).get_account("alice").unwrap().unwrap().id;
    let bob = test_store(&fix).get_account("bob").unwrap().unwrap().id;
    let body = json!({ "accounts": [
        { "id": created[0], "confirmUsername": "bulkc" },
        { "id": bob, "confirmUsername": "not-bob" },
        { "id": alice, "confirmUsername": "alice" },
        { "id": created[1], "confirmUsername": "bulkd" },
    ] });

    let (ra_cookie, ra_csrf) = whm_login(&router, "resellera").await;
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::DELETE,
        "/api/accounts/bulk-actions",
        &ra_cookie,
        Some(&ra_csrf),
        Some(body.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(
        res["summary"],
        json!({ "applied": 0, "refused": 4, "reviewRequired": 0, "notAttempted": 0 })
    );
    assert_eq!(res["results"][0]["code"], "FORBIDDEN");
    assert!(
        !agent_log(&fix).contains("/cleanup "),
        "a reseller reaches no other owner's account"
    );

    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::DELETE,
        "/api/accounts/bulk-actions",
        &cookie,
        Some(&csrf),
        Some(body),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["action"], "terminate");
    assert_eq!(res["status"], "stopped", "{res}");
    let outcomes: Vec<&str> = res["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["outcome"].as_str().unwrap())
        .collect();
    assert_eq!(
        outcomes,
        ["applied", "refused", "review-required", "not-attempted"],
        "a failed host cleanup stops the run: {res}"
    );
    let store = test_store(&fix);
    assert!(store.get_account_by_id(&created[0]).unwrap().is_none());
    assert!(store.get_account_by_id(&bob).unwrap().is_some());
    assert!(store.get_account_by_id(&created[1]).unwrap().is_some());
    let log = agent_log(&fix);
    assert!(log.contains("POST /host/accounts/bulkc/cleanup "), "{log}");
    assert!(!log.contains("/host/accounts/bob/"), "{log}");
    assert!(!log.contains("/host/accounts/bulkd/"), "{log}");

    let too_many: Vec<Value> = (0..26)
        .map(
            |i| json!({ "id": format!("00000000-0000-4000-8000-{i:012}"), "confirmUsername": "x" }),
        )
        .collect();
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::DELETE,
        "/api/accounts/bulk-actions",
        &cookie,
        Some(&csrf),
        Some(json!({ "accounts": too_many })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn enhancements_are_defined_by_root_and_assigned_by_resellers_within_their_limits() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (rb_cookie, rb_csrf) = whm_login(&router, "resellerb").await;
    let mut ids = Vec::new();
    for name in ["enha", "enhb"] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            Method::POST,
            "/api/accounts",
            &rb_cookie,
            Some(&rb_csrf),
            Some(json!({
                "username": name,
                "primaryDomain": format!("{name}.example.test"),
                "planId": fix.reseller_b_plan_id,
                "password": TEST_PASSWORD,
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "{res}");
        ids.push(res["account"]["id"].as_str().unwrap().to_owned());
    }

    let (ra_cookie, ra_csrf) = whm_login(&router, "resellera").await;
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/server/account-enhancements",
        &ra_cookie,
        Some(&ra_csrf),
        Some(json!({})),
    )
    .await;
    assert!(matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND));

    let (cookie, csrf) = whm_login(&router, "root").await;
    let (st, view) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/account-enhancements",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["state"], "default");
    let account = view["directory"]["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["username"] == "enha")
        .cloned()
        .unwrap();
    assert_eq!(account["planId"], fix.reseller_b_plan_id.as_str());
    let document = json!({
        "definitions": [
            { "id": "backup", "label": "Offsite backup", "kind": "flag", "min": null, "max": null },
            { "id": "sites", "label": "Sites", "kind": "limit", "min": 1, "max": 10 },
        ],
        "planAssignments": { fix.global_plan_id.clone(): { "sites": 2 } },
        "accountAssignments": {},
        "resellerLimits": { fix.reseller_b_id.clone(): { "backup": 1 } },
    });
    let mut put = document.clone();
    put["expectedRevision"] = view["revision"].clone();
    let (st, saved) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/server/account-enhancements",
        &cookie,
        Some(&csrf),
        Some(put.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["state"], "saved");
    assert_eq!(saved_json(&fix, "server/enhancements.json"), document);
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/server/account-enhancements",
        &cookie,
        Some(&csrf),
        Some(put),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "a stale revision is refused");

    let (st, own) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/accounts/enhancements",
        &rb_cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{own}");
    assert_eq!(own["definitions"].as_array().unwrap().len(), 1);
    let assign = |id: &str, enhancement: &str, rev: &Value| {
        (
            format!("/api/accounts/{id}/enhancements"),
            json!({ "enhancement": enhancement, "value": true, "expectedRevision": rev }),
        )
    };
    let alice = test_store(&fix).get_account("alice").unwrap().unwrap().id;
    let (path, body) = assign(&alice, "backup", &own["revision"]);
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        &path,
        &rb_cookie,
        Some(&rb_csrf),
        Some(body),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "another owner's account");
    let (path, body) = assign(&ids[0], "sites", &own["revision"]);
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        &path,
        &rb_cookie,
        Some(&rb_csrf),
        Some(body),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{res}");
    assert_eq!(res["details"]["reason"], "enhancement_not_granted");
    let (path, body) = assign(&ids[0], "backup", &own["revision"]);
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        &path,
        &rb_cookie,
        Some(&rb_csrf),
        Some(body),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["values"], json!({ "backup": true }));
    assert_eq!(
        saved_json(&fix, "server/enhancements.json")["accountAssignments"][&ids[0]],
        json!({ "backup": true })
    );
    let (path, body) = assign(&ids[1], "backup", &res["revision"]);
    let (_, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        &path,
        &rb_cookie,
        Some(&rb_csrf),
        Some(body),
    )
    .await;
    assert_eq!(
        res["code"], "LIMIT_EXCEEDED",
        "the reseller's limit is 1: {res}"
    );
    assert!(
        !agent_log(&fix).contains("enhancement"),
        "enhancements stay panel data"
    );
}

#[tokio::test]
async fn skeleton_files_are_saved_per_owner_and_copied_into_new_accounts() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (cookie, csrf) = whm_login(&router, "root").await;
    let (st, view) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/accounts/skeleton",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["files"], json!([]));
    let file = |path: &str, rev: &Value| json!({ "path": path, "contentBase64": "PGgxPkhpPC9oMT4=", "expectedRevision": rev });
    for bad in [
        "public_html/../../etc/passwd",
        "mail/x",
        "public_html/.htaccess",
    ] {
        let (st, _) = authed_request(
            &router,
            EntryPoint::Xwhm,
            Method::PUT,
            "/api/accounts/skeleton/file",
            &cookie,
            Some(&csrf),
            Some(file(bad, &view["revision"])),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}");
    }
    let (st, saved) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/accounts/skeleton/file",
        &cookie,
        Some(&csrf),
        Some(file("public_html/assets/index.html", &view["revision"])),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(
        saved["files"],
        json!([{ "path": "public_html/assets/index.html", "bytes": 11 }])
    );
    assert_eq!(
        saved_json(&fix, "server/accounts/skeletons/root.json")["files"][0]["contentBase64"],
        "PGgxPkhpPC9oMT4="
    );
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/accounts/skeleton/file",
        &cookie,
        Some(&csrf),
        Some(file("public_html/other.html", &view["revision"])),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "a stale revision is refused");

    let (rb_cookie, rb_csrf) = whm_login(&router, "resellerb").await;
    let (st, own) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/accounts/skeleton",
        &rb_cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        own["files"],
        json!([]),
        "a reseller sees only its own skeleton"
    );
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/accounts",
        &rb_cookie,
        Some(&rb_csrf),
        Some(json!({
            "username": "skelb",
            "primaryDomain": "skelb.example.test",
            "planId": fix.reseller_b_plan_id,
            "password": TEST_PASSWORD,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{res}");
    assert!(
        !agent_log(&fix).contains("/accounts/skelb/files"),
        "root's skeleton is not the reseller's"
    );

    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/accounts",
        &cookie,
        Some(&csrf),
        Some(json!({
            "username": "skelroot",
            "primaryDomain": "skelroot.example.test",
            "planId": fix.global_plan_id,
            "password": TEST_PASSWORD,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{res}");
    assert_eq!(res["skeleton"], json!({ "copied": 1, "failed": [] }));
    let log = agent_log(&fix);
    let copies: Vec<&str> = log
        .lines()
        .filter(|l| l.starts_with("POST /accounts/skelroot/files "))
        .map(|l| l.split_once(' ').unwrap().1)
        .collect();
    assert_eq!(copies.len(), 2, "{copies:?}");
    // Folders 0750 and files 0640, written as the account by the confined file helper.
    assert!(copies[0].contains(r#""mode":488"#), "{copies:?}");
    assert!(copies[1].contains(r#""mode":416"#), "{copies:?}");
    assert!(
        copies[0].contains(r#""op":"mkdir""#)
            && copies[0].contains(r#""path":"public_html/assets""#)
    );
    assert!(
        copies[1].contains(r#""op":"put-bytes""#) && copies[1].contains(r#""overwrite":false"#)
    );

    let (st, gone) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::DELETE,
        "/api/accounts/skeleton/file",
        &cookie,
        Some(&csrf),
        Some(json!({ "path": "public_html/assets/index.html", "expectedRevision": saved["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{gone}");
    assert_eq!(gone["files"], json!([]));
}

#[tokio::test]
async fn announcement_email_is_reviewed_then_sent_by_the_host_for_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let message = json!({
        "fromName": "Hosting Team",
        "fromAddress": "support@example.test",
        "subject": "Maintenance tonight",
        "body": "The servers restart at 22:00 UTC.",
    });
    let (cookie, csrf) = whm_login(&router, "resellera").await;
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/announcements/email",
        &cookie,
        Some(&csrf),
        Some(message.clone()),
    )
    .await;
    assert!(matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND));

    let (cookie, csrf) = whm_login(&router, "root").await;
    let (st, review) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/announcements/email",
        &cookie,
        Some(&csrf),
        Some(message.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{review}");
    assert_eq!(review["recipients"], 2, "{review}");
    assert_eq!(
        review["sample"][0],
        json!({ "username": "alice", "address": "alice@example.test" })
    );
    assert_eq!(agent_log(&fix), "", "a review sends nothing");

    let mut stale = message.clone();
    stale["confirm"] = json!("0".repeat(64));
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/announcements/email",
        &cookie,
        Some(&csrf),
        Some(stale),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    assert_eq!(res["details"]["reason"], "review_stale");

    let mut send = message;
    send["confirm"] = review["review"].clone();
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/announcements/email",
        &cookie,
        Some(&csrf),
        Some(send),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["sent"][0]["username"], "alice");
    assert_eq!(res["failed"][0]["username"], "bob");
    let log = agent_log(&fix);
    assert!(log.starts_with("POST /host/announcements/email "), "{log}");
    assert!(
        log.contains(r#""email":"bob@example.test""#)
            && log.contains(r#""fromName":"Hosting Team""#),
        "{log}"
    );
}

#[tokio::test]
async fn cloudflare_zone_reads_the_linked_zone_through_the_agent() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, _, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let cookie = cookie.unwrap();
    let (st, body) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/account/sec/cloudflare/zone?domain=alice.example.test",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(
        agent_log(&fix).contains("GET /accounts/alice/cloudflare/zone?domain=alice.example.test "),
        "{}",
        agent_log(&fix)
    );
    // A second selector or a malformed name never reaches the agent.
    let before = agent_log(&fix).lines().count();
    for bad in [
        "/api/account/sec/cloudflare/zone?domain=a.test&domain=b.test",
        "/api/account/sec/cloudflare/zone?domain=a%20b.test",
        "/api/account/sec/cloudflare/zone",
    ] {
        let (st, body) = authed_request(
            &router,
            EntryPoint::Xpanel,
            Method::GET,
            bad,
            &cookie,
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad} {body}");
    }
    assert_eq!(agent_log(&fix).lines().count(), before);
}

#[tokio::test]
async fn proxy_projects_are_saved_with_checked_targets_and_rolled_back_when_apply_fails() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let alice = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let bob = fix.base_state.store.get_account("bob").unwrap().unwrap();
    let call = |method: Method, path: String, payload: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            let (st, b) = authed_request(
                &router,
                EntryPoint::Xpanel,
                method,
                &path,
                &cookie,
                Some(&csrf),
                payload,
            )
            .await;
            (st, data(b))
        }
    };
    let root = || "/api/account/proxy-projects".to_owned();
    let rel = xpanel_state::paths::account_setting(
        &alice.username,
        xpanel_state::paths::AccountSetting::EdgeProxyProjects,
    );

    let (st, view) = call(Method::GET, root(), None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["state"], json!("default"));
    assert_eq!(view["projects"], json!([]));
    assert_eq!(view["limit"], json!(32));
    assert_eq!(view["runtimePorts"], json!([4000, 4100]));
    assert_eq!(view["context"]["username"], json!("alice"));
    let r0 = view["revision"].clone();

    // SSRF: every refused target answers a field error and saves nothing.
    let applies_before = state_applies(&fix);
    for (target, code) in [
        ("http://127.0.0.1:3000", "loopback"),
        ("http://127.0.0.1:5000", "loopback"),
        ("http://10.0.0.5:8081", "private_address"),
        ("http://169.254.169.254", "forbidden_range"),
        ("http://198.51.100.7:2083", "panel_port"),
        ("http://198.51.100.7:8080", "panel_port"),
        ("http://203.0.113.10:8081", "own_address"),
        ("http://198.51.100.7:8081/path", "invalid"),
    ] {
        let (st, body) = call(
            Method::POST,
            root(),
            Some(json!({ "expectedRevision": r0, "name": "App", "domains": ["app.example.net"], "target": target })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{target} {body}");
        assert_eq!(
            body["details"]["fields"][0]["field"],
            json!("target"),
            "{body}"
        );
        assert_eq!(
            body["details"]["fields"][0]["code"],
            json!(code),
            "{target} {body}"
        );
        assert_eq!(body["details"]["reason"], json!("INVALID_TARGET"));
        assert_eq!(body["details"]["stateChanged"], json!(false));
    }
    assert_eq!(saved_json(&fix, &rel), Value::Null);
    assert_eq!(state_applies(&fix), applies_before);

    let (st, created) = call(
        Method::POST,
        root(),
        Some(json!({
            "expectedRevision": r0, "name": "App", "domains": ["App.Example.net"], "path": "/",
            "target": "http://198.51.100.7:8081", "hostHeader": "upstream", "websocket": false,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    assert_eq!(state_applies(&fix), applies_before + 1);
    assert_eq!(created["state"], json!("saved"));
    assert_eq!(created["reconcile"]["status"], json!("applied"));
    let id = created["project"]["id"].as_str().unwrap().to_owned();
    let saved = saved_json(&fix, &rel);
    assert_eq!(saved["rulesVersion"], json!(1));
    let project = &saved["projects"][0];
    assert_eq!(project["accountId"], json!(alice.id));
    assert_eq!(project["domains"], json!(["app.example.net"]));
    assert_eq!(project["cache"], json!(true));
    assert_eq!(project["gzip"], json!(true));
    assert_eq!(
        project["ssl"],
        json!({ "enabled": false, "certificateId": null })
    );
    assert_eq!(
        project["rules"][0]["target"],
        json!("http://198.51.100.7:8081")
    );
    assert_eq!(project["rules"][0]["hostHeader"], json!("upstream"));
    assert_eq!(project["rules"][0]["websocket"], json!(false));
    assert!(project["rules"][0].get("pinnedAddress").is_none());
    assert_eq!(created["projects"][0], *project);
    let r1 = created["revision"].clone();
    assert_ne!(r1, r0);

    // A stale revision, a website's name and another account's project name change nothing.
    let (st, body) = call(
        Method::POST,
        root(),
        Some(json!({ "expectedRevision": r0, "name": "B", "domains": ["b.example.net"], "target": "http://198.51.100.7:8081" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    for (domain, code) in [
        ("alice.example.test", "duplicate"),
        ("www.alice.example.test", "duplicate"),
        ("foreign.example.test", "domain_taken"),
        ("app.example.net", "duplicate"),
    ] {
        let (st, body) = call(
            Method::POST,
            root(),
            Some(json!({ "expectedRevision": r1, "name": "B", "domains": [domain], "target": "http://198.51.100.7:8081" })),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT, "{domain} {body}");
        assert_eq!(
            body["details"]["fields"][0]["code"],
            json!(code),
            "{domain} {body}"
        );
    }
    let bob_rel = xpanel_state::paths::account_setting(
        &bob.username,
        xpanel_state::paths::AccountSetting::EdgeProxyProjects,
    );
    let bob_project = json!({ "rulesVersion": 1, "updatedAt": "2026-12-16T10:00:00.000Z", "projects": [{
        "id": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1", "accountId": bob.id, "name": "Shop",
        "domains": ["shop.example.net"], "note": "", "ssl": { "enabled": false, "certificateId": null },
        "cache": true, "gzip": true,
        "rules": [{ "id": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb1", "path": "/", "target": "http://198.51.100.9", "websocket": true, "hostHeader": "client", "headers": [] }],
        "createdAt": "2026-12-16T10:00:00.000Z", "updatedAt": "2026-12-16T10:00:00.000Z"
    }] });
    fs::create_dir_all(fix._sandbox.root.join(&bob_rel).parent().unwrap()).unwrap();
    fs::write(fix._sandbox.root.join(&bob_rel), bob_project.to_string()).unwrap();
    let (st, body) = call(
        Method::POST,
        root(),
        Some(json!({ "expectedRevision": r1, "name": "B", "domains": ["shop.example.net"], "target": "http://198.51.100.7:8081" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["details"]["fields"][0]["code"], json!("domain_taken"));
    assert_eq!(saved_json(&fix, &rel), saved);

    // Rules: added with a normalised path, the last one is kept.
    let rules = format!("/api/account/proxy-projects/{id}/rules");
    let (st, added) = call(
        Method::POST,
        rules.clone(),
        Some(json!({ "expectedRevision": r1, "path": "/api/", "target": "https://198.51.100.8:9443" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{added}");
    assert_eq!(added["project"]["rules"][1]["path"], json!("/api"));
    assert_eq!(
        saved_json(&fix, &rel)["projects"][0]["rules"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let (st, removed) = call(
        Method::DELETE,
        rules.clone(),
        Some(json!({ "expectedRevision": added["revision"], "path": "/api" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{removed}");
    let (st, body) = call(
        Method::DELETE,
        rules.clone(),
        Some(json!({ "expectedRevision": removed["revision"], "path": "/" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["details"]["reason"], json!("LAST_PROXY_RULE"));

    let item = format!("/api/account/proxy-projects/{id}");
    let (st, put) = call(
        Method::PUT,
        item.clone(),
        Some(json!({ "expectedRevision": removed["revision"], "name": "App site", "cache": false, "ssl": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{put}");
    let saved = saved_json(&fix, &rel);
    assert_eq!(saved["projects"][0]["name"], json!("App site"));
    assert_eq!(saved["projects"][0]["cache"], json!(false));
    assert_eq!(saved["projects"][0]["ssl"]["enabled"], json!(true));
    let (st, one) = call(Method::GET, item.clone(), None).await;
    assert_eq!(st, StatusCode::OK, "{one}");
    assert_eq!(one["project"]["id"], json!(id));
    assert_eq!(one["revision"], put["revision"]);

    // RBAC: the server administrator has no hosting account here.
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (st, body) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::PUT,
        &item,
        &rc.unwrap(),
        rx.as_deref(),
        Some(json!({ "expectedRevision": put["revision"], "name": "Root" })),
    )
    .await;
    assert!(st.is_client_error(), "{st} {body}");
    assert_eq!(saved_json(&fix, &rel), saved);

    // The host refuses the change: the saved record goes back to what it was.
    let sock_path = fix._sandbox.root.join("proxy-apply-fail.sock");
    let listener = tokio::net::UnixListener::bind(&sock_path).expect("bind failing agent");
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _ = read_request(&mut stream).await;
                let body = r#"{"code":"CONFIG_TEST_FAILED","detail":"nginx -t failed"}"#;
                let resp = format!(
                    "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    let mut cfg = fix.base_state.config.clone();
    cfg.agent_socket_path = sock_path.clone();
    let failing = build_router(AppState::from_parts(
        cfg,
        Some(EntryPoint::Xpanel),
        fix.base_state.db.clone(),
        fix.base_state.store.clone(),
        Arc::new(
            AgentClient::new(sock_path, "phase4b-agent-token-32-bytes-minimum!".into())
                .unwrap()
                .with_strict_ownership(false),
        ),
        SERVER_SECRET.into(),
        Some(INGRESS_SECRET.into()),
    ));
    let (st, body) = authed_request(
        &failing,
        EntryPoint::Xpanel,
        Method::PUT,
        &item,
        &cookie,
        Some(&csrf),
        Some(json!({ "expectedRevision": put["revision"], "name": "Broken" })),
    )
    .await;
    assert!(!st.is_success(), "{st} {body}");
    assert_eq!(body["details"]["stateChanged"], json!(false), "{body}");
    assert_eq!(saved_json(&fix, &rel), saved, "the previous record is back");

    // The running project port the agent reports is reachable on loopback.
    let (st, local) = call(
        Method::POST,
        format!("{item}/rules"),
        Some(json!({ "expectedRevision": put["revision"], "path": "/local", "target": "http://127.0.0.1:4000" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{local}");
    assert!(agent_log(&fix).contains("GET /accounts/alice/runtime "));

    let (st, gone) = call(
        Method::DELETE,
        item,
        Some(json!({ "expectedRevision": local["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{gone}");
    assert_eq!(gone["projects"], json!([]));
    assert_eq!(saved_json(&fix, &rel)["projects"], json!([]));
}

#[tokio::test]
async fn mail_marketing_and_outbound_holds_are_root_only_saved_and_reach_the_host() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let marketing = "server/mail/marketing.json";
    let usage = "server/mail/outbound-usage.json";
    let holds = json!({
        "version": 1, "cursor": null, "hour": null, "day": null,
        "mailboxes": { "news@alice.example.test": { "hourly": 150, "daily": 150 } },
        "domains": {},
        "accounts": { "alice": { "hourly": 400, "daily": 400 } },
        "holds": [
            { "key": "news@alice.example.test", "scope": "mailbox", "window": "hourly", "count": 150, "limit": 100, "at": "2026-12-16T00:00:00.000Z" },
            { "key": "alice", "scope": "account", "window": "hourly", "count": 400, "limit": 300, "at": "2026-12-16T00:00:00.000Z" },
        ],
    });
    let path = fix._sandbox.root.join(usage);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, holds.to_string()).unwrap();

    // A reseller reaches none of it.
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for (method, path, body) in [
        (Method::GET, "/api/server/mail/marketing", None),
        (
            Method::POST,
            "/api/server/mail/marketing/groups/add",
            Some(json!({ "expectedRevision": "x", "name": "News" })),
        ),
        (
            Method::POST,
            "/api/server/mail/outbound/holds/release",
            Some(json!({ "key": "alice" })),
        ),
    ] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            method,
            path,
            &cookie,
            Some(&csrf),
            body,
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st} {res}"
        );
    }
    assert_eq!(saved_json(&fix, marketing), Value::Null);
    assert_eq!(saved_json(&fix, usage), holds);
    assert!(!agent_log(&fix).contains("/host/mail/queue/held"));

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: String, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                &path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };
    let op = |name: &str, mut body: Value, revision: &Value| {
        body["expectedRevision"] = revision.clone();
        call(
            Method::POST,
            format!("/api/server/mail/marketing/{name}"),
            Some(body),
        )
    };

    let (st, view) = call(Method::GET, "/api/server/mail/marketing".into(), None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["groups"], json!([]));
    let r0 = view["revision"].clone();
    let (st, view) = op("groups/add", json!({ "name": "News" }), &r0).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["groups"][0]["name"], "News");
    assert_eq!(saved_json(&fix, marketing)["groups"][0]["name"], "News");
    let (st, res) = op("groups/add", json!({ "name": "Other" }), &r0).await;
    assert_eq!(
        (st, res["code"].as_str()),
        (StatusCode::CONFLICT, Some("CONFLICT")),
        "{res}"
    );

    let (st, view) = op(
        "subscribers/import",
        json!({ "group": "News", "addresses": "A@Live.test\nb@gone.test" }),
        &view["revision"],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["subscribersTotal"], 2);
    assert_eq!(view["groups"][0]["count"], 2);
    let (st, res) = op(
        "templates/save",
        json!({ "name": "Welcome", "subject": "Hi {name}", "text": "Hello", "html": "" }),
        &view["revision"],
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    let (st, view) = op(
        "templates/save",
        json!({ "name": "Welcome", "subject": "Hi {address}", "text": "Hello", "html": "" }),
        &view["revision"],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    let campaign = json!({ "name": "Launch", "fromName": "Shop", "fromAddress": "news@alice.example.test", "subject": "", "group": "News", "template": "Welcome", "ratePerMinute": 30 });
    let mut foreign = campaign.clone();
    foreign["fromAddress"] = json!("news@not-hosted.test");
    let (st, res) = op("campaigns/save", foreign, &view["revision"]).await;
    assert_eq!(res["details"]["reason"], "sender_not_hosted", "{st} {res}");
    let (st, view) = op("campaigns/save", campaign, &view["revision"]).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    let id = view["campaigns"][0]["id"].clone();
    assert_eq!(view["campaigns"][0]["status"], "draft");
    assert_eq!(view["campaigns"][0]["group"], "News");

    // Starting asks the host to get ready to send, then the minute tick sends; the links in
    // each message point at this panel's public origin.
    let (st, view) = op("campaigns/start", json!({ "id": id }), &view["revision"]).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert!(agent_log(&fix).contains("POST /host/mail/marketing/prepare "));
    let saved = saved_json(&fix, marketing);
    assert_eq!(saved["campaigns"][0]["status"], "sending");
    assert_eq!(saved["origin"], ORIGIN_XWHM);

    let (st, sent) = op(
        "campaigns/test",
        json!({ "id": id, "to": "alice@example.test" }),
        &view["revision"],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{sent}");
    let log = agent_log(&fix);
    let line = log
        .lines()
        .find(|l| l.starts_with("POST /host/announcements/email "))
        .expect("the test message reached the MTA");
    assert!(
        line.contains(r#""subject":"[Test] Hi alice@example.test""#)
            && line.contains(r#""email":"alice@example.test""#)
            && line.contains(r#""fromAddress":"news@alice.example.test""#),
        "{line}"
    );
    let (st, preview) = op(
        "templates/preview",
        json!({ "id": view["templates"][0]["id"] }),
        &view["revision"],
    )
    .await;
    assert_eq!(
        (st, preview["subject"].as_str()),
        (StatusCode::OK, Some("Hi subscriber@example.com"))
    );

    // The scan asks the host about each subscriber domain and suppresses the dead one.
    let (st, view) = op("suppressed/scan", json!({}), &view["revision"]).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert!(
        agent_log(&fix).contains(r#"POST /host/mail-quality/no-mail HTTP/1.1"#)
            && agent_log(&fix).contains(r#"{"domains":["live.test","gone.test"]}"#),
        "{}",
        agent_log(&fix)
    );
    assert_eq!(
        view["suppressed"],
        json!([{ "address": "b@gone.test", "reason": "invalid_domain", "at": view["suppressed"][0]["at"] }])
    );
    assert!(
        !agent_log(&fix).contains("POST /state/apply "),
        "campaign data stays in the panel"
    );

    // Releasing a mailbox hold applies the remaining holds, then releases and reads back the queue.
    let (st, res) = call(
        Method::POST,
        "/api/server/mail/outbound/holds/release".into(),
        Some(json!({ "key": "news@alice.example.test" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(
        res,
        json!({ "key": "news@alice.example.test", "action": "release", "matched": 2 })
    );
    let log = agent_log(&fix);
    assert!(log.contains("POST /state/apply "), "{log}");
    assert!(
        log.contains(r#"{"action":"release","senders":["news@alice.example.test"]}"#),
        "{log}"
    );
    let left = saved_json(&fix, usage);
    assert_eq!(left["holds"].as_array().unwrap().len(), 1);
    assert_eq!(left["mailboxes"], json!({}));
    let uid = test_store(&fix).get_account("alice").unwrap().unwrap().uid;
    let uids = if uid >= 1000 { json!([uid]) } else { json!([]) };
    assert_eq!(
        saved_json(&fix, "server/mailx/outbound.json")["policy"],
        json!({ "senders": ["alice.example.test"], "uids": uids })
    );

    let (st, res) = call(
        Method::POST,
        "/api/server/mail/outbound/holds/release".into(),
        Some(json!({ "key": "nobody@alice.example.test" })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{res}");

    // A delete that leaves a held message is not reported done; the hold itself is lifted.
    let (st, res) = call(
        Method::POST,
        "/api/server/mail/outbound/holds/delete".into(),
        Some(json!({ "key": "alice" })),
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{res}");
    assert_eq!(res["details"]["stateChanged"], true, "{res}");
    assert_eq!(res["details"]["verificationRequired"], true, "{res}");
    assert!(agent_log(&fix).contains(r#"{"action":"delete","senders":["alice.example.test"]}"#));
    assert_eq!(saved_json(&fix, usage)["holds"], json!([]));
    assert_eq!(
        saved_json(&fix, "server/mailx/outbound.json")["policy"],
        json!({ "senders": [], "uids": [] })
    );
}

fn add_pool_ip(fix: &TestFixture, address: &str, role: IpRole) -> String {
    let store = test_store(fix);
    let mut pool = store.get_ip_pool().unwrap();
    let id = Uuid::new_v4().to_string();
    pool.push(ServerIpEntry {
        id: id.clone(),
        address: address.into(),
        version: 4,
        prefix_length: 24,
        interface_name: "eth0".into(),
        role,
        owner_kind: IpOwnerKind::Root,
        owner_id: None,
        ptr_hostname: None,
        is_primary: false,
        notes: String::new(),
        reserved: None,
        public_address: None,
        releasing: None,
    });
    store
        .save_ip_pool(&pool, &MutationOptions::default())
        .unwrap();
    id
}

fn add_shared_ip(fix: &TestFixture, address: &str) {
    add_pool_ip(fix, address, IpRole::Shared);
}

#[tokio::test]
async fn site_ip_changes_follow_the_assignment_rules_and_move_every_reference() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (cookie, csrf) = whm_login(&router, "root").await;
    let store = test_store(&fix);
    let alice = store.get_account("alice").unwrap().unwrap();
    let bob = store.get_account("bob").unwrap().unwrap();
    add_shared_ip(&fix, "203.0.113.20");
    add_shared_ip(&fix, "203.0.113.40");
    add_pool_ip(&fix, "203.0.113.30", IpRole::Dedicated);
    store
        .upsert_zone(
            &xpanel_state::DnsZoneState {
                id: Uuid::new_v4().to_string(),
                account_id: Some(alice.id.clone()),
                name: "alice.example.test".into(),
                serial: 1,
                records: vec![xpanel_state::DnsRecord {
                    id: Uuid::new_v4().to_string(),
                    zone: "alice.example.test".into(),
                    name: "www".into(),
                    r#type: xpanel_state::DnsRecordType::A,
                    ttl: 300,
                    content: "203.0.113.10".into(),
                    priority: None,
                }],
                replica: None,
            },
            &MutationOptions::default(),
        )
        .unwrap();
    let post = |path: &'static str, cookie: String, csrf: String, body: Value| {
        let router = router.clone();
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                Method::POST,
                path,
                &cookie,
                Some(&csrf),
                Some(body),
            )
            .await
        }
    };
    let root = |path: &'static str, body: Value| post(path, cookie.clone(), csrf.clone(), body);

    // A dedicated address needs a plan that allows one; an address outside the pool is never given.
    let (st, res) = root("/api/accounts/alice/ip", json!({ "ipv4": "203.0.113.30" })).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{res}");
    let (st, res) = root("/api/accounts/alice/ip", json!({ "ipv4": "198.51.100.99" })).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{res}");
    let (st, res) = root(
        "/api/accounts/alice/ip",
        json!({ "ipv4": "203.0.113.20", "x": 1 }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    assert_eq!(
        store.get_account("alice").unwrap().unwrap().ipv4,
        "203.0.113.10"
    );
    assert!(!agent_log(&fix).contains("POST /state/apply "));

    let (st, res) = root("/api/accounts/alice/ip", json!({ "ipv4": "203.0.113.20" })).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["account"]["ipv4"], "203.0.113.20");
    assert_eq!(res["held"], json!([]));
    assert_eq!(
        saved_json(&fix, "accounts/alice/account.json")["ipv4"],
        "203.0.113.20"
    );
    let zone = store.get_zone("alice.example.test").unwrap().unwrap();
    assert_eq!(
        zone.records[0].content, "203.0.113.20",
        "the A record moved"
    );
    assert_eq!(agent_log(&fix).matches("POST /state/apply ").count(), 1);

    // Bulk change: one journaled change for every listed account.
    let (st, res) = root(
        "/api/ips/change-many",
        json!({ "changes": [
            { "accountId": alice.id, "ipv4": "203.0.113.10" },
            { "accountId": bob.id, "ipv4": "203.0.113.20" },
        ] }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["results"][0]["account"]["ipv4"], "203.0.113.10");
    assert_eq!(res["results"][1]["accountId"], json!(bob.id));
    assert_eq!(
        saved_json(&fix, "accounts/bob/account.json")["ipv4"],
        "203.0.113.20"
    );
    assert_eq!(
        store
            .get_zone("alice.example.test")
            .unwrap()
            .unwrap()
            .records[0]
            .content,
        "203.0.113.10"
    );
    let (st, res) = root(
        "/api/ips/change-many",
        json!({ "changes": [{ "accountId": alice.id, "ipv4": "203.0.113.30" }] }),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{res}");
    assert_eq!(res["details"]["username"], "alice", "{res}");

    // Migration: every reference to the old address moves and the new one takes its role.
    let (st, res) = root(
        "/api/ips/migrate",
        json!({ "mappings": [{ "from": "203.0.113.10", "to": "203.0.113.40" }] }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(
        res["moved"],
        json!([{ "from": "203.0.113.10", "to": "203.0.113.40" }])
    );
    assert_eq!(
        saved_json(&fix, "accounts/alice/account.json")["ipv4"],
        "203.0.113.40"
    );
    assert_eq!(
        store
            .get_zone("alice.example.test")
            .unwrap()
            .unwrap()
            .records[0]
            .content,
        "203.0.113.40"
    );
    let pool = store.get_ip_pool().unwrap();
    let entry = |a: &str| pool.iter().find(|e| e.address == a).unwrap().clone();
    assert!(entry("203.0.113.40").is_primary && !entry("203.0.113.10").is_primary);
    let reseller = store.get_reseller(&fix.reseller_b_id).unwrap().unwrap();
    assert_eq!(reseller.shared_ip.as_deref(), Some("203.0.113.40"));
    assert_eq!(reseller.delegated_ips, ["203.0.113.40"]);
    assert_eq!(agent_log(&fix).matches("POST /state/apply ").count(), 3);
    let (st, res) = root(
        "/api/ips/migrate",
        json!({ "mappings": [{ "from": "203.0.113.40", "to": "203.0.113.20" }] }),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "the new address is in use: {res}");

    // The create-account allocation preview, and the reseller boundary.
    let plan = &fix.global_plan_id;
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        &format!("/api/ips?view=allocation&planId={plan}"),
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["defaultSharedIpv4"]["address"], "203.0.113.40");
    assert_eq!(
        res["dedicated"],
        json!({ "entitled": false, "unallocated": [], "count": 0 })
    );
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/ips?view=usage",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (rc, rcsrf) = whm_login(&router, "resellera").await;
    for (path, body) in [
        (
            "/api/ips/change-many",
            json!({ "changes": [{ "accountId": alice.id, "ipv4": "203.0.113.20" }] }),
        ),
        (
            "/api/ips/migrate",
            json!({ "mappings": [{ "from": "203.0.113.40", "to": "203.0.113.10" }] }),
        ),
    ] {
        let (st, res) = post(path, rc.clone(), rcsrf.clone(), body).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{path}: {res}");
    }
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        &format!(
            "/api/ips?view=allocation&planId={plan}&ownerId={}",
            fix.reseller_b_id
        ),
        &rc,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(
        saved_json(&fix, "accounts/alice/account.json")["ipv4"],
        "203.0.113.40"
    );
}

#[tokio::test]
async fn bulk_suspension_reports_each_account_outcome() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let store = test_store(&fix);
    let alice = store.get_account("alice").unwrap().unwrap();
    let bob = store.get_account("bob").unwrap().unwrap();
    let bulk = |who: &'static str, action: &'static str, body: Value| {
        let router = router.clone();
        async move {
            let (cookie, csrf) = whm_login(&router, who).await;
            authed_request(
                &router,
                EntryPoint::Xwhm,
                Method::POST,
                &format!("/api/accounts/bulk-actions/{action}"),
                &cookie,
                Some(&csrf),
                Some(body),
            )
            .await
        }
    };
    let targets = json!([{ "id": alice.id }, { "id": bob.id }]);

    // A reseller reaches neither root-owned account: both refused, nothing changed.
    let (st, res) = bulk(
        "resellera",
        "suspend",
        json!({ "operationId": Uuid::new_v4().to_string(), "accounts": targets }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(
        res["summary"],
        json!({ "applied": 0, "refused": 2, "reviewRequired": 0, "notAttempted": 0 })
    );
    assert_eq!(res["results"][0]["outcome"], "refused");
    assert_eq!(
        saved_json(&fix, "accounts/alice/account.json")["status"],
        "active"
    );

    let (st, res) = bulk(
        "root",
        "suspend",
        json!({ "operationId": "not-a-uuid", "accounts": targets }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    let (st, res) = bulk(
        "root",
        "suspend",
        json!({ "operationId": Uuid::new_v4().to_string(), "accounts": targets, "reason": "billing" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["action"], "suspend");
    assert_eq!(
        res["summary"],
        json!({ "applied": 2, "refused": 0, "reviewRequired": 0, "notAttempted": 0 })
    );
    assert_eq!(
        res["results"][1],
        json!({ "accountId": bob.id, "outcome": "applied", "code": null, "reason": null })
    );
    for name in ["alice", "bob"] {
        let saved = saved_json(&fix, &format!("accounts/{name}/account.json"));
        assert_eq!(
            (saved["status"].as_str(), saved["suspendReason"].as_str()),
            (Some("suspended"), Some("billing"))
        );
    }
    assert_eq!(agent_log(&fix).matches("POST /state/apply ").count(), 2);

    let (st, res) = bulk(
        "root",
        "unsuspend",
        json!({ "operationId": Uuid::new_v4().to_string(), "accounts": [{ "id": alice.id }] }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["summary"]["applied"], 1);
    assert_eq!(
        saved_json(&fix, "accounts/alice/account.json")["status"],
        "active"
    );
    assert_eq!(
        saved_json(&fix, "accounts/bob/account.json")["status"],
        "suspended"
    );
}

#[tokio::test]
async fn addon_domain_converts_to_its_own_account_through_a_journaled_move() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let store = test_store(&fix);
    let alice = store.get_account("alice").unwrap().unwrap();
    let domain = |name: &str, kind: &str, parent: Option<&str>, root: &str| {
        serde_json::from_value::<xpanel_state::NewDomain>(json!({
            "accountId": alice.id, "name": name, "kind": kind, "parentId": parent,
            "docRoot": root, "siteType": "php", "upstream": null, "redirect": null,
            "php": default_php(), "wildcard": false, "certificateId": null,
            "suspended": false, "expiresAt": null, "pathQuotaMb": "unlimited",
        }))
        .unwrap()
    };
    let addon = store
        .create_domain(
            &domain(
                "shop.example.test",
                "addon",
                None,
                "/home/alice/shop.example.test",
            ),
            &MutationOptions::default(),
        )
        .unwrap();
    store
        .create_domain(
            &domain(
                "blog.shop.example.test",
                "subdomain",
                Some(&addon.id),
                "/home/alice/shop.example.test/blog",
            ),
            &MutationOptions::default(),
        )
        .unwrap();
    store
        .upsert_zone(
            &xpanel_state::DnsZoneState {
                id: Uuid::new_v4().to_string(),
                account_id: Some(alice.id.clone()),
                name: "shop.example.test".into(),
                serial: 1,
                records: vec![],
                replica: None,
            },
            &MutationOptions::default(),
        )
        .unwrap();
    let call = |who: &'static str, method: Method, path: &'static str, body: Option<Value>| {
        let router = router.clone();
        async move {
            let (cookie, csrf) = whm_login(&router, who).await;
            authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };
    let input = json!({ "domainId": addon.id, "username": "shop", "planId": fix.global_plan_id });

    // Root only.
    let (st, _) = call(
        "resellera",
        Method::GET,
        "/api/transfers/convert-addon",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, res) = call(
        "resellera",
        Method::POST,
        "/api/transfers/convert-addon/preview",
        Some(input.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{res}");

    let (st, view) = call("root", Method::GET, "/api/transfers/convert-addon", None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["capabilities"]["apply"], true);
    assert_eq!(view["candidates"][0]["domain"], "shop.example.test");

    let (st, preview) = call(
        "root",
        Method::POST,
        "/api/transfers/convert-addon/preview",
        Some(input.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{preview}");
    let plan = &preview["plan"];
    assert_eq!(plan["conflicts"], json!([]), "{preview}");
    assert_eq!(plan["target"]["documentRoot"], "/home/shop/public_html");
    assert_eq!(plan["domains"].as_array().unwrap().len(), 2);
    assert_eq!(
        plan["dns"],
        json!([{ "zone": "shop.example.test", "records": 0 }])
    );
    let revision = preview["revision"].as_str().unwrap().to_owned();

    let mut apply = input.clone();
    apply["expectedRevision"] = json!(revision);
    apply["confirm"] = json!("convert wrong.example.test");
    let (st, res) = call(
        "root",
        Method::POST,
        "/api/transfers/convert-addon/apply",
        Some(apply.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    apply["confirm"] = json!("convert shop.example.test");
    apply["expectedRevision"] = json!("0".repeat(64));
    let (st, res) = call(
        "root",
        Method::POST,
        "/api/transfers/convert-addon/apply",
        Some(apply.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    assert!(store.get_account("shop").unwrap().is_none());
    assert!(!agent_log(&fix).contains("/transfers/convert-addon/"));

    apply["expectedRevision"] = json!(revision);
    let (st, res) = call(
        "root",
        Method::POST,
        "/api/transfers/convert-addon/apply",
        Some(apply),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["converted"], true);
    assert_eq!(res["sourceCleanup"], "moved-to-trash");
    let shop = store
        .get_account("shop")
        .unwrap()
        .expect("the new account is saved");
    assert_eq!(shop.primary_domain, "shop.example.test");
    assert_eq!(shop.ipv4, alice.ipv4);
    assert!(shop.uid >= 20000 && shop.uid != alice.uid);
    let moved = store.list_domains(Some(&shop.id)).unwrap();
    let root_of = |n: &str| moved.iter().find(|d| d.name == n).unwrap().doc_root.clone();
    assert_eq!(root_of("shop.example.test"), "/home/shop/public_html");
    assert_eq!(
        root_of("blog.shop.example.test"),
        "/home/shop/public_html/blog"
    );
    assert!(
        store
            .list_domains(Some(&alice.id))
            .unwrap()
            .iter()
            .all(|d| !d.name.ends_with("shop.example.test"))
    );
    assert_eq!(
        store
            .get_zone("shop.example.test")
            .unwrap()
            .unwrap()
            .account_id,
        Some(shop.id.clone())
    );
    let db = fix.base_state.db.clone().unwrap();
    let principal = xpanel_db::repos::principals::find_principal_by_account_id(&db, &shop.id)
        .unwrap()
        .expect("the new account can sign in once its password is reset");
    assert!(principal.force_password_change);
    // Read as alice, written as shop: the agent copies the document root and Maildirs.
    let log = agent_log(&fix);
    let copy = log
        .lines()
        .find(|l| l.starts_with("POST /transfers/convert-addon/copy "))
        .expect("copy requested");
    let body: Value = serde_json::from_str(copy.split_once("HTTP/1.1 ").unwrap().1).unwrap();
    assert_eq!(body["source"], "alice");
    assert_eq!(body["target"], "shop");
    assert_eq!(
        body["items"],
        json!([
            { "from": "shop.example.test", "to": "public_html" },
            { "from": "mail/shop.example.test", "to": "mail/shop.example.test" },
            { "from": "mail/blog.shop.example.test", "to": "mail/blog.shop.example.test" },
        ])
    );
    let cleanup = log
        .lines()
        .find(|l| l.starts_with("POST /transfers/convert-addon/cleanup "))
        .expect("cleanup requested");
    assert!(
        cleanup.contains(r#""paths":["shop.example.test","mail/shop.example.test"]"#),
        "{cleanup}"
    );
    assert!(log.find("POST /state/apply ").unwrap() < log.find("/convert-addon/copy").unwrap());
    let journal = saved_json(&fix, "server/transfers/convert-addon.json");
    assert_eq!(journal["conversions"][0]["state"], "completed");
    assert_eq!(journal["conversions"][0]["stage"], "source-cleaned");
    assert_eq!(journal["conversions"][0]["targetUsername"], "shop");
}

#[tokio::test]
async fn panel_binding_moves_confirms_and_reverts_through_the_agent_for_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let binding = json!({
        "ports": { "xpanel": 2083, "xwhm": 8443, "xmail": 2096 },
        "hosts": { "xpanel": null, "xwhm": null, "xmail": null },
    });
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for (method, path, body) in [
        (
            Method::PUT,
            "/api/server/panel-access/binding",
            binding.clone(),
        ),
        (
            Method::POST,
            "/api/server/panel-access/binding/confirm",
            json!({}),
        ),
        (
            Method::POST,
            "/api/server/panel-access/binding/revert",
            json!({}),
        ),
    ] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            method,
            path,
            &cookie,
            Some(&csrf),
            Some(body),
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st} {res}"
        );
    }
    assert!(
        !agent_log(&fix).contains("/host/panel-access"),
        "nothing reached the agent"
    );

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: &'static str, body: Value| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                path,
                &cookie,
                Some(&csrf),
                Some(body),
            )
            .await
        }
    };
    let (st, res) = call(
        Method::PUT,
        "/api/server/panel-access/binding",
        json!({ "ports": binding["ports"], "hosts": binding["hosts"], "trial": 600 }),
    )
    .await;
    assert!(!st.is_success(), "only ports and hosts: {st} {res}");
    let (st, res) = call(
        Method::PUT,
        "/api/server/panel-access/binding",
        binding.clone(),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{res}");
    assert_eq!(res["outcome"], "applying");
    assert_eq!(res["deadline"], "2026-12-16T10:02:00Z");
    // The agent learns the port this WHM session reached, so it can refuse a lockout.
    let log = agent_log(&fix);
    assert!(
        log.contains("POST /host/panel-access/apply HTTP/1.1 {"),
        "{log}"
    );
    assert!(
        log.contains(r#""caller":{"listener":"xwhm","port":2087}"#),
        "{log}"
    );
    assert!(log.contains(r#""xwhm":8443"#), "{log}");

    let (st, res) = call(
        Method::POST,
        "/api/server/panel-access/binding/confirm",
        json!({ "force": true }),
    )
    .await;
    assert!(!st.is_success(), "confirm takes no fields: {st} {res}");
    let (st, res) = call(
        Method::POST,
        "/api/server/panel-access/binding/confirm",
        json!({}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let (st, res) = call(
        Method::POST,
        "/api/server/panel-access/binding/revert",
        json!({}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let log = agent_log(&fix);
    assert!(
        log.contains(
            r#"POST /host/panel-access/confirm HTTP/1.1 {"caller":{"listener":"xwhm","port":2087}}"#
        ),
        "{log}"
    );
    assert!(
        log.contains("POST /host/panel-access/revert HTTP/1.1 {}"),
        "{log}"
    );

    let (st, view) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/panel-access",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["host"]["binding"]["ports"]["xwhm"], 2087, "{view}");

    let db = fix.base_state.db.clone().unwrap();
    let audit = xpanel_db::repos::audit::list_audit(&db, &Default::default()).unwrap();
    let audit = serde_json::to_string(&audit).unwrap();
    for action in [
        "server.panel_access.binding_applied",
        "server.panel_access.binding_confirmed",
        "server.panel_access.binding_reverted",
    ] {
        assert!(audit.contains(action), "{action}");
    }
}

#[tokio::test]
async fn web_stack_view_preview_and_build_reach_the_agent_for_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let selection = json!({
        "profileId": "apache-itk-hardened", "engine": "apache", "mpm": "itk",
        "modules": ["mod_rewrite"], "phpVersions": ["8.4"], "phpExtensions": ["mbstring"],
        "extraPackages": ["nginx-edge"],
    });
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/web-stack",
        &cookie,
        None,
        None,
    )
    .await;
    assert!(
        matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{st} {res}"
    );
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/web-stack/apply",
        &cookie,
        Some(&csrf),
        Some(selection.clone()),
    )
    .await;
    assert!(
        matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{st} {res}"
    );
    assert!(
        !agent_log(&fix).contains("/host/web-stack"),
        "nothing reached the agent"
    );

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/web-stack",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    for action in ["preview", "apply"] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            Method::POST,
            &format!("/api/server/web-stack/{action}"),
            &cookie,
            Some(&csrf),
            Some(selection.clone()),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{action}: {res}");
    }
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/web-stack/rollback",
        &cookie,
        Some(&csrf),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{res}");
    let log = agent_log(&fix);
    assert!(log.contains("GET /host/web-stack HTTP/1.1"), "{log}");
    assert!(
        log.contains("POST /host/web-stack/preview HTTP/1.1 {"),
        "{log}"
    );
    assert!(
        log.contains("POST /host/web-stack/apply HTTP/1.1 {"),
        "{log}"
    );
    assert!(
        log.contains(r#""profileId":"apache-itk-hardened""#),
        "{log}"
    );
    assert!(!log.contains("/host/web-stack/rollback"), "{log}");
    let db = fix.base_state.db.clone().unwrap();
    let audit = xpanel_db::repos::audit::list_audit(&db, &Default::default()).unwrap();
    let audit = serde_json::to_string(&audit).unwrap();
    assert!(audit.contains("web-stack:apache-itk-hardened"), "{audit}");
}

/// An xPanel session of alice, the owner of alice.example.test.
async fn owner_mailx_session(fix: &TestFixture) -> (Router, String, String) {
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(fix, EntryPoint::Xpanel, "alice");
    (router, cookie.unwrap(), csrf.unwrap())
}

async fn owner_mailx(
    s: &(Router, String, String),
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (st, b) = authed_request(
        &s.0,
        EntryPoint::Xpanel,
        method,
        path,
        &s.1,
        Some(&s.2),
        body,
    )
    .await;
    (st, data(b))
}

/// The owner mail routes are not served to a reseller, and nothing reaches the host.
async fn owner_mailx_refused_for_reseller(fix: &TestFixture, calls: &[(Method, &str)]) {
    let xwhm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, rc, rcsrf, _) = sign_in(fix, EntryPoint::Xwhm, "resellera");
    let (rc, rcsrf) = (rc.unwrap(), rcsrf.unwrap());
    let before = agent_log(fix);
    for (method, path) in calls {
        let (st, res) = authed_request(
            &xwhm,
            EntryPoint::Xwhm,
            method.clone(),
            path,
            &rc,
            Some(&rcsrf),
            Some(json!({})),
        )
        .await;
        assert!(st.is_client_error(), "{path}: {st} {res}");
    }
    assert_eq!(agent_log(fix), before, "nothing reached the host");
}

#[tokio::test]
async fn owner_archive_saves_own_mailboxes_and_runs_retention_on_the_host() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_mailbox(&fix, "alice", "info@alice.example.test");
    seed_mailbox(&fix, "bob", "info@foreign.example.test");
    let alice = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let rel = xpanel_state::paths::account_setting(
        &alice.username,
        xpanel_state::paths::AccountSetting::MailArchive,
    );
    let s = owner_mailx_session(&fix).await;
    let path = "/api/account/mailx/archive";

    let (st, view) = owner_mailx(&s, Method::GET, path, None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(
        (
            view["saved"].as_bool(),
            view["host"].as_str(),
            view["state"].as_str()
        ),
        (Some(false), Some("connected"), Some("not-saved"))
    );
    assert_eq!(
        view["choices"],
        json!([{ "domain": "alice.example.test", "mailboxes": ["info@alice.example.test"] }])
    );
    assert_eq!(view["capabilities"]["retentionJobs"], json!(true));
    let r0 = view["revision"].clone();

    // another account's domain or mailbox is refused and nothing is saved or applied
    let applies = state_applies(&fix);
    for row in [
        json!({ "domain": "foreign.example.test", "mailbox": "info@foreign.example.test", "incoming": true, "outgoing": true, "retentionDays": 30 }),
        json!({ "domain": "alice.example.test", "mailbox": "nobody@alice.example.test", "incoming": true, "outgoing": true, "retentionDays": 30 }),
    ] {
        let (st, res) = owner_mailx(
            &s,
            Method::PUT,
            path,
            Some(json!({ "policy": { "domains": [row] }, "expectedRevision": r0 })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    }
    assert_eq!(saved_json(&fix, &rel), Value::Null);
    assert_eq!(state_applies(&fix), applies);

    let row = json!({ "domain": "alice.example.test", "mailbox": "info@alice.example.test", "incoming": true, "outgoing": false, "retentionDays": 30 });
    let (st, view) = owner_mailx(
        &s,
        Method::PUT,
        path,
        Some(json!({ "policy": { "domains": [row] }, "expectedRevision": r0 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(
        state_applies(&fix),
        applies + 1,
        "the generation applied the archive"
    );
    let saved = saved_json(&fix, &rel);
    assert_eq!(saved["accountId"], json!(alice.id));
    assert_eq!(saved["policy"], json!({ "domains": [row] }));
    assert_eq!(saved["updatedBy"], json!("alice"));
    assert_eq!(view["stateChanged"], json!(true));
    assert_eq!(view["application"]["outcome"], json!("applied"));
    assert_eq!(
        view["state"],
        json!("pending"),
        "the host state is reported as observed"
    );
    assert_eq!(
        view["rows"],
        json!([{ "domain": "alice.example.test", "admission": "eligible", "conflicts": [] }])
    );
    let r1 = view["revision"].clone();
    assert_ne!(r1, r0);
    let (st, _) = owner_mailx(
        &s,
        Method::PUT,
        path,
        Some(json!({ "policy": { "domains": [] }, "expectedRevision": r0 })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    let retention = "/api/account/mailx/archive/retention";
    let (st, _) = owner_mailx(
        &s,
        Method::POST,
        retention,
        Some(json!({ "domain": "alice.example.test", "expectedRevision": r0 })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, _) = owner_mailx(
        &s,
        Method::POST,
        retention,
        Some(json!({ "domain": "foreign.example.test", "expectedRevision": r1 })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert!(!agent_log(&fix).contains("/retention "));
    let (st, job) = owner_mailx(
        &s,
        Method::POST,
        retention,
        Some(json!({ "domain": "alice.example.test", "expectedRevision": r1 })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{job}");
    assert_eq!(job["job"]["status"], json!("completed"));
    assert!(
        agent_log(&fix).contains(
            r#"POST /host/mailx/accounts/alice/retention HTTP/1.1 {"domain":"alice.example.test"}"#
        ),
        "{}",
        agent_log(&fix)
    );

    let (st, _) = owner_mailx(
        &s,
        Method::GET,
        "/api/account/mailx/archive?account=bob",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "selectors are refused");
    owner_mailx_refused_for_reseller(
        &fix,
        &[
            (Method::GET, path),
            (Method::PUT, path),
            (Method::POST, retention),
        ],
    )
    .await;
}

#[tokio::test]
async fn owner_greylisting_changes_only_its_own_domains_in_the_server_section() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let s = owner_mailx_session(&fix).await;
    let path = "/api/account/mailx/greylisting";
    // root greylists bob's domain; alice's change keeps it
    fs::create_dir_all(fix._sandbox.root.join("server/mailx")).unwrap();
    fs::write(
        fix._sandbox.root.join("server/mailx/greylist.json"),
        json!({ "section": "greylist", "policy": { "domains": ["foreign.example.test"] }, "updatedAt": "2026-12-16T00:00:00Z", "updatedBy": "root" }).to_string(),
    )
    .unwrap();

    let (st, view) = owner_mailx(&s, Method::GET, path, None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(
        view["domains"],
        json!([{ "domain": "alice.example.test", "enabled": false }])
    );
    assert_eq!(view["state"], json!("not-saved"));
    let r0 = view["revision"].clone();

    let applies = state_applies(&fix);
    let (st, res) = owner_mailx(
        &s,
        Method::PUT,
        path,
        Some(json!({ "domains": ["foreign.example.test"], "expectedRevision": r0 })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    let (st, _) = owner_mailx(
        &s,
        Method::PUT,
        path,
        Some(json!({ "domains": ["alice.example.test"], "expectedRevision": "0".repeat(64) })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(state_applies(&fix), applies);

    let (st, view) = owner_mailx(
        &s,
        Method::PUT,
        path,
        Some(json!({ "domains": ["alice.example.test"], "expectedRevision": r0 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(state_applies(&fix), applies + 1);
    let saved = saved_json(&fix, "server/mailx/greylist.json");
    assert_eq!(
        saved["policy"]["domains"],
        json!(["alice.example.test", "foreign.example.test"])
    );
    assert_eq!(saved["updatedBy"], json!("alice"));
    assert_eq!(
        view["domains"],
        json!([{ "domain": "alice.example.test", "enabled": true }])
    );
    assert_eq!(
        (view["state"].as_str(), view["engine"].as_str()),
        (Some("applied"), Some("rspamd"))
    );
    owner_mailx_refused_for_reseller(&fix, &[(Method::GET, path), (Method::PUT, path)]).await;
}

#[tokio::test]
async fn owner_routing_detects_the_saved_mx_and_saves_one_own_domain() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let alice = fix.base_state.store.get_account("alice").unwrap().unwrap();
    seed_zone(
        &fix,
        "alice.example.test",
        Some(&alice.id),
        json!([
            { "id": "11111111-1111-4111-8111-111111111111", "zone": "alice.example.test", "name": "@", "type": "MX", "ttl": 300, "content": "mx.remote.example.", "priority": 5 },
            { "id": "22222222-2222-4222-8222-222222222222", "zone": "alice.example.test", "name": "@", "type": "MX", "ttl": 300, "content": "mail.alice.example.test.", "priority": 10 },
            { "id": "33333333-3333-4333-8333-333333333333", "zone": "alice.example.test", "name": "mail", "type": "A", "ttl": 300, "content": "203.0.113.10" }
        ]),
    );
    let s = owner_mailx_session(&fix).await;
    let path = "/api/account/mailx/routing";
    let (st, view) = owner_mailx(&s, Method::GET, path, None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    let row = &view["domains"][0];
    assert_eq!(
        (
            row["domain"].as_str(),
            row["mode"].as_str(),
            row["detected"].as_str()
        ),
        (Some("alice.example.test"), Some("local"), Some("backup"))
    );
    assert_eq!(
        view["domains"].as_array().unwrap().len(),
        1,
        "only alice's domains"
    );
    let r0 = view["revision"].clone();

    let applies = state_applies(&fix);
    let (st, _) = owner_mailx(
        &s,
        Method::PUT,
        path,
        Some(json!({ "domain": "foreign.example.test", "mode": "remote", "expectedRevision": r0 })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = owner_mailx(
        &s,
        Method::PUT,
        path,
        Some(
            json!({ "domain": "alice.example.test", "mode": "elsewhere", "expectedRevision": r0 }),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(state_applies(&fix), applies);

    let (st, view) = owner_mailx(
        &s,
        Method::PUT,
        path,
        Some(json!({ "domain": "alice.example.test", "mode": "auto", "expectedRevision": r0 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(state_applies(&fix), applies + 1);
    assert_eq!(
        saved_json(&fix, "server/mailx/routing.json")["policy"],
        json!({ "domains": [{ "domain": "alice.example.test", "mode": "backup", "auto": true }] })
    );
    assert_eq!(view["application"]["outcome"], json!("applied"));
    let (st, _) = owner_mailx(
        &s,
        Method::PUT,
        path,
        Some(json!({ "domain": "alice.example.test", "mode": "local", "expectedRevision": r0 })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, view) = owner_mailx(&s, Method::PUT, path, Some(json!({ "domain": "alice.example.test", "mode": "local", "expectedRevision": view["revision"] }))).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(
        saved_json(&fix, "server/mailx/routing.json")["policy"],
        json!({ "domains": [] })
    );
    owner_mailx_refused_for_reseller(&fix, &[(Method::GET, path), (Method::PUT, path)]).await;
}

#[tokio::test]
async fn owner_deliverability_and_track_delivery_reach_the_host_for_own_domains_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_mailbox(&fix, "alice", "info@alice.example.test");
    let s = owner_mailx_session(&fix).await;
    let path = "/api/account/mailx/deliverability";
    let (st, view) = owner_mailx(&s, Method::GET, path, None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["domains"][0]["domain"], json!("alice.example.test"));
    assert_eq!(view["domains"][0]["mailboxes"], json!(1));
    assert_eq!(view["domains"].as_array().unwrap().len(), 1);

    let (st, _) = owner_mailx(
        &s,
        Method::POST,
        path,
        Some(json!({ "domains": ["foreign.example.test"] })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(!agent_log(&fix).contains("quality-check"));
    let (st, res) = owner_mailx(
        &s,
        Method::POST,
        path,
        Some(json!({ "domains": ["alice.example.test"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["timedOut"], json!(false));
    let log = agent_log(&fix);
    let check = log
        .lines()
        .find(|l| l.starts_with("POST /host/mailx/accounts/alice/quality-check "))
        .unwrap();
    assert!(
        check.contains(r#""domain":"alice.example.test""#),
        "{check}"
    );

    let track = "/api/account/mailx/track-delivery";
    let (st, res) = owner_mailx(
        &s,
        Method::GET,
        &format!("{track}?since=2026-12-15T00:00:00Z&statuses=sent"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(
        (res["scope"].as_str(), res["account"].as_str()),
        (Some("account"), Some("alice"))
    );
    assert!(
        agent_log(&fix)
            .contains("GET /host/mail/log/account/alice?since=2026-12-15T00:00:00Z&statuses=sent "),
        "{}",
        agent_log(&fix)
    );
    let (st, _) = owner_mailx(&s, Method::GET, &format!("{track}?account=bob"), None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    owner_mailx_refused_for_reseller(
        &fix,
        &[
            (Method::GET, path),
            (Method::POST, path),
            (Method::GET, track),
        ],
    )
    .await;
}

#[tokio::test]
async fn owner_mail_tools_apply_the_saved_policy_and_train_own_mailboxes_on_the_host() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_mailbox(&fix, "alice", "info@alice.example.test");
    seed_mailbox(&fix, "bob", "info@foreign.example.test");
    let s = owner_mailx_session(&fix).await;
    let (st, view) = owner_mailx(&s, Method::GET, "/api/account/mailx/mail-tools", None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(
        view["mailboxes"],
        json!([{ "mailbox": "info@alice.example.test", "preference": "none", "native": "not-saved", "effects": null }])
    );
    assert_eq!(view["host"], json!("connected"));
    assert_eq!(view["engine"]["engine"], json!("rspamd"));
    assert_eq!(view["capabilities"]["learning"], json!(true));
    let rev = view["compositeRevision"].clone();

    let applies = state_applies(&fix);
    let apply = "/api/account/mailx/mail-tools/apply";
    let (st, _) = owner_mailx(
        &s,
        Method::POST,
        apply,
        Some(json!({ "expectedRevision": "0".repeat(64) })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(state_applies(&fix), applies);
    let (st, res) = owner_mailx(
        &s,
        Method::POST,
        apply,
        Some(json!({ "expectedRevision": rev })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["application"]["outcome"], json!("applied"));
    assert_eq!(state_applies(&fix), applies + 1);

    let learn = "/api/account/mailx/mail-tools/learn";
    let (st, _) = owner_mailx(&s, Method::POST, learn, Some(json!({ "mailbox": "info@foreign.example.test", "direction": "spam", "expectedRevision": rev }))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = owner_mailx(&s, Method::POST, learn, Some(json!({ "mailbox": "info@alice.example.test", "direction": "both", "expectedRevision": rev }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(!agent_log(&fix).contains("/learn "));
    let (st, job) = owner_mailx(&s, Method::POST, learn, Some(json!({ "mailbox": "info@alice.example.test", "direction": "spam", "expectedRevision": rev }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{job}");
    assert!(
        agent_log(&fix).contains(r#"POST /host/mailx/accounts/alice/learn HTTP/1.1 {"direction":"spam","mailbox":"info@alice.example.test"}"#),
        "{}",
        agent_log(&fix)
    );

    let lists = "/api/account/mailx/mail-tools/lists";
    let (st, view) = owner_mailx(&s, Method::GET, lists, None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["lists"], json!([]));
    let (st, res) = owner_mailx(
        &s,
        Method::POST,
        lists,
        Some(json!({ "expectedRevision": view["compositeRevision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["application"]["outcome"], json!("applied"));
    assert_eq!(state_applies(&fix), applies + 2);
    owner_mailx_refused_for_reseller(
        &fix,
        &[
            (Method::GET, "/api/account/mailx/mail-tools"),
            (Method::POST, apply),
            (Method::POST, learn),
            (Method::POST, lists),
        ],
    )
    .await;
}

/// A cPanel account archive in the layout `pkgacct` writes.
fn cpanel_archive() -> Vec<u8> {
    let files: &[(&str, &[u8])] = &[
        ("cpmove-bob/cp/bob", b"USER=bob\nDNS=bobshop.example.test\nPLAN=basic\nCONTACTEMAIL=owner@bobshop.example.test\nIP=192.0.2.5\nMAXSQL=3\n"),
        ("cpmove-bob/userdata/main", b"---\naddon_domains:\n  shop.example.test: shop.bobshop.example.test\nmain_domain: bobshop.example.test\nparked_domains: []\nsub_domains:\n  - shop.bobshop.example.test\n"),
        ("cpmove-bob/userdata/bobshop.example.test", b"---\ndocumentroot: /home/bob/public_html\nhomedir: /home/bob\nphpversion: ea-php82\n"),
        ("cpmove-bob/mysql.sql", b"GRANT USAGE ON *.* TO 'bob'@'localhost';\nGRANT ALL PRIVILEGES ON `bob\\_wp`.* TO 'bob_wpuser'@'localhost';\n"),
        ("cpmove-bob/mysql/bob_wp.sql", b"CREATE TABLE posts (id int);\n"),
        // "*1A2B…" hex-encoded, as cPanel stores it.
        ("cpmove-bob/mysql.sql-auth.json", br#"{"bob_wpuser":{"localhost":{"pass_hash":"2a31413242314132423141324231413242314132423141324231413242314132423141324231413242","auth_plugin":"mysql_native_password"}}}"#),
        ("cpmove-bob/dnszones/bobshop.example.test.db", b"$TTL 14400\n@ 86400 IN SOA ns1.old.example. admin.old.example. 2026010101 3600 1800 1209600 86400\n@ 86400 IN NS ns1.old.example.\n@ 14400 IN A 192.0.2.5\nwww 14400 IN CNAME bobshop.example.test.\n"),
        ("cpmove-bob/cron/bob", b"*/5 * * * * php /home/bob/public_html/cron.php\n"),
        // The account password "Moved-pass-1" as SHA-512-crypt.
        ("cpmove-bob/shadow", b"$6$saltsalt$IPC6xBb.nw2Vwc2uej.LVVtyrWr3bRaa7VU8aGyFcWUBgHTChB5oudLkgdukwu8molqCtZP2uKVgCbiboBZO/.\n"),
        ("cpmove-bob/homedir/public_html/index.php", b"<?php echo 1;"),
        ("cpmove-bob/homedir/etc/bobshop.example.test/passwd", b"info:x:1:1::/home/bob/mail/bobshop.example.test/info:/home/bob\nsales:x:1:1::/home/bob/mail/bobshop.example.test/sales:/home/bob\n"),
        ("cpmove-bob/homedir/etc/bobshop.example.test/shadow", b"info:$6$saltsalt$aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa:19000::::::\nsales:$1$md5$old:19000::::::\n"),
        // The account's own login and the log login stay the account; one FTP user moves, one leaves the home.
        ("cpmove-bob/proftpdpasswd", b"bob:$6$saltsalt$aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa:1001:1001:bob:/home/bob:/bin/ftpsh\nbob_logs:$6$saltsalt$aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa:1001:1001:bob:/usr/local/apache/domlogs/bob:/bin/ftpsh\ndev@bobshop.example.test:$6$saltsalt$aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa:1001:1001:bob:/home/bob/public_html/dev:/bin/ftpsh\nout@bobshop.example.test:$6$saltsalt$aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa:1001:1001:bob:/etc:/bin/ftpsh\n"),
        ("cpmove-bob/homedir/public_html/members/.htaccess", b"RewriteEngine on\nRewriteCond ${LeechProtect:/home/bob/public_html/members:%{REMOTE_USER}:%{REMOTE_ADDR}:4} leech\nRewriteRule .* https://bobshop.example.test/stop [R]\n"),
    ];
    let mut b = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::fast(),
    ));
    for (path, data) in files {
        let mut h = tar::Header::new_gnu();
        h.set_mode(0o644);
        h.set_size(data.len() as u64);
        b.append_data(&mut h, path, *data).unwrap();
    }
    b.into_inner().unwrap().finish().unwrap()
}

#[tokio::test]
async fn cpanel_import_uploads_reviews_and_builds_the_account_as_root_only() {
    use base64::Engine as _;
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let archive = cpanel_archive();
    let create = json!({ "filename": "cpmove-bob.tar.gz", "bytes": archive.len(), "targetUsername": "bobimp" });

    // RBAC: a reseller cannot import accounts, and nothing is saved.
    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, body) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/transfers/cpanel-imports",
        &rc.unwrap(),
        rx.as_deref(),
        Some(create.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(
        saved_json(&fix, "server/transfers/cpanel-imports.json"),
        Value::Null
    );

    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (rc.unwrap(), rx);
    let call = |method: Method, path: String, body: Option<Value>| {
        let (whm, cookie, csrf) = (whm.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &whm,
                EntryPoint::Xwhm,
                method,
                &path,
                &cookie,
                csrf.as_deref(),
                body,
            )
            .await
        }
    };
    let (st, init) = call(
        Method::POST,
        "/api/transfers/cpanel-imports".into(),
        Some(create),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{init}");
    assert_eq!(init["chunkBytes"], json!(4 * 1024 * 1024));
    assert_eq!(init["capabilities"]["cpanelImport"], json!(true));
    assert_eq!(init["cpanelImport"]["state"], json!("uploading"));
    let id = init["cpanelImport"]["id"].as_str().unwrap().to_owned();
    let item = format!("/api/transfers/cpanel-imports/{id}");
    let data = base64::engine::general_purpose::STANDARD.encode(&archive);

    // A chunk at the wrong offset is refused; the exact one seals the archive.
    let (st, body) = call(
        Method::PUT,
        item.clone(),
        Some(json!({ "offset": 7, "data": data })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    let (st, put) = call(
        Method::PUT,
        item.clone(),
        Some(json!({ "offset": 0, "data": data })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{put}");
    assert_eq!(put["received"], json!(archive.len()));
    let sealed = fix
        ._sandbox
        .root
        .join(format!("server/transfers/cpanel/{id}.tar.gz"));
    assert_eq!(fs::read(&sealed).unwrap(), archive);

    let wait_for = |want: &'static str| async move {
        for _ in 0..200 {
            let (_, ws) = call(Method::GET, "/api/transfers/sessions".into(), None).await;
            let rec = ws["cpanelImports"][0].clone();
            if rec["state"] == want || rec["state"] == "failed" {
                return rec;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("the import never reached {want}");
    };
    let review = wait_for("review").await;
    assert_eq!(review["state"], json!("review"), "{review}");
    assert_eq!(
        review["sha256"],
        json!(hex::encode(Sha256::digest(&archive)))
    );
    assert_eq!(review["source"], json!("bob"));
    assert_eq!(review["targetUsername"], json!("bobimp"));
    assert_eq!(review["conflicts"], json!([]));
    assert!(
        review["unmapped"]
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u["code"] == "cron-paused" && u["tag"] == "paused"),
        "{review}"
    );
    assert!(agent_log(&fix).contains(&format!(
        r#"POST /transfers/cpanel-imports/{id}/inspect HTTP/1.1 {{"targetUsername":"bobimp"}}"#
    )));

    let (st, body) = call(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": "0".repeat(64), "action": "import", "planId": fix.global_plan_id })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    let (st, started) = call(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": review["revision"], "action": "import", "planId": fix.global_plan_id, "planFromSource": true })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "a plan is chosen one way: {started}"
    );
    let store = &fix.base_state.store;
    assert!(
        !store
            .list_plans(Some(None))
            .unwrap()
            .iter()
            .any(|p| p.name == "basic")
    );
    // The plan the archive names is made here from its limits over this server's defaults.
    let (st, started) = call(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": review["revision"], "action": "import", "planFromSource": true })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{started}");
    let made: Vec<_> = store
        .list_plans(Some(None))
        .unwrap()
        .into_iter()
        .filter(|p| p.name == "basic")
        .collect();
    assert_eq!(made.len(), 1);
    assert_eq!(
        made[0].caps.databases,
        xpanel_core::Limit::Bounded(3),
        "the archive's count is kept"
    );
    assert_eq!(
        store.get_account("bobimp").unwrap().unwrap().plan_id,
        made[0].id
    );
    let done = wait_for("imported").await;
    assert_eq!(done["state"], json!("imported"), "{done}");
    assert_eq!(done["result"]["home"]["compared"], json!(true));
    assert_eq!(done["result"]["leechProtectionApplied"], json!(1));
    assert_eq!(done["result"]["dkimKept"], json!(["bobshop.example.test"]));
    assert_eq!(done["result"]["phpFallback"], json!({}), "{done}");

    // The account keeps its cPanel password; the first login stores it as argon2id.
    let xpanel = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (st, _, _, body) =
        login_portal(&xpanel, EntryPoint::Xpanel, "bobimp", "Moved-pass-2").await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "{body}");
    let (st, _, _, body) =
        login_portal(&xpanel, EntryPoint::Xpanel, "bobimp", "Moved-pass-1").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let db = fix.base_state.db.as_ref().expect("db present");
    let p = xpanel_db::repos::principals::find_principal_by_username(db, "bobimp")
        .unwrap()
        .unwrap();
    assert!(p.password_hash.starts_with("$argon2id$"));
    assert!(!p.force_password_change);
    assert!(
        xpanel_db::repos::principals::moved_password_hash(db, &p.id)
            .unwrap()
            .is_none()
    );
    let (st, refused) = call(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": done["revision"], "action": "sync" })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::PRECONDITION_FAILED,
        "an upload has no source to sync from: {refused}"
    );

    // The saved account: domains, database and user, mailbox, zone, paused cron, leech folder.
    let store = &fix.base_state.store;
    let acc = store
        .get_account("bobimp")
        .unwrap()
        .expect("imported account");
    assert_eq!(done["createdAccountId"], json!(acc.id));
    let primary = store
        .list_domains(Some(&acc.id))
        .unwrap()
        .into_iter()
        .find(|d| d.name == "bobshop.example.test")
        .unwrap();
    assert_eq!(
        primary.php.version, "8.2",
        "the site keeps the PHP version it ran on"
    );
    let mut domains: Vec<(String, String)> = store
        .list_domains(Some(&acc.id))
        .unwrap()
        .into_iter()
        .map(|d| (d.name, d.doc_root))
        .collect();
    domains.sort();
    assert_eq!(
        domains,
        vec![
            (
                "bobshop.example.test".into(),
                "/home/bobimp/public_html".into()
            ),
            (
                "shop.example.test".into(),
                "/home/bobimp/shop.example.test".into()
            ),
        ]
    );
    let dbs = store.list_databases(Some(&acc.id)).unwrap();
    assert_eq!(
        dbs.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(),
        ["bobimp_wp"]
    );
    let users = store.list_database_users(Some(&acc.id)).unwrap();
    assert_eq!(users[0].name, "bobimp_wpuser");
    assert_eq!(users[0].grants[0].database_id, dbs[0].id);
    assert_eq!(users[0].grants[0].privileges, ["ALL PRIVILEGES"]);
    let snap = store.read_snapshot().unwrap();
    let saved = snap
        .database_users
        .iter()
        .find(|u| u.name == "bobimp_wpuser")
        .unwrap();
    assert_eq!(
        saved.auth_string,
        format!("*{}", "1A2B".repeat(10)),
        "the site's own database password keeps working"
    );
    let (_, ws) = call(Method::GET, "/api/transfers/sessions".into(), None).await;
    assert!(
        !ws.to_string().contains("1A2B1A2B") && !ws.to_string().contains("saltsalt"),
        "a password hash never reaches a page"
    );
    let boxes = store.list_service_users(Some(&acc.id)).unwrap();
    let info = boxes
        .iter()
        .find(|u| u.login == "info@bobshop.example.test")
        .unwrap();
    assert_eq!(info.mailbox_quota_mb, Limit::Unlimited);
    // Mailboxes and FTP logins keep a SHA-512 password; another scheme gets a new one.
    let stored = store.list_stored_service_users(Some(&acc.id)).unwrap();
    let hash = |login: &str| {
        stored
            .iter()
            .find(|u| u.login == login)
            .map(|u| u.password_hash.clone())
            .unwrap()
    };
    let kept = format!("{{SHA512-CRYPT}}$6$saltsalt${}", "a".repeat(86));
    assert_eq!(hash("info@bobshop.example.test"), kept);
    assert_ne!(hash("sales@bobshop.example.test"), kept);
    assert_eq!(hash("dev@bobshop.example.test"), kept);
    let dev = boxes
        .iter()
        .find(|u| u.login == "dev@bobshop.example.test")
        .unwrap();
    assert!(dev.services.ftp && !dev.services.email);
    assert_eq!(dev.ftp_dir, "public_html/dev");
    assert!(
        !boxes
            .iter()
            .any(|u| u.login.starts_with("out@") || u.login.starts_with("bob"))
    );
    let zone = store.get_zone("bobshop.example.test").unwrap().unwrap();
    assert!(
        zone.records
            .iter()
            .any(|r| r.name == "@" && r.content == acc.ipv4),
        "{zone:?}"
    );
    assert!(!zone.records.iter().any(|r| r.content == "192.0.2.5"));
    let cron = store.list_cron_jobs(Some(&acc.id)).unwrap();
    assert_eq!(cron[0].command, "php /home/bobimp/public_html/cron.php");
    assert!(!cron[0].enabled);
    assert_eq!(
        cron[0].comment,
        "Imported from cPanel; review before enabling"
    );
    let leech = saved_json(
        &fix,
        &xpanel_state::paths::account_setting(
            &acc.username,
            xpanel_state::paths::AccountSetting::EdgeLeech,
        ),
    );
    assert_eq!(leech["folders"][0]["path"], json!("public_html/members"));
    assert_eq!(leech["folders"][0]["maxLogins"], json!(4));

    // The host: the account applied, the archive restored, the leech folder rendered.
    let log = agent_log(&fix);
    assert!(log.contains("POST /state/apply "), "{log}");
    assert!(log.contains(&format!(
        r#"POST /transfers/cpanel-imports/{id}/restore HTTP/1.1 {{"certificates":[],"databases":[{{"sourceName":"bob_wp","target":"bobimp_wp"}}],"sha256":"{}","username":"bobimp"}}"#,
        hex::encode(Sha256::digest(&archive))
    )), "{log}");
    assert!(log.contains(r#"POST /accounts/bobimp/leech-protection HTTP/1.1 {"op":"apply","path":"public_html/members"}"#), "{log}");

    // Discarding keeps the account and drops the record and archive.
    let (st, gone) = call(
        Method::PATCH,
        item,
        Some(json!({ "expectedRevision": done["revision"], "action": "discard" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{gone}");
    assert_eq!(gone["discarded"], json!(true));
    assert!(!sealed.exists());
    let (_, ws) = call(Method::GET, "/api/transfers/sessions".into(), None).await;
    assert_eq!(ws["cpanelImports"], json!([]));
    assert!(store.get_account("bobimp").unwrap().is_some());
}

#[tokio::test]
async fn owner_pear_perl_and_image_tools_reach_the_account_host_and_resellers_are_refused() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let s = owner_mailx_session(&fix).await;
    let rev = "a".repeat(64);
    let calls = [
        (Method::GET, "/api/account/packages", None, "GET /accounts/alice/packages HTTP/1.1 ".to_owned()),
        (
            Method::POST,
            "/api/account/packages",
            Some(json!({ "op": "install", "name": "Mail_Mime", "expectedRevision": rev })),
            format!(r#"POST /accounts/alice/packages HTTP/1.1 {{"expectedRevision":"{rev}","name":"Mail_Mime","op":"install"}}"#),
        ),
        (Method::GET, "/api/account/perl-modules", None, "GET /accounts/alice/perl-modules HTTP/1.1 ".to_owned()),
        (
            Method::POST,
            "/api/account/perl-modules",
            Some(json!({ "action": "install", "module": "JSON::Tiny" })),
            r#"POST /accounts/alice/perl-modules HTTP/1.1 {"action":"install","module":"JSON::Tiny"}"#.to_owned(),
        ),
        (Method::GET, "/api/account/perl-modules/log", None, "GET /accounts/alice/perl-modules/log HTTP/1.1 ".to_owned()),
        (Method::GET, "/api/account/images", None, "GET /accounts/alice/images HTTP/1.1 ".to_owned()),
        (
            Method::POST,
            "/api/account/images",
            Some(json!({ "op": "read", "path": "public_html/a.png" })),
            r#"POST /accounts/alice/images HTTP/1.1 {"op":"read","path":"public_html/a.png"}"#.to_owned(),
        ),
    ];
    let applies = state_applies(&fix);
    for (method, path, body, line) in &calls {
        let (st, res) = owner_mailx(&s, method.clone(), path, body.clone()).await;
        assert_eq!(st, StatusCode::OK, "{path}: {res}");
        assert!(
            agent_log(&fix).contains(line.as_str()),
            "{line}\n{}",
            agent_log(&fix)
        );
    }
    // Host-only tools: nothing is saved and no generation is applied.
    assert_eq!(state_applies(&fix), applies);
    owner_mailx_refused_for_reseller(
        &fix,
        &[
            (Method::GET, "/api/account/packages"),
            (Method::POST, "/api/account/packages"),
            (Method::POST, "/api/account/perl-modules"),
            (Method::GET, "/api/account/perl-modules/log"),
            (Method::POST, "/api/account/images"),
        ],
    )
    .await;
}

#[tokio::test]
async fn root_composer_workspace_and_jobs_reach_the_host_and_resellers_are_refused() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let s = (router, cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: &'static str, body: Option<Value>| {
        let s = &s;
        async move {
            let (st, b) =
                authed_request(&s.0, EntryPoint::Xwhm, method, path, &s.1, Some(&s.2), body).await;
            (st, data(b))
        }
    };
    let domain = "11111111-1111-4111-8111-111111111111";
    let (st, res) = call(
        Method::GET,
        "/api/server/composer?domainId=11111111-1111-4111-8111-111111111111",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert!(agent_log(&fix).contains(&format!("GET /host/composer?domainId={domain} HTTP/1.1 ")));

    let review =
        json!({ "action": "install", "domainId": domain, "phpVersion": null, "mirror": null });
    let (st, res) = call(
        Method::POST,
        "/api/server/composer/jobs/preview",
        Some(review),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let mut apply = json!({ "action": "update", "domainId": domain, "phpVersion": "8.3", "mirror": "https://mirror.example.test" });
    apply["expectedRevision"] = json!("a".repeat(64));
    apply["reviewFingerprint"] = json!("b".repeat(64));
    let (st, res) = call(Method::POST, "/api/server/composer/jobs/apply", Some(apply)).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let log = agent_log(&fix);
    assert!(log.contains(&format!(r#"POST /host/composer/jobs/preview HTTP/1.1 {{"action":"install","domainId":"{domain}","mirror":null,"phpVersion":null}}"#)), "{log}");
    assert!(log.contains(&format!(r#"POST /host/composer/jobs/apply HTTP/1.1 {{"action":"update","domainId":"{domain}","expectedRevision":"{}","mirror":"https://mirror.example.test","phpVersion":"8.3","reviewFingerprint":"{}"}}"#, "a".repeat(64), "b".repeat(64))), "{log}");

    let (st, _) = call(
        Method::POST,
        "/api/server/composer/jobs/require",
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert!(!agent_log(&fix).contains("/host/composer/jobs/require"));
    owner_mailx_refused_for_reseller(
        &fix,
        &[
            (Method::GET, "/api/server/composer"),
            (Method::POST, "/api/server/composer/jobs/preview"),
            (Method::POST, "/api/server/composer/jobs/apply"),
        ],
    )
    .await;
}

/// The owner account tools reach only the signed-in owner's agent routes, and never a reseller's.
async fn owner_tool_calls(fix: &TestFixture, calls: &[(Method, &str, Option<Value>)]) -> String {
    let s = owner_mailx_session(fix).await;
    for (method, path, body) in calls {
        let (st, res) = owner_mailx(&s, method.clone(), path, body.clone()).await;
        assert!(st.is_success(), "{method} {path}: {st} {res}");
    }
    agent_log(fix)
}

#[tokio::test]
async fn owner_virus_scan_reads_and_starts_only_the_owners_scan() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let path = "/api/account/virus-scan";
    let log = owner_tool_calls(
        &fix,
        &[
            (Method::GET, path, None),
            (Method::POST, path, Some(json!({}))),
        ],
    )
    .await;
    assert!(log.contains("GET /accounts/alice/virus-scan HTTP"), "{log}");
    assert!(
        log.contains("POST /accounts/alice/virus-scan HTTP/1.1 {}"),
        "{log}"
    );
    assert!(!log.contains("/accounts/bob/"), "{log}");
    owner_mailx_refused_for_reseller(&fix, &[(Method::GET, path), (Method::POST, path)]).await;
}

#[tokio::test]
async fn owner_pgp_keyring_changes_reach_only_the_owners_keyring() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let path = "/api/account/pgp";
    let fpr = "0123456789ABCDEF0123456789ABCDEF01234567";
    let rev = "a".repeat(64);
    let public = format!("{path}/{fpr}/public");
    let log = owner_tool_calls(
        &fix,
        &[
            (Method::GET, path, None),
            (
                Method::POST,
                path,
                Some(json!({ "op": "import", "expectedRevision": rev, "armor": "x" })),
            ),
            (
                Method::DELETE,
                path,
                Some(json!({ "op": "delete", "expectedRevision": rev, "fingerprint": fpr, "confirmation": fpr })),
            ),
            (Method::GET, &public, None),
        ],
    )
    .await;
    assert!(log.contains("GET /accounts/alice/pgp HTTP"), "{log}");
    assert!(
        log.contains(r#"POST /accounts/alice/pgp HTTP/1.1 {"armor":"x""#),
        "{log}"
    );
    assert!(
        log.contains(r#"DELETE /accounts/alice/pgp HTTP/1.1 {"confirmation""#),
        "{log}"
    );
    assert!(
        log.contains(&format!("GET /accounts/alice/pgp/{fpr}/public HTTP")),
        "{log}"
    );
    assert!(!log.contains("/accounts/bob/"), "{log}");
    owner_mailx_refused_for_reseller(
        &fix,
        &[
            (Method::GET, path),
            (Method::POST, path),
            (Method::DELETE, path),
        ],
    )
    .await;
}

#[tokio::test]
async fn owner_ftp_disconnect_reaches_only_the_owners_sessions() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let path = "/api/account/ftp/sessions/disconnect";
    let log = owner_tool_calls(
        &fix,
        &[
            (Method::GET, "/api/account/ftp/sessions", None),
            (Method::POST, path, Some(json!({ "target": "all" }))),
        ],
    )
    .await;
    assert!(
        log.contains("GET /accounts/alice/ftp/sessions HTTP"),
        "{log}"
    );
    assert!(
        log.contains(r#"POST /accounts/alice/ftp/sessions/disconnect HTTP/1.1 {"target":"all"}"#),
        "{log}"
    );
    assert!(!log.contains("/accounts/bob/"), "{log}");
    owner_mailx_refused_for_reseller(&fix, &[(Method::POST, path)]).await;
}

#[tokio::test]
async fn site_publisher_reaches_the_agent_only_for_the_owners_domain() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let store = &fix.base_state.store;
    let domain_of = |user: &str| {
        let acc = store.get_account(user).unwrap().unwrap();
        store.list_domains(Some(&acc.id)).unwrap()[0].id.clone()
    };
    let (alice, bob) = (domain_of("alice"), domain_of("bob"));
    let rev = "b".repeat(64);
    let view = format!("/api/domains/{alice}/site-publisher");
    let publish = format!("{view}/publish");
    let rollback = format!("{view}/rollback");
    let log = owner_tool_calls(
        &fix,
        &[
            (Method::GET, &view, None),
            (
                Method::POST,
                &publish,
                Some(json!({ "expectedRevision": rev, "draft": {} })),
            ),
            (
                Method::POST,
                &rollback,
                Some(json!({ "expectedRevision": rev })),
            ),
        ],
    )
    .await;
    assert!(
        log.contains(&format!("GET /accounts/alice/site-publisher/{alice} HTTP")),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "POST /accounts/alice/site-publisher/{alice}/publish HTTP"
        )),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "POST /accounts/alice/site-publisher/{alice}/rollback HTTP"
        )),
        "{log}"
    );

    // Bob's domain is not alice's: refused before anything reaches the host.
    let s = owner_mailx_session(&fix).await;
    let before = agent_log(&fix);
    for (method, path) in [
        (Method::GET, format!("/api/domains/{bob}/site-publisher")),
        (
            Method::POST,
            format!("/api/domains/{bob}/site-publisher/publish"),
        ),
    ] {
        let (st, res) = owner_mailx(&s, method, &path, Some(json!({}))).await;
        assert!(st.is_client_error(), "{path}: {st} {res}");
    }
    let (st, _) = owner_mailx(&s, Method::POST, &format!("{view}/delete"), Some(json!({}))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(agent_log(&fix), before, "nothing reached the host");
    owner_mailx_refused_for_reseller(&fix, &[(Method::GET, &view), (Method::POST, &publish)]).await;
}

#[tokio::test]
async fn account_git_repositories_are_saved_deployed_and_webhook_verified() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: String, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            let (st, body) = authed_request(
                router,
                EntryPoint::Xpanel,
                method,
                &path,
                cookie,
                Some(csrf),
                body,
            )
            .await;
            (st, data(body))
        }
    };
    let alice = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let saved = || {
        saved_json(
            &fix,
            &xpanel_state::paths::account_setting(
                &alice.username,
                xpanel_state::paths::AccountSetting::Git,
            ),
        )
    };
    let head = "1".repeat(40);
    let url = "https://github.com/example/app.git";

    let (st, list) = call(Method::GET, "/api/account/git".into(), None).await;
    assert_eq!(st, StatusCode::OK, "{list}");
    assert_eq!(list["repositories"], json!([]));
    assert_eq!(list["nativeAvailable"], json!(true));
    let rev = list["revision"].as_str().unwrap().to_owned();

    // Unsafe remotes and option-like values never reach the host.
    for bad in [
        json!({ "op": "clone", "path": "app", "url": "file:///etc", "expectedRevision": rev }),
        json!({ "op": "clone", "path": "app", "url": "--upload-pack=x", "expectedRevision": rev }),
        json!({ "op": "init", "path": "app", "branch": "-b", "expectedRevision": rev }),
        json!({ "op": "init", "path": "../x", "branch": "main", "expectedRevision": rev }),
        json!({ "op": "clone", "path": "app", "url": url, "expectedRevision": rev, "extra": 1 }),
    ] {
        let (st, body) = call(Method::POST, "/api/account/git".into(), Some(bad)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    }
    assert!(!agent_log(&fix).contains("POST /accounts/alice/git "));

    let clone =
        json!({ "op": "clone", "path": "repositories/app", "url": url, "expectedRevision": rev });
    let (st, cloned) = call(Method::POST, "/api/account/git".into(), Some(clone.clone())).await;
    assert_eq!(st, StatusCode::OK, "{cloned}");
    assert_eq!(cloned["repositories"], json!(["repositories/app"]));
    assert_eq!(cloned["selected"]["head"], json!(head));
    assert_eq!(
        saved()["repositories"][0]["path"],
        json!("repositories/app")
    );
    assert!(agent_log(&fix).contains(&format!(
        r#"POST /accounts/alice/git HTTP/1.1 {{"op":"clone","path":"repositories/app","url":"{url}"}}"#
    )));
    let (st, body) = call(Method::POST, "/api/account/git".into(), Some(clone)).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    let rev = cloned["revision"].as_str().unwrap().to_owned();

    let deploy = json!({ "op": "deploy", "path": "repositories/app", "expectedRevision": rev });
    let (st, deployed) = call(Method::POST, "/api/account/git".into(), Some(deploy)).await;
    assert_eq!(st, StatusCode::OK, "{deployed}");
    assert_eq!(deployed["deployed"]["commit"], json!(head));
    assert_eq!(
        saved()["repositories"][0]["releases"][0]["commit"],
        json!(head)
    );
    let rev = deployed["revision"].as_str().unwrap().to_owned();
    let rollback = |target: &str| json!({ "op": "rollback", "path": "repositories/app", "targetCommit": target, "expectedRevision": rev });
    let (st, body) = call(
        Method::POST,
        "/api/account/git".into(),
        Some(rollback(&"2".repeat(40))),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{body}");
    let (st, rolled) = call(
        Method::POST,
        "/api/account/git".into(),
        Some(rollback(&head)),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{rolled}");
    assert_eq!(rolled["releases"][0]["op"], json!("rollback"));
    assert!(agent_log(&fix).contains(&format!(
        r#"POST /accounts/alice/git HTTP/1.1 {{"op":"deploy","path":"repositories/app","targetCommit":"{head}"}}"#
    )));

    // The webhook token is shown once; only its SHA-256 is saved.
    let rev = rolled["revision"].as_str().unwrap().to_owned();
    let rotate =
        json!({ "op": "webhook-rotate", "path": "repositories/app", "expectedRevision": rev });
    let (st, rotated) = call(Method::POST, "/api/account/git".into(), Some(rotate)).await;
    assert_eq!(st, StatusCode::OK, "{rotated}");
    let hook_url = rotated["webhook"]["url"].as_str().unwrap().to_owned();
    let (hook_path, token) = hook_url.split_once("?token=").unwrap();
    let hook = &saved()["repositories"][0]["webhook"];
    assert_eq!(
        hook["tokenHash"],
        json!(hex::encode(Sha256::digest(token.as_bytes())))
    );
    assert!(!saved().to_string().contains(token));
    let webhook = |uri: String| {
        let router = router.clone();
        async move {
            let req = Request::builder()
                .method(Method::POST)
                .uri(uri)
                .header(
                    header::HOST,
                    ORIGIN_XPANEL.strip_prefix("https://").unwrap(),
                )
                .header("x-xpanel-ingress-secret", INGRESS_SECRET)
                .header("x-forwarded-proto", "https")
                .body(Body::from("{}"))
                .unwrap();
            let resp = router.oneshot(req).await.unwrap();
            let status = resp.status();
            let bytes = to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
            )
        }
    };
    let (st, body) = webhook(format!("{hook_path}?token={}", "0".repeat(48))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    let (st, body) = webhook(hook_url.clone()).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(data(body)["deployed"]["commit"], json!(head));
    assert_eq!(
        saved()["repositories"][0]["releases"]
            .as_array()
            .unwrap()
            .len(),
        3
    );

    // Another role cannot reach the account's repositories.
    let router_whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, rc, rcsrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, body) = authed_request(
        &router_whm,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/account/git",
        rc.as_deref().unwrap(),
        rcsrf.as_deref(),
        None,
    )
    .await;
    assert!(
        matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{st} {body}"
    );
    let (st, body) = call(
        Method::GET,
        "/api/account/git/view?view=tree&path=elsewhere&rev=HEAD".into(),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{body}");

    let rev = saved_rev(&saved());
    let remove = json!({ "op": "remove", "path": "repositories/app", "expectedRevision": rev });
    let (st, removed) = call(Method::POST, "/api/account/git".into(), Some(remove)).await;
    assert_eq!(st, StatusCode::OK, "{removed}");
    assert_eq!(saved()["repositories"], json!([]));
}

fn saved_rev(v: &Value) -> String {
    xpanel_state::server_settings::revision_of(v)
}

#[tokio::test]
async fn mail_configuration_backups_restore_and_reset_the_saved_policy_for_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for (method, path) in [
        (Method::GET, "/api/server/mailx-config/backups"),
        (Method::POST, "/api/server/mailx-config/backups"),
        (Method::POST, "/api/server/mailx-config/reset"),
    ] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            method,
            path,
            &cookie,
            Some(&csrf),
            Some(json!({})),
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st} {res}"
        );
    }
    assert!(
        !fix._sandbox.root.join("server/mailx/backups").exists(),
        "a reseller writes no backup"
    );

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let req = |method: Method, path: String, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                &path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };
    let (st, empty) = req(Method::GET, "/api/server/mailx-config/backups".into(), None).await;
    assert_eq!(st, StatusCode::OK, "{empty}");
    assert_eq!(
        (empty["backups"].clone(), empty["limit"].clone()),
        (json!([]), json!(20))
    );

    let relay = json!({ "enabled": true, "host": "smtp.example.net", "port": 587, "username": "relay-user" });
    let (st, saved) = req(
        Method::PUT,
        "/api/server/mailx/relay".into(),
        Some(json!({ "policy": relay, "expectedRevision": view_revision(&router, &cookie, "relay").await, "password": "relay-secret-1" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    let (st, created) = req(
        Method::POST,
        "/api/server/mailx-config/backups".into(),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    let id = created["backup"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created["backup"]["reason"], json!("manual"));
    assert!(created["backup"].get("sections").is_none(), "{created}");
    let applies = state_applies(&fix);
    assert_eq!(applies, 1, "a backup changes nothing on the host");
    let dir = fix._sandbox.root.join("server/mailx/backups");
    let file = std::fs::read_dir(&dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let on_disk: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        on_disk["sections"]["relay"]["secret"]["password"],
        json!("relay-secret-1")
    );
    let (st, one) = req(
        Method::GET,
        format!("/api/server/mailx-config/backups/{id}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{one}");
    assert_eq!(
        one["sections"]["relay"]["policy"]["host"],
        json!("smtp.example.net")
    );
    assert_eq!(
        one["sections"]["relay"]["secret"],
        Value::Null,
        "a download has no password"
    );

    let moved = json!({ "enabled": true, "host": "smtp2.example.net", "port": 587, "username": "relay-user" });
    let (st, _) = req(
        Method::PUT,
        "/api/server/mailx/relay".into(),
        Some(json!({ "policy": moved, "expectedRevision": saved["revision"], "password": null })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (_, listed) = req(Method::GET, "/api/server/mailx-config/backups".into(), None).await;
    let composite = listed["compositeRevision"].as_str().unwrap().to_owned();
    let (st, res) = req(
        Method::POST,
        "/api/server/mailx-config/restore".into(),
        Some(json!({ "backup": id, "expectedRevision": "0".repeat(64) })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    let (st, restored) = req(
        Method::POST,
        "/api/server/mailx-config/restore".into(),
        Some(json!({ "backup": id, "expectedRevision": composite })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{restored}");
    assert_eq!(restored["application"]["outcome"], json!("applied"));
    let relay_file = saved_json(&fix, "server/mailx/relay.json");
    assert_eq!(relay_file["policy"]["host"], json!("smtp.example.net"));
    assert_eq!(relay_file["secret"]["password"], json!("relay-secret-1"));
    assert_eq!(
        state_applies(&fix),
        applies + 2,
        "the change and the restore were applied"
    );
    let (_, listed) = req(Method::GET, "/api/server/mailx-config/backups".into(), None).await;
    let backups = listed["backups"].as_array().unwrap();
    assert_eq!(backups.len(), 2);
    assert!(
        backups
            .iter()
            .any(|b| b["id"] == restored["safetyBackup"] && b["reason"] == "before-restore")
    );

    // An uploaded copy carries no password: another relay user is refused, nothing changes.
    let upload = json!({ "sections": { "relay": { "section": "relay", "policy": { "enabled": true, "host": "smtp3.example.net", "port": 587, "username": "other-user" } } } });
    let (st, res) = req(
        Method::POST,
        "/api/server/mailx-config/restore".into(),
        Some(json!({ "backup": upload, "expectedRevision": listed["compositeRevision"] })),
    )
    .await;
    assert!(st.is_client_error(), "{st} {res}");
    assert_eq!(
        res["details"]["reason"],
        json!("relay_password_required"),
        "{res}"
    );

    let (st, reset) = req(
        Method::POST,
        "/api/server/mailx-config/reset".into(),
        Some(json!({ "type": "full", "expectedRevision": listed["compositeRevision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{reset}");
    let relay_file = saved_json(&fix, "server/mailx/relay.json");
    assert_eq!(relay_file["policy"]["enabled"], json!(false));
    assert_eq!(relay_file["secret"], Value::Null);
    assert_eq!(relay_file["updatedBy"], json!("reset"));
    assert_eq!(state_applies(&fix), applies + 3);
}

#[tokio::test]
async fn system_updates_and_release_package_retry_reach_the_host_jobs_for_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for (method, path) in [
        (Method::GET, "/api/server/updates/plan"),
        (Method::POST, "/api/server/updates/apply"),
        (Method::POST, "/api/server/updates/refresh"),
        (Method::GET, "/api/server/upgrade/packages"),
        (Method::POST, "/api/server/upgrade/packages/retry"),
    ] {
        let body = (method == Method::POST).then(|| json!({}));
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            method,
            path,
            &cookie,
            Some(&csrf),
            body,
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st} {res}"
        );
    }
    assert_eq!(agent_log(&fix), "", "nothing reached the host");

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let req = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };
    let (st, plan) = req(
        Method::GET,
        "/api/server/updates/plan?excludeKernel=true",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{plan}");
    assert_eq!(plan["actions"]["apply"], json!(true));
    let (st, res) = req(Method::GET, "/api/server/updates/plan?family=rhel", None).await;
    assert!(st.is_client_error(), "{st} {res}");
    let apply = json!({ "expectedRevision": plan["plan"]["revision"], "mode": "selected", "packages": ["curl"], "excludeKernel": true });
    let (st, job) = req(Method::POST, "/api/server/updates/apply", Some(apply)).await;
    assert_eq!(st, StatusCode::OK, "{job}");
    assert_eq!(job["job"]["id"], json!("job-7"));
    let (st, _) = req(Method::POST, "/api/server/updates/refresh", Some(json!({}))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, res) = req(
        Method::POST,
        "/api/server/updates/upgrade-kernel",
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{res}");

    let (st, packages) = req(Method::GET, "/api/server/upgrade/packages", None).await;
    assert_eq!(st, StatusCode::OK, "{packages}");
    assert_eq!(packages["missing"], json!(["jq"]));
    let (st, job) = req(
        Method::POST,
        "/api/server/upgrade/packages/retry",
        Some(json!({ "expectedRevision": packages["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{job}");
    assert_eq!(job["job"]["status"], json!("queued"));

    let log = agent_log(&fix);
    for line in [
        "GET /host/updates/plan?excludeKernel=true HTTP/1.1 \n",
        r#"POST /host/updates/apply HTTP/1.1 {"excludeKernel":true,"expectedRevision":"2222222222222222222222222222222222222222222222222222222222222222","mode":"selected","packages":["curl"]}"#,
        "POST /host/updates/refresh HTTP/1.1 {}",
        "GET /host/upgrade/packages HTTP/1.1 \n",
        r#"POST /host/upgrade/packages/retry HTTP/1.1 {"expectedRevision":"1111111111111111111111111111111111111111111111111111111111111111"}"#,
    ] {
        assert!(log.contains(line), "{line} not in {log}");
    }
    assert!(!log.contains("upgrade-kernel"), "{log}");
    assert!(!log.contains("family=rhel"), "{log}");
}

#[tokio::test]
async fn campaign_start_and_flow_activation_ask_the_host_first_and_stay_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let marketing = "server/mail/marketing.json";
    let seeded = json!({
        "version": 1,
        "groups": [{ "id": "g1", "name": "News" }],
        "subscribers": [],
        "suppressed": [],
        "templates": [{ "id": "t1", "name": "Welcome", "subject": "Hi", "text": "Hello", "html": "" }],
        "campaigns": [{
            "id": "c1", "name": "Launch", "fromAddress": "news@alice.example.test", "fromName": "Shop",
            "subject": "", "groupId": "g1", "templateId": "t1", "ratePerMinute": 30,
            "scheduledAt": "2999-01-01T00:00:00.000Z", "status": "draft", "createdAt": "2026-12-16T00:00:00.000Z",
        }],
        "flows": [{
            "id": "f1", "name": "Welcome", "groupId": "g1", "fromAddress": "news@alice.example.test",
            "fromName": "Shop", "enabled": false, "steps": [{ "type": "send", "templateId": "t1" }],
        }],
    });
    let path = fix._sandbox.root.join(marketing);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, seeded.to_string()).unwrap();

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for (path, body) in [
        (
            "/api/server/mail/marketing/campaigns/start",
            json!({ "id": "c1" }),
        ),
        (
            "/api/server/mail/marketing/flows/toggle",
            json!({ "id": "f1" }),
        ),
    ] {
        let mut body = body;
        body["expectedRevision"] = json!("x");
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            Method::POST,
            path,
            &cookie,
            Some(&csrf),
            Some(body),
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st} {res}"
        );
    }
    assert_eq!(saved_json(&fix, marketing), seeded);
    assert!(!agent_log(&fix).contains("/host/mail/marketing/prepare"));

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let op = |name: &str, id: &str, revision: &Value| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        let body = json!({ "id": id, "expectedRevision": revision });
        let path = format!("/api/server/mail/marketing/{name}");
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                Method::POST,
                &path,
                &cookie,
                Some(&csrf),
                Some(body),
            )
            .await
        }
    };
    let prepared = |fix: &TestFixture| {
        agent_log(fix)
            .matches("POST /host/mail/marketing/prepare ")
            .count()
    };
    let (st, view) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/mail/marketing",
        &cookie,
        Some(&csrf),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");

    // A campaign with a future time waits for it; the host is asked before anything is saved.
    let (st, view) = op("campaigns/start", "c1", &view["revision"]).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(prepared(&fix), 1);
    let saved = saved_json(&fix, marketing);
    assert_eq!(saved["campaigns"][0]["status"], "scheduled");
    assert_eq!(saved["origin"], ORIGIN_XWHM);
    assert_eq!(view["campaigns"][0]["status"], "scheduled");

    // Turning a flow on asks the host; turning it off does not.
    let (st, view) = op("flows/toggle", "f1", &view["revision"]).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(prepared(&fix), 2);
    assert_eq!(saved_json(&fix, marketing)["flows"][0]["enabled"], true);
    let (st, view) = op("flows/toggle", "f1", &view["revision"]).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(prepared(&fix), 2);
    assert_eq!(saved_json(&fix, marketing)["flows"][0]["enabled"], false);
    assert!(
        !agent_log(&fix).contains("POST /state/apply "),
        "campaign data stays in the panel"
    );
}

#[tokio::test]
async fn resellers_list_only_their_own_ip_addresses() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let store = test_store(&fix);
    add_pool_ip(&fix, "198.51.100.20", IpRole::Dedicated);
    let b_owned = add_pool_ip(&fix, "198.51.100.21", IpRole::Dedicated);
    let a_owned = add_pool_ip(&fix, "198.51.100.22", IpRole::Dedicated);
    let reseller_a = store
        .list_resellers()
        .unwrap()
        .into_iter()
        .find(|r| r.username == "resellera")
        .unwrap()
        .id;
    let mut pool = store.get_ip_pool().unwrap();
    for e in &mut pool {
        if e.id == b_owned {
            (e.owner_kind, e.owner_id) = (IpOwnerKind::Reseller, Some(fix.reseller_b_id.clone()));
        }
        if e.id == a_owned {
            (e.owner_kind, e.owner_id) = (IpOwnerKind::Reseller, Some(reseller_a.clone()));
        }
    }
    store
        .save_ip_pool(&pool, &MutationOptions::default())
        .unwrap();

    let list = |user: &'static str| {
        let router = router.clone();
        async move {
            let (_, cookie, csrf, _) =
                login_portal(&router, EntryPoint::Xwhm, user, TEST_PASSWORD).await;
            let (st, res) = authed_request(
                &router,
                EntryPoint::Xwhm,
                Method::GET,
                "/api/ips",
                &cookie.unwrap(),
                Some(&csrf.unwrap()),
                None,
            )
            .await;
            assert_eq!(st, StatusCode::OK, "{res}");
            let mut seen: Vec<String> = res["ips"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["address"].as_str().unwrap().to_owned())
                .collect();
            seen.sort();
            seen
        }
    };
    assert_eq!(list("resellera").await, ["198.51.100.22", "203.0.113.10"]);
    assert_eq!(list("resellerb").await, ["198.51.100.21", "203.0.113.10"]);
    assert_eq!(
        list("root").await,
        [
            "198.51.100.20",
            "198.51.100.21",
            "198.51.100.22",
            "203.0.113.10"
        ]
    );
}

#[tokio::test]
async fn default_index_order_is_previewed_saved_reset_and_applied_for_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let page = "/api/server/default-index/alice.example.test";
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for (method, path) in [
        (Method::GET, "/api/server/default-index".to_owned()),
        (Method::GET, page.to_owned()),
        (Method::PUT, page.to_owned()),
        (Method::POST, format!("{page}/reset")),
    ] {
        let body = (method != Method::GET).then(|| json!({}));
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            method,
            &path,
            &cookie,
            Some(&csrf),
            body,
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st} {res}"
        );
    }

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let req = |method: Method, path: String, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                &path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };
    let (st, list) = req(Method::GET, "/api/server/default-index".into(), None).await;
    assert_eq!(st, StatusCode::OK, "{list}");
    assert_eq!(list["source"], json!("saved-domain-configuration"));
    assert!(
        list["domains"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["name"] == "alice.example.test"
                && d["kind"] == "primary"
                && d["siteType"].is_string()),
        "{list}"
    );
    let (st, detail) = req(Method::GET, page.into(), None).await;
    assert_eq!(st, StatusCode::OK, "{detail}");
    assert_eq!(
        detail["configuration"]["indexFiles"],
        json!(["index.php", "index.html", "index.htm"])
    );
    assert_eq!(detail["configuration"]["explicit"], json!(false));
    assert_eq!(detail["configuration"]["engine"], json!("apache"));
    assert_eq!(
        detail["actions"],
        json!({ "preview": true, "save": true, "reset": true })
    );
    let revision = detail["configuration"]["revision"].clone();

    let (st, preview) = req(
        Method::POST,
        format!("{page}/preview"),
        Some(json!({ "expectedRevision": revision, "indexFiles": "home.html, index.php" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{preview}");
    assert_eq!(
        preview["preview"]["lines"],
        json!([
            "DirectoryIndex disabled",
            "DirectoryIndex home.html index.php"
        ])
    );
    assert_eq!(state_applies(&fix), 0, "a preview changes nothing");
    let (st, res) = req(
        Method::POST,
        format!("{page}/preview"),
        Some(json!({ "expectedRevision": revision, "indexFiles": "../x" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");

    let save = |rev: Value, confirmation: &str| json!({ "expectedRevision": rev, "indexFiles": "home.html, index.php", "confirmation": confirmation });
    let (st, res) = req(
        Method::PUT,
        page.into(),
        Some(save(json!("0".repeat(64)), "alice.example.test")),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    let (st, res) = req(
        Method::PUT,
        page.into(),
        Some(save(revision.clone(), "other.example.test")),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    assert_eq!(state_applies(&fix), 0);

    let (st, saved) = req(
        Method::PUT,
        page.into(),
        Some(save(revision.clone(), "alice.example.test")),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(
        saved["configuration"]["indexFiles"],
        json!(["home.html", "index.php"])
    );
    assert_eq!(saved["configuration"]["explicit"], json!(true));
    assert_eq!(
        saved["application"]["status"],
        json!("global_configuration_applied")
    );
    assert_ne!(saved["configuration"]["revision"], revision);
    assert_eq!(state_applies(&fix), 1, "the saved order is applied");
    let stored = |fix: &TestFixture| {
        test_store(fix)
            .list_domains(None)
            .unwrap()
            .into_iter()
            .find(|d| d.name == "alice.example.test")
            .unwrap()
            .index_files
    };
    assert_eq!(
        stored(&fix),
        Some(vec!["home.html".to_owned(), "index.php".to_owned()])
    );

    let (st, res) = req(
        Method::POST,
        format!("{page}/reset"),
        Some(json!({ "expectedRevision": revision, "confirmation": "alice.example.test" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "a stale reset is refused: {res}");
    let (st, reset) = req(
        Method::POST,
        format!("{page}/reset"),
        Some(json!({ "expectedRevision": saved["configuration"]["revision"], "confirmation": "alice.example.test" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{reset}");
    assert_eq!(reset["configuration"]["explicit"], json!(false));
    assert_eq!(stored(&fix), None);
    assert_eq!(state_applies(&fix), 2);
}

#[tokio::test]
async fn demo_mode_list_is_saved_by_root_and_refuses_every_change_of_a_demo_account() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let alice_id = test_store(&fix).get_account("alice").unwrap().unwrap().id;
    let xwhm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for method in [Method::GET, Method::PUT] {
        let body = (method == Method::PUT)
            .then(|| json!({ "accountIds": [], "expectedRevision": "0".repeat(64) }));
        let (st, res) = authed_request(
            &xwhm,
            EntryPoint::Xwhm,
            method,
            "/api/server/demo-mode",
            &cookie,
            Some(&csrf),
            body,
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{st} {res}"
        );
    }

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let root = |method: Method, body: Option<Value>| {
        let (router, cookie, csrf) = (xwhm.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                "/api/server/demo-mode",
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };
    let (st, first) = root(Method::GET, None).await;
    assert_eq!(st, StatusCode::OK, "{first}");
    assert_eq!(
        (&first["state"], &first["accountIds"], &first["updatedAt"]),
        (&json!("default"), &json!([]), &Value::Null)
    );
    assert!(
        first["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == json!(alice_id)
                && a["username"] == "alice"
                && a["primaryDomain"] == "alice.example.test"
                && a["status"] == "active"),
        "{first}"
    );
    for (body, reason) in [
        (
            json!({ "accountIds": [alice_id], "expectedRevision": first["revision"], "extra": 1 }),
            Value::Null,
        ),
        (
            json!({ "accountIds": [alice_id, alice_id], "expectedRevision": first["revision"] }),
            Value::Null,
        ),
        (
            json!({ "accountIds": ["cccccccc-cccc-4ccc-8ccc-cccccccccccc"], "expectedRevision": first["revision"] }),
            json!("unknown_account"),
        ),
    ] {
        let (st, res) = root(Method::PUT, Some(body)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
        if !reason.is_null() {
            assert_eq!(res["details"]["reason"], reason, "{res}");
        }
    }
    let (st, res) = root(
        Method::PUT,
        Some(json!({ "accountIds": [alice_id], "expectedRevision": "0".repeat(64) })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    let (st, saved) = root(
        Method::PUT,
        Some(json!({ "accountIds": [alice_id], "expectedRevision": first["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["state"], json!("saved"));
    assert_eq!(saved["accountIds"], json!([alice_id]));
    let file = saved_json(&fix, "server/panel/demo-mode.json");
    assert_eq!(file["version"], json!(1));
    assert_eq!(file["accountIds"], json!([alice_id]));
    assert_eq!(state_applies(&fix), 0, "demo mode is panel state only");

    let xpanel = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let alice = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (xpanel.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xpanel,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };
    let (st, prefs) = alice(Method::GET, "/api/account/preferences", None).await;
    assert_eq!(st, StatusCode::OK, "reads stay open: {prefs}");
    let change = json!({ "contactEmail": "changed@alice.example.test", "currentPassword": TEST_PASSWORD, "expectedRevision": prefs["revision"] });
    let (st, res) = alice(
        Method::PATCH,
        "/api/account/preferences",
        Some(change.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{res}");
    assert_eq!(res["details"]["reason"], json!("demo_mode_readonly"));
    let (st, res) = alice(
        Method::POST,
        "/api/accounts/alice/files",
        Some(json!({ "op": "write", "path": "public_html/index.html", "content": "x" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{res}");
    assert_eq!(res["details"]["reason"], json!("demo_mode_readonly"));
    let (_, res) = alice(
        Method::POST,
        "/api/accounts/alice/files",
        Some(json!({ "op": "list", "path": "public_html" })),
    )
    .await;
    assert_ne!(
        res["details"]["reason"],
        json!("demo_mode_readonly"),
        "a file listing is a read"
    );
    assert!(
        !agent_log(&fix).contains("\"op\":\"write\""),
        "nothing reached the host"
    );
    assert_eq!(
        test_store(&fix)
            .get_account("alice")
            .unwrap()
            .unwrap()
            .contact_email,
        "alice@example.test"
    );

    // A list that cannot be verified refuses every user change.
    std::fs::write(
        fix._sandbox.root.join("server/panel/demo-mode.json"),
        r#"{"version":1,"accountIds":["not-an-id"],"updatedAt":"x"}"#,
    )
    .unwrap();
    let (st, res) = alice(
        Method::PATCH,
        "/api/account/preferences",
        Some(change.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{res}");
    assert_eq!(res["details"]["reason"], json!("demo_mode_unverified"));
    let (st, view) = root(Method::GET, None).await;
    assert_eq!((st, &view["state"]), (StatusCode::OK, &json!("invalid")));

    std::fs::remove_file(fix._sandbox.root.join("server/panel/demo-mode.json")).unwrap();
    let (_, res) = alice(Method::PATCH, "/api/account/preferences", Some(change)).await;
    assert_ne!(
        res["details"]["reason"],
        json!("demo_mode_readonly"),
        "{res}"
    );
    assert_ne!(
        res["details"]["reason"],
        json!("demo_mode_unverified"),
        "{res}"
    );
}

#[tokio::test]
async fn developer_diagnostics_read_as_the_session_and_project_only_safe_fields() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xwhm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, res) = authed_request(
        &xwhm,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/panel/developer",
        &cookie.unwrap(),
        Some(&csrf.unwrap()),
        Some(json!({ "operation": "identity" })),
    )
    .await;
    assert!(
        matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{st} {res}"
    );

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let root = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (xwhm.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };
    let (st, overview) = root(Method::GET, "/api/server/panel/developer", None).await;
    assert_eq!(st, StatusCode::OK, "{overview}");
    assert_eq!(overview["surface"], json!("xwhm"));
    assert!(
        overview["operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["operation"] == "tokens" && o["path"] == "/api/server/panel/api-tokens"),
        "{overview}"
    );
    let (st, token) = root(
        Method::POST,
        "/api/server/panel/api-tokens",
        Some(json!({ "name": "ci-deploy", "scopes": ["*"], "expiresInDays": 30 })),
    )
    .await;
    assert!(st.is_success(), "{token}");

    let (st, identity) = root(
        Method::POST,
        "/api/server/panel/developer",
        Some(json!({ "operation": "identity" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{identity}");
    assert_eq!(
        (
            &identity["operation"],
            &identity["state"],
            &identity["status"]
        ),
        (&json!("identity"), &json!("read"), &json!(200))
    );
    assert_eq!(
        identity["request"],
        json!({ "method": "GET", "path": "/api/auth/me" })
    );
    assert_eq!(
        identity["fields"],
        json!([{ "key": "username", "value": "root" }, { "key": "role", "value": "root" }])
    );
    assert!(identity["observedAt"].is_string());
    assert!(!identity.to_string().contains(&csrf), "no CSRF token");

    let (st, prefs) = root(
        Method::POST,
        "/api/server/panel/developer",
        Some(json!({ "operation": "preferences" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{prefs}");
    assert_eq!(
        prefs["fields"][0],
        json!({ "key": "preferenceState", "value": "default" })
    );

    let (st, tokens) = root(
        Method::POST,
        "/api/server/panel/developer",
        Some(json!({ "operation": "tokens" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{tokens}");
    assert_eq!(
        tokens["fields"],
        json!([{ "key": "tokenCount", "value": "1" }])
    );
    assert_eq!(tokens["tokens"][0]["name"], json!("ci-deploy"));
    assert_eq!(tokens["tokens"][0]["scopes"], json!(["*"]));
    assert!(tokens["tokens"][0].get("id").is_none(), "{tokens}");

    for body in [
        json!({ "operation": "files" }),
        json!({ "operation": "identity", "path": "/api/accounts" }),
    ] {
        let (st, res) = root(Method::POST, "/api/server/panel/developer", Some(body)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    }

    let xpanel = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let (st, res) = authed_request(
        &xpanel,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/developer",
        &cookie,
        Some(&csrf),
        Some(json!({ "operation": "tokens" })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "tokens are outside the account surface: {res}"
    );
    let (st, res) = authed_request(
        &xpanel,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/developer",
        &cookie,
        Some(&csrf),
        Some(json!({ "operation": "preferences" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(
        res["fields"],
        json!([{ "key": "contactEmail", "value": "alice@example.test" }])
    );

    let db = fix.base_state.db.clone().unwrap();
    let audit = xpanel_db::repos::audit::list_audit(&db, &Default::default()).unwrap();
    let audit = serde_json::to_string(&audit).unwrap();
    assert!(audit.contains("developer.explorer.read"), "{audit}");
    assert!(
        !audit.contains("alice@example.test"),
        "no read content is audited"
    );
}

#[tokio::test]
async fn proxy_projects_never_take_names_under_another_owner() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    fs::create_dir_all(fix._sandbox.root.join("server")).unwrap();
    fs::write(
        fix._sandbox.root.join("server/ops-domain-forwards.json"),
        json!({ "forwards": [{ "domain": "old.example.org", "url": "https://new.example.org/", "ip": "198.51.100.30", "createdAt": "2026-12-16T00:00:00.000Z" }] }).to_string(),
    )
    .unwrap();
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let alice = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let rel = xpanel_state::paths::account_setting(
        &alice.username,
        xpanel_state::paths::AccountSetting::EdgeProxyProjects,
    );
    let call = |method: Method, payload: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            let (st, b) = authed_request(
                &router,
                EntryPoint::Xpanel,
                method,
                "/api/account/proxy-projects",
                &cookie,
                Some(&csrf),
                payload,
            )
            .await;
            (st, data(b))
        }
    };
    let (_, view) = call(Method::GET, None).await;
    let r0 = view["revision"].clone();
    let applies_before = state_applies(&fix);
    // Bob's site name and everything under it, a WHM forward and the server hostname (and names
    // under them) belong to someone else.
    for domain in [
        "shop.foreign.example.test",
        "a.b.foreign.example.test",
        "old.example.org",
        "x.old.example.org",
        "panel.example.test",
        "api.panel.example.test",
    ] {
        let (st, body) = call(
            Method::POST,
            Some(json!({ "expectedRevision": r0, "name": "Grab", "domains": [domain], "target": "http://198.51.100.7:8081" })),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT, "{domain} {body}");
        assert_eq!(
            body["details"]["fields"][0]["code"],
            json!("domain_taken"),
            "{domain} {body}"
        );
        assert_eq!(body["details"]["stateChanged"], json!(false));
    }
    assert_eq!(saved_json(&fix, &rel), Value::Null);
    assert_eq!(state_applies(&fix), applies_before);

    // A name under the account's own site is the account's to proxy.
    let (st, created) = call(
        Method::POST,
        Some(json!({ "expectedRevision": r0, "name": "Own", "domains": ["api.alice.example.test"], "target": "http://198.51.100.7:8081" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    assert_eq!(
        saved_json(&fix, &rel)["projects"][0]["domains"],
        json!(["api.alice.example.test"])
    );
    assert_eq!(state_applies(&fix), applies_before + 1);
}

#[tokio::test]
async fn git_webhooks_take_a_header_token_through_the_index_and_the_viewer_query_is_decoded_once() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: String, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            let (st, body) = authed_request(
                router,
                EntryPoint::Xpanel,
                method,
                &path,
                cookie,
                Some(csrf),
                body,
            )
            .await;
            (st, data(body))
        }
    };
    let alice = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let (_, list) = call(Method::GET, "/api/account/git".into(), None).await;
    let rev = list["revision"].as_str().unwrap().to_owned();
    let clone = json!({ "op": "clone", "path": "repositories/app", "url": "https://github.com/example/app.git", "expectedRevision": rev });
    let (st, cloned) = call(Method::POST, "/api/account/git".into(), Some(clone)).await;
    assert_eq!(st, StatusCode::OK, "{cloned}");
    let rotate = json!({ "op": "webhook-rotate", "path": "repositories/app", "expectedRevision": cloned["revision"] });
    let (st, rotated) = call(Method::POST, "/api/account/git".into(), Some(rotate)).await;
    assert_eq!(st, StatusCode::OK, "{rotated}");
    let hook_url = rotated["webhook"]["url"].as_str().unwrap().to_owned();
    let (hook_path, token) = hook_url.split_once("?token=").unwrap();
    let hook_id = hook_path.rsplit('/').next().unwrap().to_owned();
    // The index names the account of the webhook id.
    let index = format!("server/git-webhooks/{hook_id}.json");
    assert_eq!(saved_json(&fix, &index), json!({ "accountId": alice.id }));

    let webhook = |token: String| {
        let (router, uri) = (router.clone(), hook_path.to_owned());
        async move {
            let req = Request::builder()
                .method(Method::POST)
                .uri(uri)
                .header(
                    header::HOST,
                    ORIGIN_XPANEL.strip_prefix("https://").unwrap(),
                )
                .header("x-xpanel-ingress-secret", INGRESS_SECRET)
                .header("x-forwarded-proto", "https")
                .header("x-xpanel-token", token)
                .body(Body::from("{}"))
                .unwrap();
            router.oneshot(req).await.unwrap().status()
        }
    };
    // The token in a header, with no query, deploys; a wrong one is refused.
    assert_eq!(webhook("0".repeat(48)).await, StatusCode::FORBIDDEN);
    assert_eq!(webhook(token.to_owned()).await, StatusCode::OK);

    // The viewer: a field given twice never reaches the host, and the forwarded query is the
    // decoded one, encoded again.
    let before = agent_log(&fix);
    let (st, body) = call(
        Method::GET,
        "/api/account/git/view?view=tree&path=repositories/app&pat%68=elsewhere".into(),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(agent_log(&fix), before);
    let _ = call(
        Method::GET,
        "/api/account/git/view?view=tree&path=repositories%2Fapp&rev=HEAD".into(),
        None,
    )
    .await;
    assert!(
        agent_log(&fix)
            .contains("GET /accounts/alice/git/view?path=repositories%2Fapp&rev=HEAD&view=tree "),
        "{}",
        agent_log(&fix)
    );

    // Removing the repository removes its index entry, and the token stops working.
    let rev = xpanel_state::server_settings::revision_of(&saved_json(
        &fix,
        &xpanel_state::paths::account_setting(
            &alice.username,
            xpanel_state::paths::AccountSetting::Git,
        ),
    ));
    let remove = json!({ "op": "remove", "path": "repositories/app", "expectedRevision": rev });
    let (st, removed) = call(Method::POST, "/api/account/git".into(), Some(remove)).await;
    assert_eq!(st, StatusCode::OK, "{removed}");
    assert_eq!(saved_json(&fix, &index), Value::Null);
    assert_eq!(webhook(token.to_owned()).await, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn email_disk_usage_and_device_setup_forward_only_the_named_mailbox() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_mailbox(&fix, "alice", "info@alice.example.test");
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xpanel,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };
    let (st, res) = call(
        Method::GET,
        "/api/account/email/disk-usage?mailbox=info%40alice.example.test",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let cleanup = json!({ "mailbox": "info@alice.example.test", "preset": "trash_30d" });
    let (st, res) = call(
        Method::POST,
        "/api/account/email/disk-usage/cleanup",
        Some(cleanup),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let (st, res) = call(
        Method::GET,
        "/api/account/email/connect-devices?mailbox=info%40alice.example.test",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let send = json!({ "mailbox": "info@alice.example.test", "email": "alice@example.test" });
    let (st, res) = call(
        Method::POST,
        "/api/account/email/connect-devices/send-instructions",
        Some(send),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let log = agent_log(&fix);
    assert!(
        log.contains("GET /accounts/alice/email/disk-usage?mailbox=info%40alice.example.test "),
        "{log}"
    );
    assert!(
        log.contains(r#"POST /accounts/alice/email/disk-usage/cleanup HTTP/1.1 {"mailbox":"info@alice.example.test","preset":"trash_30d"}"#),
        "{log}"
    );
    let alice = test_store(&fix).get_account("alice").unwrap().unwrap().id;
    assert!(
        log.contains(&format!(
            r#"POST /mail/op/account.email.connect_devices HTTP/1.1 {{"accountId":"{alice}","mailbox":"info@alice.example.test"}}"#
        )),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            r#"POST /mail/op/account.email.connect_devices.send HTTP/1.1 {{"accountId":"{alice}","body":{{"email":"alice@example.test","mailbox":"info@alice.example.test"}}}}"#
        )),
        "{log}"
    );

    // Only the mailbox selector is read; the server administrator has no mailbox here.
    let before = agent_log(&fix).lines().count();
    let (st, _) = call(
        Method::GET,
        "/api/account/email/connect-devices?mailbox=a&x=1",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (st, body) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/account/email/disk-usage/cleanup",
        &rc.unwrap(),
        rx.as_deref(),
        Some(json!({ "mailbox": "info@alice.example.test", "preset": "trash_all" })),
    )
    .await;
    assert!(st.is_client_error(), "{st} {body}");
    assert_eq!(agent_log(&fix).lines().count(), before);
}

#[tokio::test]
async fn ssh_key_removal_forwards_the_fingerprint_and_revision_and_returns_the_full_view() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let body = json!({
        "expectedRevision": "1111111111111111111111111111111111111111111111111111111111111111",
        "fingerprint": "SHA256:11/Y0rGkg3DxIaiSvr2vuLO+y2rprJXAIs7ZJ7qC3hc",
    });
    let (st, view) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::DELETE,
        "/api/account/ssh/keys",
        &cookie.unwrap(),
        csrf.as_deref(),
        Some(body),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    let view = data(view);
    assert_eq!(view["capacity"]["maxKeys"], 100);
    assert_eq!(view["login"]["port"], 22);
    assert_eq!(view["file"]["revision"].as_str().map(str::len), Some(64));
    let log = agent_log(&fix);
    assert!(
        log.contains(r#"DELETE /accounts/alice/ssh/keys HTTP/1.1 {"expectedRevision":"1111111111111111111111111111111111111111111111111111111111111111","fingerprint":"SHA256:11/Y0rGkg3DxIaiSvr2vuLO+y2rprJXAIs7ZJ7qC3hc"}"#),
        "{log}"
    );

    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let before = agent_log(&fix).lines().count();
    let (st, _) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::DELETE,
        "/api/account/ssh/keys",
        &rc.unwrap(),
        rx.as_deref(),
        Some(json!({ "expectedRevision": "x", "fingerprint": "y" })),
    )
    .await;
    assert!(st.is_client_error(), "{st}");
    assert_eq!(agent_log(&fix).lines().count(), before);
}

#[tokio::test]
async fn cron_preview_list_and_mailto_report_the_timer_calendar_with_revisions() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let store = test_store(&fix);
    let alice = store.get_account("alice").unwrap().unwrap().id;
    store
        .create_cron_job(
            &alice,
            "30 2 * * 1-5",
            "/bin/true",
            "nightly",
            true,
            Some(120),
            &MutationOptions::default(),
        )
        .unwrap();
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            let (st, b) = authed_request(
                &router,
                EntryPoint::Xpanel,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await;
            (st, data(b))
        }
    };

    let (st, preview) = call(
        Method::POST,
        "/api/account/cron/preview",
        Some(json!({ "schedule": "@daily", "count": 3 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{preview}");
    assert_eq!(preview["expandedSchedule"], "0 0 * * *");
    assert_eq!(preview["onCalendar"], json!(["*-*-* 0:0:00"]));
    let runs: Vec<&str> = preview["nextRuns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.as_str().unwrap())
        .collect();
    assert_eq!(runs.len(), 3);
    assert!(runs.windows(2).all(|w| w[0] < w[1]), "{runs:?}");
    assert!(preview["timezone"].is_string());
    let (st, _) = call(
        Method::POST,
        "/api/account/cron/preview",
        Some(json!({ "schedule": "61 * * * *" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, list) = call(Method::GET, "/api/account/cron", None).await;
    assert_eq!(st, StatusCode::OK, "{list}");
    assert_eq!(list["jobs"][0]["maxRuntimeSec"], 120);
    assert_eq!(
        list["jobs"][0]["onCalendar"],
        json!(["Mon..Fri *-*-* 2:30:00"])
    );
    assert_eq!(list["jobs"][0]["scheduleSupported"], true);

    let (st, mailto) = call(Method::GET, "/api/account/cron/mailto", None).await;
    assert_eq!(st, StatusCode::OK, "{mailto}");
    let stale =
        json!({ "expectedRevision": "stale", "mailto": "ops@example.test", "mode": "always" });
    let (st, _) = call(Method::PUT, "/api/account/cron/mailto", Some(stale)).await;
    assert_eq!(st, StatusCode::CONFLICT);
    let put = json!({ "expectedRevision": mailto["revision"], "mailto": "ops@example.test", "mode": "always" });
    let (st, saved) = call(Method::PUT, "/api/account/cron/mailto", Some(put)).await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["mailto"], "ops@example.test");
    assert_ne!(saved["revision"], mailto["revision"]);
    let (_, again) = call(Method::GET, "/api/account/cron/mailto", None).await;
    assert_eq!(again["revision"], saved["revision"]);
    assert_eq!(
        saved_json(&fix, &format!("server/cron/mailto/{alice}.json"))["mode"],
        "always"
    );

    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (st, _) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/account/cron/preview",
        &rc.unwrap(),
        rx.as_deref(),
        Some(json!({ "schedule": "@daily" })),
    )
    .await;
    assert!(st.is_client_error(), "{st}");
}

#[tokio::test]
async fn dav_connection_reads_saved_state_for_the_owner() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_mailbox(&fix, "alice", "info@alice.example.test");
    let store = test_store(&fix);
    let alice = store.get_account("alice").unwrap().unwrap().id;
    let cert_id = Uuid::new_v4().to_string();
    let cert: xpanel_state::NewCertificate = serde_json::from_value(json!({
        "id": cert_id, "accountId": alice, "names": ["alice.example.test"], "source": "upload",
        "notAfter": "2027-12-16T00:00:00.000Z",
        "certPath": format!("/etc/xpanel/ssl/{cert_id}/fullchain.pem"),
        "keyPath": format!("/etc/xpanel/ssl/{cert_id}/privkey.pem"),
    }))
    .unwrap();
    store
        .upsert_certificate(&cert, &MutationOptions::default())
        .unwrap();
    let mailbox_id = store
        .list_service_users(Some(&alice))
        .unwrap()
        .into_iter()
        .find(|u| u.login == "info@alice.example.test")
        .unwrap()
        .id;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            let (st, b) = authed_request(
                &router,
                EntryPoint::Xpanel,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await;
            (st, data(b))
        }
    };

    let (st, dav) = call(
        Method::GET,
        "/api/account/calendars-contacts/connection",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{dav}");
    assert_eq!(dav["port"], 2080);
    assert_eq!(dav["unsecuredDomains"], json!([]));
    assert_eq!(dav["principals"][0]["kind"], "main");
    assert_eq!(
        dav["principals"][0]["principal"],
        "https://alice.example.test:2080/main/"
    );
    assert_eq!(dav["principals"][1]["login"], "info@alice.example.test");
    assert_eq!(
        dav["principals"][1]["addressBook"],
        format!("https://alice.example.test:2080/{mailbox_id}/addressbook/")
    );
    assert_eq!(
        dav["principals"][1]["profile"],
        format!(
            "/api/account/calendars-contacts/connection/apple.mobileconfig?principal={mailbox_id}"
        )
    );

    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (st, _) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/account/calendars-contacts/connection",
        &rc.unwrap(),
        rx.as_deref(),
        None,
    )
    .await;
    assert!(st.is_client_error(), "{st}");
}

#[tokio::test]
async fn webmail_requests_reach_the_agent_in_the_shape_the_pages_send() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_mailbox(&fix, "alice", "inbox@alice.example.test");
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xmail));
    let (st, cookie, csrf, _) = login_portal(
        &router,
        EntryPoint::Xmail,
        "inbox@alice.example.test",
        TEST_PASSWORD,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            let (st, body) = authed_request(
                router,
                EntryPoint::Xmail,
                method,
                path,
                cookie,
                Some(csrf),
                body,
            )
            .await;
            (st, data(body))
        }
    };
    let rev = "a".repeat(64);

    let draft = json!({ "to": "b@x.test", "cc": "", "bcc": "", "subject": "S", "text": "T",
        "identityId": "0b6f7d4e-1c2a-4b3d-8e9f-0a1b2c3d4e5f", "expectedIdentityRevision": rev,
        "expectedDraft": { "uid": 4, "uidValidity": 9, "revision": "g" } });
    let (st, _) = call(Method::POST, "/api/webmail/drafts", Some(draft)).await;
    assert_eq!(st, StatusCode::OK);
    let send = json!({ "to": "b@x.test", "cc": "", "bcc": "", "subject": "S", "text": "T",
        "html": "<p>T</p>", "identityId": "0b6f7d4e-1c2a-4b3d-8e9f-0a1b2c3d4e5f",
        "expectedIdentityRevision": rev,
        "attachments": [{ "filename": "a.txt", "contentType": "text/plain", "contentBase64": "aA==" }] });
    let (st, _) = call(Method::POST, "/api/webmail/send", Some(send)).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call(
        Method::POST,
        "/api/webmail/send",
        Some(json!({ "to": "b@x.test", "textBody": "T" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "the old field name is refused");

    let (st, _) = call(
        Method::POST,
        "/api/webmail/folders",
        Some(json!({ "name": "Work", "parent": null })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = call(
        Method::POST,
        "/api/webmail/folders/rename",
        Some(json!({ "folder": "Work", "name": "Jobs" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call(
        Method::POST,
        "/api/webmail/folders/delete",
        Some(json!({ "folder": "Jobs", "confirm": { "folder": "Jobs", "messages": 2 } })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call(
        Method::POST,
        "/api/webmail/folders/rename",
        Some(json!({ "folder": "Work", "newName": "x" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let identity = json!({ "displayName": "Inbox", "email": "inbox@alice.example.test", "replyTo": "",
        "textSignature": "-- \nInbox", "htmlSignature": "<b>Inbox</b>", "isDefault": true });
    let (st, _) = call(Method::POST, "/api/webmail/identities", Some(identity)).await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, _) = call(
        Method::DELETE,
        "/api/webmail/contacts/c1",
        Some(json!({ "expectedRevision": rev })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call(Method::PATCH, "/api/webmail/contacts/c1",
        Some(json!({ "fullName": "Ann", "email": "ann@x.test", "phone": "", "organization": "", "title": "", "expectedRevision": rev }))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call(
        Method::POST,
        "/api/webmail/contacts/import",
        Some(json!({ "vcard": "BEGIN:VCARD\r\nFN:Ann\r\nEND:VCARD\r\n" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, exported) = call(Method::GET, "/api/webmail/contacts/export", None).await;
    assert_eq!(st, StatusCode::OK, "{exported}");
    let (st, _) = call(Method::GET, "/api/webmail/contacts/c1/export", None).await;
    assert_eq!(st, StatusCode::OK);

    let (st, forwarders) = call(Method::GET, "/api/webmail/forwarders", None).await;
    assert_eq!(st, StatusCode::OK, "{forwarders}");
    assert_eq!(
        forwarders["application"],
        Value::Null,
        "no forwarding, no host state"
    );
    let (st, vacation) = call(Method::GET, "/api/webmail/vacation", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(vacation["application"]["state"], "applied");
    let mut put = json!({ "enabled": true, "subject": "Away", "body": "Back.", "htmlBody": "",
        "startDate": null, "endDate": null, "replyIntervalHours": 48 });
    put["expectedRevision"] = vacation["revision"].clone();
    let (st, _) = call(Method::PUT, "/api/webmail/vacation", Some(put)).await;
    assert_eq!(st, StatusCode::OK);
    let (_, after) = call(Method::GET, "/api/webmail/vacation", None).await;
    assert_eq!(
        after["application"]["state"], "pending",
        "no generation holds the new record"
    );
    assert!(after["application"]["reason"].as_str().is_some());

    let log = std::fs::read_to_string(fix._sandbox.root.join("agent-drops.log")).unwrap();
    let line = |op: &str| {
        log.lines()
            .filter(|l| l.contains(&format!("POST /mail/op/{op} ")))
            .map(|l| l.to_owned())
            .collect::<Vec<_>>()
    };
    assert!(
        line("webmail.drafts.save")[0].contains("\"expectedDraft\":{"),
        "{log}"
    );
    assert!(line("webmail.drafts.save")[0].contains("\"expectedIdentityRevision\""));
    let sent = &line("webmail.send")[0];
    assert!(
        sent.contains("\"text\":\"T\"") && sent.contains("\"attachments\""),
        "{sent}"
    );
    assert!(line("webmail.folders.create")[0].contains("\"name\":\"Work\""));
    assert!(line("webmail.folders.rename")[0].contains("\"name\":\"Jobs\""));
    assert!(line("webmail.folders.delete")[0].contains("\"confirm\":{"));
    assert!(line("webmail.identities.create")[0].contains("\"htmlSignature\":\"<b>Inbox</b>\""));
    assert!(line("webmail.contacts.delete")[0].contains("\"expectedRevision\""));
    assert!(line("webmail.contacts.update")[0].contains("\"fullName\":\"Ann\""));
    assert!(line("webmail.contacts.import")[0].contains("\"vcard\":\"BEGIN:VCARD"));
    assert_eq!(line("webmail.contacts.export").len(), 2);
    assert!(line("webmail.contacts.export")[1].contains("\"id\":\"c1\""));

    // RBAC: an account login is not a mailbox session, and another mailbox is not selectable.
    let (st, _) = call(
        Method::GET,
        "/api/webmail/contacts/export?mailbox=other@alice.example.test",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let xpanel = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (st, acookie, _, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    assert_eq!(st, StatusCode::OK);
    let (st, _) = authed_request(
        &xpanel,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/webmail/contacts/export",
        acookie.as_deref().unwrap(),
        None,
        None,
    )
    .await;
    assert!(
        st == StatusCode::FORBIDDEN || st == StatusCode::NOT_FOUND,
        "{st}"
    );
}

/// The server, services and database-admin pages: each request reaches the agent with the body
/// the page sent, the answer keeps the fields the page reads, and only root gets through.
#[tokio::test]
async fn server_service_and_database_admin_routes_reach_the_agent_for_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let profile = json!({ "name": "remote1", "host": "db.example.test", "port": 3306, "user": "xpanel", "password": "s3cret-Pass", "description": "", "ca": null });
    let cases = vec![
        (
            Method::GET,
            "/api/server/db-profiles",
            None,
            "GET /host/db-profiles HTTP",
            "",
            "localProfile",
        ),
        (
            Method::POST,
            "/api/server/db-profiles",
            Some(profile.clone()),
            "POST /host/db-profiles HTTP",
            r#""host":"db.example.test""#,
            "active",
        ),
        (
            Method::PUT,
            "/api/server/db-profiles/remote1",
            Some(profile),
            "PUT /host/db-profiles/remote1 HTTP",
            r#""name":"remote1""#,
            "profiles",
        ),
        (
            Method::POST,
            "/api/server/db-profiles/remote1/validate",
            Some(json!({})),
            "POST /host/db-profiles/remote1/validate HTTP",
            "",
            "profiles",
        ),
        (
            Method::POST,
            "/api/server/db-profiles/remote1/activate",
            Some(json!({})),
            "POST /host/db-profiles/remote1/activate HTTP",
            "",
            "active",
        ),
        (
            Method::DELETE,
            "/api/server/db-profiles/remote1",
            None,
            "DELETE /host/db-profiles/remote1 HTTP",
            "",
            "profiles",
        ),
        (
            Method::GET,
            "/api/server/services/certificates",
            None,
            "GET /host/services/certificates HTTP",
            "",
            "endpoints",
        ),
        (
            Method::POST,
            "/api/server/services/openlitespeed/action",
            Some(json!({ "action": "restart" })),
            "POST /host/services/openlitespeed/action HTTP",
            r#""action":"restart""#,
            "installed",
        ),
        (
            Method::GET,
            "/api/server/repair/diagnostics",
            None,
            "GET /host/repair/diagnostics HTTP",
            "",
            "revision",
        ),
        (
            Method::POST,
            "/api/server/repair/run",
            Some(
                json!({ "repairId": "apt-fix-broken", "expectedRevision": "3333333333333333333333333333333333333333333333333333333333333333", "acceptRemovals": false }),
            ),
            "POST /host/repair/run HTTP",
            r#""repairId":"apt-fix-broken""#,
            "job",
        ),
        (
            Method::POST,
            "/api/server/configuration-health/repair",
            Some(
                json!({ "target": "/etc/nginx/conf.d/x.conf", "expectedGenerationId": "g1", "expectedGenerationChecksum": "c1", "confirmation": "REPAIR CONFIGURATION" }),
            ),
            "POST /host/configuration-health/repair HTTP",
            r#""target":"/etc/nginx/conf.d/x.conf""#,
            "view",
        ),
        (
            Method::GET,
            "/api/server/databases/services/mariadb/config",
            None,
            "GET /host/databases/services/mariadb/config HTTP",
            "",
            "ok",
        ),
        (
            Method::GET,
            "/api/server/databases/services/postgresql/log",
            None,
            "GET /host/databases/services/postgresql/log HTTP",
            "",
            "ok",
        ),
        (
            Method::GET,
            "/api/server/software/containers/detail?account=alice&engine=podman&id=abc123",
            None,
            "GET /host/software/containers/detail?account=alice&engine=podman&id=abc123 HTTP",
            "",
            "ok",
        ),
        (
            Method::GET,
            "/api/server/logs/security-analysis?domainId=0f0f0f0f-0f0f-4f0f-8f0f-0f0f0f0f0f0f",
            None,
            "GET /host/logs/security-analysis?domainId=0f0f0f0f-0f0f-4f0f-8f0f-0f0f0f0f0f0f HTTP",
            "",
            "findings",
        ),
        (
            Method::GET,
            "/api/security/ssh?window=24h",
            None,
            "GET /host/security/ssh?window=24h HTTP",
            "",
            "ssh",
        ),
        (
            Method::GET,
            "/api/server/server-observation/network",
            None,
            "GET /host/server-observation/network HTTP",
            "",
            "hostnameComparison",
        ),
        (
            Method::POST,
            "/api/server/monitoring/processes/signal",
            Some(
                json!({ "pid": 4321, "uid": 1001, "comm": "php-fpm", "startedAt": "2026-12-16T09:50:00.000Z", "signal": "TERM" }),
            ),
            "POST /host/monitoring/processes/signal HTTP",
            r#""startedAt":"2026-12-16T09:50:00.000Z""#,
            "verificationRequired",
        ),
    ];

    let (st, cookie, csrf, body) =
        login_portal(&router, EntryPoint::Xwhm, "resellera", TEST_PASSWORD).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for (method, path, body, _, _, _) in &cases {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            method.clone(),
            path,
            &cookie,
            Some(&csrf),
            body.clone(),
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "reseller {path}: {st} {res}"
        );
    }
    let log = agent_log(&fix);
    for (_, path, _, line, _, _) in &cases {
        assert!(
            !log.contains(line),
            "a reseller request reached the agent: {path}"
        );
    }

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for (method, path, body, line, fragment, field) in &cases {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            method.clone(),
            path,
            &cookie,
            Some(&csrf),
            body.clone(),
        )
        .await;
        assert!(st.is_success(), "root {path}: {st} {res}");
        assert!(
            res.get(*field).is_some(),
            "{path} answer lacks {field}: {res}"
        );
        let log = agent_log(&fix);
        let sent = log
            .lines()
            .find(|l| l.starts_with(line))
            .unwrap_or_else(|| panic!("{path} never reached the agent: {log}"));
        assert!(sent.contains(fragment), "{path} forwarded {sent}");
    }
    let log = agent_log(&fix);
    let profiles = log
        .lines()
        .filter(|l| l.contains(" /host/db-profiles"))
        .count();
    assert_eq!(profiles, 6, "one agent call per profile request");
    // The login alarm reports on every configured channel, whether or not alerts are selected.
    let panel = fix._sandbox.root.join("server/panel");
    fs::create_dir_all(&panel).unwrap();
    fs::write(
        panel.join("notifications.json"),
        json!({
            "events": [], "recipients": ["ops@example.com"],
            "webhook": { "enabled": true, "url": "https://hooks.example.test/x" },
            "telegram": { "enabled": false, "chatId": "42" },
        })
        .to_string(),
    )
    .unwrap();
    let server_ssh = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/ssh",
        &cookie,
        Some(&csrf),
        None,
    )
    .await
    .1;
    assert_eq!(
        server_ssh["host"]["service"]["active"], "active",
        "{server_ssh}"
    );
    assert_eq!(server_ssh["host"]["today"]["failed"], 2);
    assert_eq!(server_ssh["host"]["openSessions"]["count"], 1);
    assert!(server_ssh["settings"]["revision"].is_string());
    assert_eq!(server_ssh["alarmChannels"], json!(["email", "webhook"]));
    let ssh = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/security/ssh?window=24h",
        &cookie,
        Some(&csrf),
        None,
    )
    .await
    .1;
    assert_eq!(
        ssh["ssh"]["failedLogins"]["items"][0]["address"],
        "198.51.100.7"
    );
}

#[tokio::test]
async fn mail_reports_queue_trace_and_server_pages_carry_the_agent_views() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    test_store(&fix)
        .create_account(
            &NewAccount {
                username: "rbmail".into(),
                primary_domain: "rb.example.test".into(),
                plan_id: fix.reseller_b_plan_id.clone(),
                owner_id: Some(fix.reseller_b_id.clone()),
                contact_email: "rbmail@example.test".into(),
                ipv4: Some("203.0.113.10".into()),
                ipv6: None,
                extra_ips: None,
                shell: ShellAccess::Jailed,
                home_base: None,
                php: default_php(),
            },
            &MutationOptions::default(),
        )
        .expect("create reseller b account");
    let session = |user: &'static str| {
        let router = router.clone();
        async move {
            let (_, cookie, csrf, _) =
                login_portal(&router, EntryPoint::Xwhm, user, TEST_PASSWORD).await;
            (cookie.unwrap(), csrf.unwrap())
        }
    };
    let (root_cookie, root_csrf) = session("root").await;
    let (rb_cookie, rb_csrf) = session("resellerb").await;
    let call =
        |method: Method, path: &'static str, cookie: String, csrf: String, body: Option<Value>| {
            let router = router.clone();
            async move {
                authed_request(
                    &router,
                    EntryPoint::Xwhm,
                    method,
                    path,
                    &cookie,
                    Some(&csrf),
                    body,
                )
                .await
            }
        };
    let root = |method: Method, path: &'static str, body: Option<Value>| {
        call(method, path, root_cookie.clone(), root_csrf.clone(), body)
    };

    // Delivery report: the summary stays out and show_deliveries=0 hides sent messages.
    let (st, res) = root(
        Method::GET,
        "/api/server/mail-log/delivery?show_deliveries=0&status=deferred",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["matched"], 1);
    assert_eq!(res["messages"][0]["status"], "deferred");
    assert!(res.get("summary").is_none());
    assert_eq!(res["window"]["since"], "2026-12-15T00:00:00Z");
    let log = agent_log(&fix);
    assert!(
        log.contains("GET /host/mail/log?since=") && log.contains("&status=deferred"),
        "{log}"
    );
    // A reseller sees only messages of its own domains.
    let (st, res) = call(
        Method::GET,
        "/api/server/mail-log/delivery",
        rb_cookie.clone(),
        rb_csrf.clone(),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["matched"], 1);
    assert_eq!(res["messages"][0]["sender"], "news@rb.example.test");
    // A window needs both bounds; an unknown selector is refused before the agent is asked.
    for bad in [
        "/api/server/mail-log/delivery?since=2026-12-15T00:00:00Z",
        "/api/server/mail-log/delivery?limit=5",
        "/api/server/mail-log/delivery?show_deliveries=2",
    ] {
        let (st, res) = root(Method::GET, bad, None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}: {res}");
    }

    // Monitor: the window summary without messages; root only.
    let (st, res) = root(Method::GET, "/api/server/mail-log/monitor", None).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["summary"]["messages"], 2);
    assert!(res.get("messages").is_none());
    let (st, _) = call(
        Method::GET,
        "/api/server/mail-log/monitor",
        rb_cookie.clone(),
        rb_csrf.clone(),
        None,
    )
    .await;
    assert!(matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND));

    // Relayers and the sent summary come from one report; the summary applies the saved limits.
    let (st, res) = root(Method::GET, "/api/server/mail-reports/relayers", None).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["rows"][0]["user"], "info@alice.example.test");
    assert_eq!(res["omitted"], 0);
    let (st, res) = root(
        Method::PUT,
        "/api/server/mail-reports/send-limits",
        Some(json!({ "domainHourlyLimit": 10, "deferFailPercent": 0, "deferFailMinimum": 5 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let (st, res) = root(Method::GET, "/api/server/mail-reports/sent-summary", None).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["view"], "history");
    assert!(res["rows"][0].get("overHourly").is_none());
    let (st, res) = root(
        Method::GET,
        "/api/server/mail-reports/sent-summary?view=current",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["view"], "current");
    assert_eq!(res["limits"]["domainHourlyLimit"], 10);
    assert_eq!(res["rows"][0]["overHourly"], true);
    assert_eq!(res["rows"][0]["overDeferFail"], false);
    assert!(agent_log(&fix).contains("GET /host/mail/log/report?since="));

    // Queue: the listing carries its revision; an action returns the readback outcome.
    let (st, res) = root(Method::GET, "/api/server/mail-queue", None).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["revision"].as_str().map(str::len), Some(64));
    let (st, res) = root(
        Method::POST,
        "/api/server/mail-queue/action",
        Some(json!({ "action": "deliver", "queueId": "3F2A1B4C5D", "queue": "deferred", "expectedRevision": "3".repeat(64) })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["outcome"], "attempted");
    assert_eq!(res["verificationRequired"], true);
    let (st, _) = call(
        Method::GET,
        "/api/server/mail-queue",
        rb_cookie.clone(),
        rb_csrf.clone(),
        None,
    )
    .await;
    assert!(matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND));

    // Mail trace answers with the route, steps and hosts.
    let (st, res) = root(
        Method::POST,
        "/api/server/mail-reports/mail-trace",
        Some(json!({ "address": "x@remote.example" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["route"], "remote");
    assert_eq!(res["hosts"][0]["connected"], true);
    assert!(
        agent_log(&fix)
            .contains(r#"POST /host/mail/trace HTTP/1.1 {"address":"x@remote.example"}"#)
    );

    // Mail server pages: observed settings from the agent, saved domains with zone MX records.
    let (st, res) = root(Method::GET, "/api/server/mail-server/routing", None).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["host"], "connected");
    assert_eq!(res["settings"][0]["key"], "relayhost");
    let alice = res["domains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["domain"] == "alice.example.test")
        .unwrap();
    assert_eq!(alice["account"], "alice");
    assert_eq!(alice["mode"], "local");
    assert!(alice["zone"].is_boolean() && alice["mx"].is_array());
    // A page the agent cannot answer claims no observed or rendered value.
    let (st, res) = root(Method::GET, "/api/server/mail-server/server", None).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["host"], "not-connected");
    assert_eq!(res["sources"]["desired"], "unavailable");
    assert_eq!(res["settings"], json!([]));
    let (st, _) = root(Method::GET, "/api/server/mail-server/other", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn server_nodes_edit_saved_links_and_dns_cluster_keeps_secrets() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let req = |method: Method, path: String, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                &path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };
    let nodes_file = fix._sandbox.root.join("server/managed-nodes.json");
    std::fs::create_dir_all(nodes_file.parent().unwrap()).unwrap();
    std::fs::write(
        &nodes_file,
        json!({ "nodes": [{
            "id": "node_0123456789abcdef", "label": "Edge 1", "hostname": "edge.example.test", "port": 2087,
            "fingerprint": "a".repeat(64), "role": "web", "version": "1.2.3",
            "linkedAt": "2026-12-01T10:00:00.000Z", "inboundTokenId": "0f8fad5b-d9cb-469f-a165-70867728950e",
        }] })
        .to_string(),
    )
    .unwrap();

    let (st, view) = req(Method::GET, "/api/server/nodes".into(), None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    let node = &view["config"]["nodes"][0];
    assert_eq!(node["hostname"], "edge.example.test");
    assert_eq!(node["linkedAt"], "2026-12-01T10:00:00.000Z");
    assert!(node.get("inboundTokenId").is_none());
    assert_eq!(view["channel"]["verification"], "available");
    assert_eq!(view["singleNode"], false);
    let rev = view["savedRevision"].as_str().unwrap().to_owned();

    let item = "/api/server/nodes/node_0123456789abcdef".to_owned();
    let (st, res) = req(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedSavedRevision": rev, "label": "Edge 2", "role": "dns" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["config"]["nodes"][0]["label"], "Edge 2");
    assert_eq!(
        saved_json(&fix, "server/managed-nodes.json")["nodes"][0]["role"],
        "dns"
    );
    // The old revision no longer matches, and nothing changes.
    let (st, res) = req(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedSavedRevision": rev, "label": "Edge 3" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    let rev = res_rev(&req(Method::GET, "/api/server/nodes".into(), None).await.1);
    // A link whose credential is gone cannot reach its peer: the check says so, and unlinking
    // it needs force.
    let (st, res) = req(
        Method::POST,
        "/api/server/nodes/verify".into(),
        Some(json!({ "id": "node_0123456789abcdef" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(
        (res["enrollment"].clone(), res["reason"].clone()),
        (json!("unreachable"), json!("node_credential_missing"))
    );
    let (st, res) = req(
        Method::DELETE,
        item.clone(),
        Some(json!({ "expectedSavedRevision": rev })),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{res}");
    assert_eq!(res["details"]["reason"], "node_credential_missing");
    let (st, res) = req(
        Method::DELETE,
        item.clone(),
        Some(json!({ "expectedSavedRevision": rev, "force": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["peerNotified"], false);
    assert_eq!(res["config"]["nodes"], json!([]));

    // DNS cluster: settings and inbound tokens are saved; the token is shown once, as a hash on disk.
    let (st, view) = req(Method::GET, "/api/server/dns-cluster".into(), None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["state"], "default");
    assert_eq!(view["failureThreshold"], 10);
    let (st, view) = req(
        Method::PUT,
        "/api/server/dns-cluster".into(),
        Some(
            json!({ "enabled": true, "failureThreshold": 5, "expectedRevision": view["revision"] }),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(
        (view["state"].clone(), view["enabled"].clone()),
        (json!("saved"), json!(true))
    );
    let (st, issued) = req(
        Method::POST,
        "/api/server/dns-cluster/inbound".into(),
        Some(json!({ "name": "ns2.example.test", "address": "192.0.2.2", "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{issued}");
    let token = issued["token"].as_str().unwrap().to_owned();
    assert!(token.starts_with("xpdc_"));
    let saved = saved_json(&fix, "server/dns/cluster.json");
    assert!(!saved.to_string().contains(&token));
    assert_eq!(
        issued["inbound"][0]["hint"],
        json!(&token[token.len() - 4..])
    );
    let (_, view) = req(Method::GET, "/api/server/dns-cluster".into(), None).await;
    assert!(view.get("token").is_none() && view["inbound"][0].get("tokenHash").is_none());
    let (st, view) = req(
        Method::DELETE,
        "/api/server/dns-cluster/inbound/ns2.example.test".into(),
        Some(json!({ "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["inbound"], json!([]));

    // Resellers reach neither workspace.
    let (_, rb_cookie, rb_csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellerb");
    let (rb_cookie, rb_csrf) = (rb_cookie.unwrap(), rb_csrf.unwrap());
    for path in ["/api/server/nodes", "/api/server/dns-cluster"] {
        let (st, _) = authed_request(
            &router,
            EntryPoint::Xwhm,
            Method::GET,
            path,
            &rb_cookie,
            Some(&rb_csrf),
            None,
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}"
        );
    }
}

fn res_rev(view: &Value) -> String {
    view["savedRevision"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test]
async fn server_ssh_policy_port_alarm_and_service_follow_the_page_and_guard_the_way_in() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let req = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };
    let ssh_calls = || {
        agent_log(&fix)
            .lines()
            .filter(|l| {
                l.starts_with("POST /host/security/ssh/") || l.starts_with("POST /state/apply ")
            })
            .map(|l| l.split(" HTTP/1.1").next().unwrap_or_default().to_owned())
            .collect::<Vec<_>>()
    };
    let server =
        || saved_json(&fix, &paths::server_record(ServerRecord::Settings))["settings"].clone();

    // server.json holds no ssh block: the page shows the defaults the host renders.
    let (st, view) = req(Method::GET, "/api/server/ssh", None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["settings"]["passwordAuth"], false);
    assert_eq!(view["settings"]["rootLogin"], "prohibit-password");
    let rev = view["settings"]["revision"].as_str().unwrap().to_owned();

    // The body the page sends; a stale revision is refused first.
    let policy = |port: u64, root: &str, rev: &str| json!({ "port": port, "passwordAuth": true, "pubkeyAuth": true, "rootLogin": root, "expectedRevision": rev });
    let start = ssh_calls().len();
    let (st, res) = req(
        Method::PUT,
        "/api/server/ssh",
        Some(policy(22, "yes", &"0".repeat(64))),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    let (st, res) = req(
        Method::PUT,
        "/api/server/ssh",
        Some(json!({ "port": 22, "expectedRevision": rev })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");

    // A policy that leaves no way in is refused before anything is saved.
    let (st, res) = req(Method::PUT, "/api/server/ssh", Some(policy(22, "no", &rev))).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{res}");
    assert_eq!(res["code"], "SELF_LOCKOUT");
    assert_eq!(res["details"]["reason"], "no_other_administrator");
    assert!(server().get("ssh").is_none());

    let (st, res) = req(
        Method::PUT,
        "/api/server/ssh",
        Some(policy(22, "yes", &rev)),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["application"]["changed"], true);
    assert_eq!(res["settings"]["passwordAuth"], true);
    let saved = server();
    assert_eq!(saved["ssh"]["passwordAuth"], true);
    assert_eq!(saved["ssh"]["rootLogin"], "yes");
    assert_eq!(saved["ssh"]["loginAlarm"], false);
    assert_eq!(
        ssh_calls()[start..],
        [
            "POST /host/security/ssh/prepare",
            "POST /host/security/ssh/prepare",
            "POST /state/apply"
        ]
    );
    assert!(
        agent_log(&fix)
            .lines()
            .any(|l| l.starts_with("POST /host/security/ssh/prepare ")
                && l.contains(r#""port":null"#)
                && l.contains(r#""rootLogin":"yes""#))
    );
    let rev = res["settings"]["revision"].as_str().unwrap().to_owned();
    let (_, view) = req(Method::GET, "/api/server/ssh", None).await;
    assert_eq!(
        view["settings"]["revision"],
        rev.as_str(),
        "GET answers the revision PUT checks"
    );

    // The same policy again changes nothing and asks the host nothing.
    let before = ssh_calls().len();
    let (st, res) = req(
        Method::PUT,
        "/api/server/ssh",
        Some(policy(22, "yes", &rev)),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["application"]["changed"], false);
    assert_eq!(ssh_calls().len(), before);

    // A port another service holds is refused; a move needs the trusted peer address.
    let (st, res) = req(
        Method::PUT,
        "/api/server/ssh",
        Some(policy(2087, "yes", &rev)),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "the panel port: {res}");
    let (st, res) = req(
        Method::PUT,
        "/api/server/ssh",
        Some(policy(3306, "yes", &rev)),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    assert_eq!(res["details"]["reason"], "port_in_use");
    let (st, res) = req(
        Method::PUT,
        "/api/server/ssh",
        Some(policy(2222, "yes", &rev)),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{res}");
    assert_eq!(server()["sshPort"], 22);
    let before = ssh_calls().len();
    let moved = Request::builder()
        .method(Method::PUT)
        .uri("/api/server/ssh")
        .header(header::HOST, "panel.example.test:2087")
        .header(header::ORIGIN, ORIGIN_XWHM)
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf)
        .header("x-xpanel-ingress-secret", INGRESS_SECRET)
        .header("x-forwarded-proto", "https")
        .header("x-real-ip", "198.51.100.10")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(policy(2222, "yes", &rev).to_string()))
        .unwrap();
    let resp = router.clone().oneshot(moved).await.unwrap();
    let st = resp.status();
    let res: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(
        res["application"],
        json!({ "changed": true, "portAnswered": true })
    );
    // New port opened beside the old one, proven by its banner, then the old one closed.
    assert_eq!(
        ssh_calls()[before..],
        [
            "POST /host/security/ssh/prepare",
            "POST /state/apply",
            "POST /host/security/ssh/probe",
            "POST /state/apply",
        ]
    );
    assert!(agent_log(&fix).contains(r#"POST /host/security/ssh/probe HTTP/1.1 {"port":2222}"#));
    let saved = server();
    assert_eq!(saved["sshPort"], 2222);
    assert!(saved["ssh"].get("previousPort").is_none(), "{saved}");

    // The login alarm: the page sends {enabled}; no channel means no alarm.
    let (st, res) = req(
        Method::PUT,
        "/api/server/ssh/login-alarm",
        Some(json!({ "enabled": true })),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{res}");
    assert_eq!(res["details"]["reason"], "no_notification_channel");
    seed_server_settings(&fix);
    assert!(server().get("ssh").is_none());
    let panel = fix._sandbox.root.join("server/panel");
    fs::create_dir_all(&panel).unwrap();
    fs::write(
        panel.join("notifications.json"),
        json!({ "events": [], "recipients": ["ops@example.com"] }).to_string(),
    )
    .unwrap();
    let (st, res) = req(
        Method::PUT,
        "/api/server/ssh/login-alarm",
        Some(json!({ "enabled": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res, json!({ "enabled": true }));
    assert_eq!(server()["ssh"]["loginAlarm"], true);
    assert_eq!(server()["ssh"]["pubkeyAuth"], true);
    let (_, view) = req(Method::GET, "/api/server/ssh", None).await;
    assert_eq!(view["settings"]["loginAlarm"], true);
    let (st, _) = req(
        Method::PUT,
        "/api/server/ssh/login-alarm",
        Some(json!({ "loginAlarm": false })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Start and stop report what the unit and the port show.
    for (action, answer) in [("stop", "refused"), ("start", "banner")] {
        let (st, res) = req(
            Method::POST,
            "/api/server/ssh/service",
            Some(json!({ "action": action })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{res}");
        assert_eq!(res["action"], action);
        assert_eq!(res["answer"], answer);
        assert_eq!(res["verified"], true);
        assert!(res["active"].is_string());
    }
    let (st, _) = req(
        Method::POST,
        "/api/server/ssh/service",
        Some(json!({ "action": "restart" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Resellers reach none of it.
    let (_, rb_cookie, rb_csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellerb");
    let (rb_cookie, rb_csrf) = (rb_cookie.unwrap(), rb_csrf.unwrap());
    let before = ssh_calls().len();
    for (method, path, body) in [
        (Method::PUT, "/api/server/ssh", policy(22, "yes", &rev)),
        (
            Method::PUT,
            "/api/server/ssh/login-alarm",
            json!({ "enabled": false }),
        ),
        (
            Method::POST,
            "/api/server/ssh/service",
            json!({ "action": "stop" }),
        ),
    ] {
        let (st, _) = authed_request(
            &router,
            EntryPoint::Xwhm,
            method,
            path,
            &rb_cookie,
            Some(&rb_csrf),
            Some(body),
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st}"
        );
    }
    assert_eq!(ssh_calls().len(), before);
    assert_eq!(server()["ssh"]["loginAlarm"], true);
}

#[tokio::test]
async fn account_domain_writes_refuse_a_neighbours_domain_and_admin_site_fields() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let store = test_store(&fix);
    let alice = store.get_account("alice").unwrap().unwrap();
    let own = store.list_domains(Some(&alice.id)).unwrap()[0].id.clone();
    let bob = store.get_account("bob").unwrap().unwrap();
    let foreign = store.list_domains(Some(&bob.id)).unwrap()[0].id.clone();
    let call = |method: Method, path: String, body: Value| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xpanel,
                method,
                &path,
                &cookie,
                Some(&csrf),
                Some(body),
            )
            .await
        }
    };

    // A neighbour's domain answers like a missing one and stays unchanged.
    let (st, body) = call(
        Method::PUT,
        format!("/api/account/domains/{foreign}/redirect"),
        json!({ "to": "https://attacker.example.test/", "code": 301 }),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{body}");
    let (st, body) = call(
        Method::POST,
        format!("/api/account/domains/{foreign}/force-https"),
        json!({ "forceHttps": false }),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{body}");
    let bob_domain = store.get_domain_by_id(&foreign).unwrap().unwrap();
    assert_eq!(bob_domain.redirect, None);
    assert_eq!(bob_domain.force_https, None);

    // Site settings take only the owner's fields.
    for body in [
        json!({ "upstream": "http://127.0.0.1:9000" }),
        json!({ "ipv4": "203.0.113.99" }),
        json!({ "certificateId": null }),
        json!({ "suspended": false, "docRoot": "public_html" }),
        json!({ "site": { "category": "vip" } }),
        json!({ "site": { "stoppedByOwner": true } }),
    ] {
        let (st, res) = call(
            Method::PUT,
            format!("/api/domains/{own}/site-settings"),
            body.clone(),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body} -> {res}");
    }
    let opts = MutationOptions::default();
    store
        .update_domain(
            &own,
            &xpanel_state::DomainPatch {
                suspended: Some(true),
                ..Default::default()
            },
            &opts,
        )
        .unwrap();
    let (st, res) = call(
        Method::PUT,
        format!("/api/domains/{own}/site-settings"),
        json!({ "suspended": false }),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{res}");
    assert!(store.get_domain_by_id(&own).unwrap().unwrap().suspended);

    // The owner starts and stops only the site the owner stopped.
    store
        .update_domain(
            &own,
            &xpanel_state::DomainPatch {
                suspended: Some(false),
                ..Default::default()
            },
            &opts,
        )
        .unwrap();
    let (st, res) = call(
        Method::PUT,
        format!("/api/domains/{own}/site-settings"),
        json!({ "suspended": true }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let saved = store.get_domain_by_id(&own).unwrap().unwrap();
    assert!(saved.suspended);
    assert_eq!(saved.site.as_ref().unwrap().stopped_by_owner, Some(true));
    let (st, res) = call(
        Method::PUT,
        format!("/api/domains/{own}/site-settings"),
        json!({ "suspended": false }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let (st, res) = call(
        Method::PUT,
        format!("/api/domains/{own}/site-settings"),
        json!({ "site": { "visitorLogOff": true } }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let saved = store.get_domain_by_id(&own).unwrap().unwrap();
    assert!(!saved.suspended);
    assert_eq!(saved.site.unwrap().visitor_log_off, Some(true));
    assert_eq!(saved.upstream, None);
}

#[tokio::test]
async fn two_factor_disable_needs_the_password_and_a_fresh_second_factor() {
    let fix = setup_fixture(MfaRuntimeMode::Optional).await;
    let db = fix.base_state.db.as_ref().expect("db present").clone();
    let alice = xpanel_db::repos::principals::find_principal_by_username(&db, "alice")
        .unwrap()
        .unwrap();
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let post = |path: &'static str, body: Value| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xpanel,
                Method::POST,
                path,
                &cookie,
                Some(&csrf),
                Some(body),
            )
            .await
        }
    };

    // Enrolment needs the current password, as the old route did.
    for body in [json!({}), json!({ "password": "wrong-password" })] {
        let (st, res) = post("/api/auth/2fa/setup", body).await;
        assert!(
            matches!(st, StatusCode::UNAUTHORIZED | StatusCode::BAD_REQUEST),
            "{st}: {res}"
        );
    }

    // Setup answers the QR image under the field the page reads.
    let (st, setup) = post("/api/auth/2fa/setup", json!({ "password": TEST_PASSWORD })).await;
    assert_eq!(st, StatusCode::OK, "{setup}");
    assert!(setup["qrCodeSvg"].as_str().unwrap().starts_with("<svg"));
    assert!(setup.get("qrSvg").is_none());

    // Enrol directly with a known recovery code; the session stays the one signed in above.
    let temp = create_session(
        &db,
        &NewSession {
            principal_id: alice.id.clone(),
            token_hash: "d".repeat(64),
            expires_at: "2099-01-01T00:00:00.000Z".into(),
            ip: Some("127.0.0.1".into()),
            user_agent: Some("test".into()),
            mfa_verified: false,
            impersonator: None,
        },
    )
    .unwrap();
    let sealed = seal_totp_secret("JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP", SERVER_SECRET).unwrap();
    let recovery = "ABC123-DEF456";
    let recovery_hash = hex::encode(Sha256::digest(recovery.as_bytes()));
    let pending = start_totp_enrollment(
        &db,
        &alice.id,
        &temp.id,
        &sealed,
        &[recovery_hash],
        &fix.root_pw_hash,
        None,
    )
    .unwrap();
    assert!(
        complete_totp_enrollment(&db, &alice.id, &temp.id, &pending.enrollment_id, 1, None)
            .unwrap()
    );
    let (cookie, csrf, login) = {
        // A fresh session with the second factor: the recovery code is kept for the disable.
        let body = json!({ "username": "alice", "password": TEST_PASSWORD,
            "totpCode": xpanel_api::auth::build_totp("JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP", "alice", "xPanel")
                .unwrap().generate_current().to_string() });
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/auth/login")
            .header(
                header::HOST,
                ORIGIN_XPANEL.strip_prefix("https://").unwrap(),
            )
            .header(header::ORIGIN, ORIGIN_XPANEL)
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-xpanel-ingress-secret", INGRESS_SECRET)
            .header("x-forwarded-proto", "https")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = router.clone().oneshot(req).await.unwrap();
        let cookie = resp
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.split(';').next().unwrap_or("").to_owned());
        let bytes = to_bytes(resp.into_body(), 256 * 1024).await.unwrap();
        let login: Value = serde_json::from_slice(&bytes).unwrap();
        let csrf = login["csrfToken"].as_str().map(str::to_owned);
        (cookie, csrf, login)
    };
    let (cookie, csrf) = (cookie.unwrap_or_else(|| panic!("{login}")), csrf.unwrap());
    let disable = |body: Value| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xpanel,
                Method::POST,
                "/api/auth/2fa/disable",
                &cookie,
                Some(&csrf),
                Some(body),
            )
            .await
        }
    };
    for body in [
        json!({ "password": TEST_PASSWORD }),
        json!({ "password": TEST_PASSWORD, "code": "000000" }),
        json!({ "password": "wrong-password", "recoveryCode": recovery }),
    ] {
        let (st, res) = disable(body.clone()).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "{body} -> {res}");
        let rec = xpanel_db::repos::principals::get_principal(&db, &alice.id)
            .unwrap()
            .unwrap();
        assert!(rec.totp_enabled && rec.totp_secret_enc.is_some(), "{body}");
    }
    let (st, res) = disable(json!({ "password": TEST_PASSWORD, "recoveryCode": recovery })).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["totpEnabled"], json!(false));
}

#[tokio::test]
async fn transfer_credentials_keep_the_source_token_sealed_and_show_its_fingerprint() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let req = |method: Method, path: String, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                &path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };
    let token = format!("xp_{}", "Ab1-".repeat(10) + "Zz_");
    let (st, view) = req(Method::GET, "/api/transfers/credentials".into(), None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    let rev = view["revision"].clone();
    for body in [
        json!({ "label": "old", "token": "plain-text", "expectedRevision": rev }),
        json!({ "label": "old", "token": token, "expectedRevision": rev, "sealedToken": "00" }),
    ] {
        let (st, res) = req(
            Method::POST,
            "/api/transfers/credentials".into(),
            Some(body),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    }
    let (st, res) = req(
        Method::POST,
        "/api/transfers/credentials".into(),
        Some(json!({ "label": "old", "token": token, "expectedRevision": "f".repeat(64) })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    let (st, res) = req(
        Method::POST,
        "/api/transfers/credentials".into(),
        Some(json!({ "label": "old", "token": token, "expectedRevision": rev })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{res}");
    let fingerprint = &hex::encode(Sha256::digest(token.as_bytes()))[..16];
    assert_eq!(res["credentials"][0]["fingerprint"], json!(fingerprint));
    assert_eq!(res["changed"], res["credentials"][0]["id"]);
    assert!(!res.to_string().contains(&token[3..]) && !res.to_string().contains("sealed"));
    let saved = saved_json(&fix, "server/transfers/credentials.json");
    assert!(!saved.to_string().contains(&token[3..]), "{saved}");
    assert!(
        saved["credentials"][0]["sealedToken"]
            .as_str()
            .is_some_and(|s| s.len() > 2 * 28)
    );
    let (_, view) = req(Method::GET, "/api/transfers/credentials".into(), None).await;
    assert!(!view.to_string().contains(&token[3..]) && !view.to_string().contains("sealed"));
    let (st, res) = req(
        Method::POST,
        "/api/transfers/credentials".into(),
        Some(json!({ "label": "again", "token": token, "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    let id = view["credentials"][0]["id"].as_str().unwrap().to_owned();
    let (st, res) = req(
        Method::DELETE,
        format!("/api/transfers/credentials/{id}"),
        Some(json!({ "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["credentials"], json!([]));

    let (_, rc, rcsrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/transfers/credentials",
        &rc.unwrap(),
        Some(&rcsrf.unwrap()),
        None,
    )
    .await;
    assert!(matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND));
}

#[tokio::test]
async fn panel_gate_hashes_basic_auth_and_temporary_links_open_with_their_token() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let req = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };

    // The entrance path is only a suggestion the gate validator accepts.
    let (st, res) = req(
        Method::POST,
        "/api/server/panel-access/entrance",
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let path = res["path"].as_str().unwrap().to_owned();
    assert!(
        xpanel_state::validate::validate_entrance_path(&path).is_ok(),
        "{path}"
    );
    assert!(
        test_store(&fix)
            .get_panel_gate()
            .unwrap()
            .policy
            .entrance
            .is_none()
    );

    let (_, view) = req(Method::GET, "/api/server/panel-access", None).await;
    let password = "Sufficient-Gate-Pass-1";
    let gate = |rev: &Value, basic: Value| {
        json!({
            "expectedRevision": rev,
            "entrance": { "path": path, "listeners": ["xmail"] },
            "response": { "kind": "not-found", "url": null },
            "basicAuth": basic,
            "stopped": [],
        })
    };
    let (st, res) = req(
        Method::PUT,
        "/api/server/panel-access/gate",
        Some(gate(
            &view["revision"],
            json!({ "username": "guard", "passwordHash": "$argon2id$v=19$forged", "listeners": ["xmail"] }),
        )),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    let (st, res) = req(
        Method::PUT,
        "/api/server/panel-access/gate",
        Some(gate(
            &view["revision"],
            json!({ "username": "guard", "password": password, "listeners": ["xmail"] }),
        )),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert!(!res.to_string().contains("argon2") && !res.to_string().contains(password));
    assert_eq!(res["gate"]["basicAuth"]["username"], "guard");
    let saved = test_store(&fix).get_panel_gate().unwrap().policy;
    let hash = saved.basic_auth.unwrap().password_hash;
    assert!(hash.starts_with("$argon2id$"));
    assert!(
        xpanel_api::auth::verify_password_argon2id(password, &hash)
            .await
            .unwrap()
    );
    assert!(
        !fs::read_to_string(fix._sandbox.root.join("server/sec-panel-gate.json"))
            .unwrap()
            .contains(password)
    );
    // No password keeps the saved hash for the same user only.
    let (st, res) = req(
        Method::PUT,
        "/api/server/panel-access/gate",
        Some(gate(
            &res["revision"],
            json!({ "username": "guard", "password": null, "listeners": ["xmail"] }),
        )),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let kept = test_store(&fix)
        .get_panel_gate()
        .unwrap()
        .policy
        .basic_auth
        .unwrap();
    assert_eq!(kept.password_hash, hash);
    let (st, _) = req(
        Method::PUT,
        "/api/server/panel-access/gate",
        Some(gate(
            &res["revision"],
            json!({ "username": "other", "password": null, "listeners": ["xmail"] }),
        )),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // A temporary link shows its URL once, keeps only the hash and opens.
    for body in [
        json!({ "expiresInMinutes": 60, "note": "support" }),
        json!({ "lifetimeMinutes": 2, "note": "support" }),
    ] {
        let (st, res) = req(
            Method::POST,
            "/api/server/panel-access/temporary-logins",
            Some(body),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    }
    let (st, link) = req(
        Method::POST,
        "/api/server/panel-access/temporary-logins",
        Some(json!({ "lifetimeMinutes": 60, "note": "support" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{link}");
    let url = link["url"].as_str().unwrap();
    let token = url
        .strip_prefix(&format!("{ORIGIN_XWHM}/login/temporary/"))
        .unwrap_or_else(|| panic!("{url}"));
    assert_eq!(token.len(), 43);
    let saved = fs::read_to_string(
        fix._sandbox
            .root
            .join("server/sec-panel-temporary-logins.json"),
    )
    .unwrap();
    assert!(!saved.contains(token));
    assert!(saved.contains(&xpanel_api::handoff::temporary_login_token_hash(token)));
    let open = Request::builder()
        .method(Method::GET)
        .uri(format!("/login/temporary/{token}"))
        .header(header::HOST, ORIGIN_XWHM.strip_prefix("https://").unwrap())
        .header("x-xpanel-ingress-secret", INGRESS_SECRET)
        .header("x-forwarded-proto", "https")
        .body(Body::empty())
        .unwrap();
    let resp = router.clone().oneshot(open).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let (_, rc, rcsrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/panel-access/temporary-logins",
        &rc.unwrap(),
        Some(&rcsrf.unwrap()),
        Some(json!({ "lifetimeMinutes": 60, "note": "x" })),
    )
    .await;
    assert!(matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND));
}

/// A request whose body is not JSON: a PO catalog or an image.
async fn raw_request(
    router: &Router,
    method: Method,
    path: &str,
    cookie: &str,
    csrf: &str,
    content_type: &str,
    body: Vec<u8>,
) -> (StatusCode, Value) {
    let origin = origin_for(EntryPoint::Xwhm);
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, origin.strip_prefix("https://").unwrap())
        .header(header::ORIGIN, origin)
        .header(header::COOKIE, cookie)
        .header("x-xpanel-ingress-secret", INGRESS_SECRET)
        .header("x-forwarded-proto", "https")
        .header("x-csrf-token", csrf)
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body))
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 256 * 1024).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn root_session(fix: &TestFixture) -> (Router, String, String) {
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(fix, EntryPoint::Xwhm, "root");
    (router, cookie.unwrap(), csrf.unwrap())
}

#[tokio::test]
async fn language_copies_never_touch_the_policy_and_po_uploads_take_po_text() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let (router, cookie, csrf) = root_session(&fix).await;
    let req = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xwhm,
                method,
                path,
                cookie,
                Some(csrf),
                body,
            )
            .await
        }
    };
    let (st, view) = req(Method::GET, "/api/server/panel/languages", None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert!(
        view["locales"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["tag"] == "ar"),
        "{view}"
    );

    let (st, copied) = req(
        Method::POST,
        "/api/server/panel/languages/copies",
        Some(json!({ "tag": "ar-EG", "source": "ar", "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{copied}");
    assert!(
        copied["copies"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["tag"] == "ar-EG"),
        "{copied}"
    );
    // The copy is its own file; the offered-languages policy is not written.
    assert_eq!(saved_json(&fix, "server/panel/languages.json"), Value::Null);
    let copy = saved_json(&fix, "server/panel/language-copies/ar-EG.json");
    let po = copy["po"].as_str().expect("the copy holds its PO text");
    assert!(po.contains("Language: ar-EG"), "{po}");

    // The copy's PO, retagged, is a valid catalog for Arabic.
    let catalog = po.replace("Language: ar-EG", "Language: ar").into_bytes();
    let path = format!(
        "/api/server/panel/languages/ar/catalog?expectedRevision={}",
        copied["revision"].as_str().unwrap()
    );
    let (st, uploaded) = raw_request(
        &router,
        Method::PUT,
        &path,
        &cookie,
        &csrf,
        "text/x-gettext-translation",
        catalog.clone(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{uploaded}");
    let ar = uploaded["locales"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["tag"] == "ar")
        .unwrap();
    assert_eq!(ar["override"], json!(true), "{uploaded}");
    assert!(saved_json(&fix, "server/panel/languages/ar.json")["sha256"].is_string());
    // The revision the upload was checked against is stale now.
    let (st, stale) = raw_request(
        &router,
        Method::PUT,
        &path,
        &cookie,
        &csrf,
        "text/x-gettext-translation",
        catalog.clone(),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{stale}");

    let (_, rb_cookie, rb_csrf, _) =
        login_portal(&router, EntryPoint::Xwhm, "resellera", TEST_PASSWORD).await;
    let (st, _) = raw_request(
        &router,
        Method::PUT,
        "/api/server/panel/languages/ar/catalog",
        &rb_cookie.unwrap(),
        &rb_csrf.unwrap(),
        "text/x-gettext-translation",
        catalog,
    )
    .await;
    assert!(
        matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{st}"
    );
}

#[tokio::test]
async fn server_settings_read_flat_and_a_save_keeps_unsent_keys_and_guards_ports() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let (router, cookie, csrf) = root_session(&fix).await;
    let req = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xwhm,
                method,
                path,
                cookie,
                Some(csrf),
                body,
            )
            .await
        }
    };
    let (st, read) = req(Method::GET, "/api/server/settings", None).await;
    assert_eq!(st, StatusCode::OK, "{read}");
    assert_eq!(
        read["settings"]["hostname"],
        json!("panel.example.test"),
        "{read}"
    );
    assert_eq!(read["settings"]["apache"]["maxRequestWorkers"], json!(150));

    // A port that rebinds the panel or SSH is refused here.
    for (key, value) in [("panelPort", 2099), ("sshPort", 2222)] {
        let (st, refused) = req(
            Method::PUT,
            "/api/server/settings",
            Some(json!({ key: value })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{refused}");
        assert_eq!(
            refused["details"]["reason"],
            json!("guarded_setting"),
            "{refused}"
        );
    }
    assert!(!agent_log(&fix).contains("POST /state/apply"));

    let mut apache = read["settings"]["apache"].clone();
    apache["maxRequestWorkers"] = json!(200);
    let (st, saved) = req(
        Method::PUT,
        "/api/server/settings",
        Some(json!({ "apache": apache, "panelPort": 2087 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["settings"]["apache"]["maxRequestWorkers"], json!(200));
    assert_eq!(
        saved["settings"]["nameservers"],
        read["settings"]["nameservers"]
    );
    assert_eq!(saved["setupComplete"], json!(true));
    assert_eq!(saved["reconcile"]["status"], json!("applied"), "{saved}");
    assert!(agent_log(&fix).contains("POST /state/apply"));

    let (st, renamed) = req(
        Method::POST,
        "/api/server/hostname",
        Some(json!({ "hostname": "host2.example.test" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{renamed}");
    assert_eq!(renamed["previousHostname"], json!("panel.example.test"));
    assert!(
        renamed["application"]["nativeApplied"].is_boolean(),
        "{renamed}"
    );
}

#[tokio::test]
async fn tweak_settings_answer_values_and_definitions_and_refuse_unknown_keys() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let (router, cookie, csrf) = root_session(&fix).await;
    let req = |method: Method, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xwhm,
                method,
                "/api/server/tweak-settings",
                cookie,
                Some(csrf),
                body,
            )
            .await
        }
    };
    let (st, view) = req(Method::GET, None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["state"], json!("default"));
    assert_eq!(view["values"]["security.apiShell"], json!(true));
    assert!(
        view["definitions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["key"] == "sql.longQueryTime" && d["type"] == "integer")
    );

    let (st, saved) = req(
        Method::PUT,
        Some(json!({ "values": { "security.apiShell": false, "sql.longQueryTime": 5 }, "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["values"]["security.apiShell"], json!(false));
    assert_eq!(
        test_store(&fix)
            .server_settings()
            .read_value_if_exists("tweak-settings.json")
            .unwrap()
            .unwrap(),
        json!({ "security.apiShell": false, "sql.longQueryTime": 5 })
    );
    let (st, stale) = req(
        Method::PUT,
        Some(json!({ "values": {}, "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{stale}");
    for values in [
        json!({ "made.up": true }),
        json!({ "sql.longQueryTime": 0 }),
    ] {
        let (st, refused) = req(
            Method::PUT,
            Some(json!({ "values": values, "expectedRevision": saved["revision"] })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{refused}");
    }
}

#[tokio::test]
async fn branding_reads_its_default_and_an_uploaded_logo_is_checked_and_recorded() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let (router, cookie, csrf) = root_session(&fix).await;
    let (st, view) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/panel/branding",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["state"], json!("default"));
    assert!(view["branding"].is_object(), "{view}");

    // A 64x32 PNG header is enough for the byte check.
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&64u32.to_be_bytes());
    png.extend_from_slice(&32u32.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0]);
    let path = format!(
        "/api/server/panel/branding/logo?expectedRevision={}",
        view["revision"].as_str().unwrap()
    );
    let (st, wrong) = raw_request(
        &router,
        Method::PUT,
        &path,
        &cookie,
        &csrf,
        "image/jpeg",
        png.clone(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{wrong}");
    let (st, saved) = raw_request(
        &router,
        Method::PUT,
        &path,
        &cookie,
        &csrf,
        "image/png",
        png.clone(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    let record = saved_json(&fix, "server/panel/branding.json");
    let sha = record["logo"]["sha256"]
        .as_str()
        .expect("the logo is recorded");
    assert_eq!(sha, hex::encode(Sha256::digest(&png)));
    assert!(
        fix._sandbox
            .root
            .join(format!("server/panel/branding/logo-{sha}.png"))
            .is_file()
    );
    let (st, stale) = raw_request(
        &router,
        Method::PUT,
        &path,
        &cookie,
        &csrf,
        "image/png",
        png,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{stale}");
}

#[tokio::test]
async fn nginx_proxy_cache_changes_many_accounts_with_their_revisions() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let (router, cookie, csrf) = root_session(&fix).await;
    let (st, view) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/nginx-proxy",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    let alice = view["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["username"] == "alice")
        .unwrap();
    let rev = alice["cache"]["revision"].clone();
    assert!(rev.is_string(), "{alice}");
    let post = |body: Value| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xwhm,
                Method::POST,
                "/api/server/nginx-proxy/cache",
                cookie,
                Some(csrf),
                Some(body),
            )
            .await
        }
    };
    let (st, purged) = post(
        json!({ "op": "purge", "accounts": [{ "username": "alice", "expectedRevision": rev }] }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{purged}");
    assert_eq!(purged["changed"], json!(1), "{purged}");
    assert_eq!(purged["reconcile"], json!("applied"));
    let (st, stale) = post(
        json!({ "op": "purge", "accounts": [{ "username": "alice", "expectedRevision": rev }] }),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{stale}");
    let (st, unknown) = post(
        json!({ "op": "purge", "accounts": [{ "username": "ghostacct", "expectedRevision": rev }] }),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{unknown}");
}

#[tokio::test]
async fn service_manager_actions_name_the_unit_and_a_reboot_its_confirmation() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let (router, cookie, csrf) = root_session(&fix).await;
    let post = |body: Value| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xwhm,
                Method::POST,
                "/api/server/service-manager/action",
                cookie,
                Some(csrf),
                Some(body),
            )
            .await
        }
    };
    for refused in [
        json!({ "action": "restart", "service": "nginx", "expectedRevision": "r" }),
        json!({ "action": "reboot", "expectedRevision": "r" }),
        json!({ "action": "restart", "unit": "nginx.service" }),
    ] {
        let (st, res) = post(refused).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    }
    assert!(!agent_log(&fix).contains("/host/service-manager/action"));
    let (st, res) =
        post(json!({ "action": "restart", "unit": "nginx.service", "expectedRevision": "r" }))
            .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let (st, res) = post(
        json!({ "action": "reboot", "confirmation": "REBOOT SERVER", "expectedRevision": "r" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let log = agent_log(&fix);
    assert!(log.contains(r#""unit":"nginx.service""#), "{log}");
    assert!(log.contains(r#""confirmation":"REBOOT SERVER""#), "{log}");
}

#[tokio::test]
async fn ftp_server_settings_are_read_with_defaults_and_saved_whole() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let (router, cookie, csrf) = root_session(&fix).await;
    let req = |method: Method, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xwhm,
                method,
                "/api/server/ftp/settings",
                cookie,
                Some(csrf),
                body,
            )
            .await
        }
    };
    let (st, view) = req(Method::GET, None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["saved"], json!(false));
    assert_eq!(
        view["settings"]["passivePorts"],
        json!({ "min": 30000, "max": 35000 })
    );

    let mut settings = view["settings"].clone();
    settings["maxConnections"] = json!(100);
    let (st, saved) = req(Method::PUT, Some(json!({ "settings": settings }))).await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["saved"], json!(true));
    assert_eq!(saved["application"]["status"], json!("applied"));
    assert_eq!(
        test_store(&fix)
            .get_server_settings()
            .unwrap()
            .unwrap()
            .settings
            .ftp
            .unwrap()
            .max_connections,
        100
    );
    assert!(agent_log(&fix).contains("POST /state/apply"));

    settings["passivePorts"] = json!({ "min": 40000, "max": 30000 });
    let (st, refused) = req(Method::PUT, Some(json!({ "settings": settings }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{refused}");
    settings["passivePorts"] = json!({ "min": 30000, "max": 35000 });
    settings["extra"] = json!(true);
    let (st, refused) = req(Method::PUT, Some(json!({ "settings": settings }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{refused}");
}

#[tokio::test]
async fn default_site_policy_is_saved_with_its_revision_and_a_hosted_site() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let (router, cookie, csrf) = root_session(&fix).await;
    let req = |method: Method, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xwhm,
                method,
                "/api/server/default-site",
                cookie,
                Some(csrf),
                body,
            )
            .await
        }
    };
    let (st, view) = req(Method::GET, None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    let rev = view["configuration"]["revision"].clone();
    let policy = |site: &str| json!({ "response": "site", "redirectTo": null, "site": site, "refuseHttps": false });
    let (st, refused) = req(
        Method::PUT,
        Some(json!({ "policy": policy("elsewhere.example.test"), "expectedRevision": rev })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{refused}");
    let (st, saved) = req(
        Method::PUT,
        Some(json!({ "policy": policy("alice.example.test"), "expectedRevision": rev })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    let stored = test_store(&fix)
        .get_server_settings()
        .unwrap()
        .unwrap()
        .settings
        .default_site
        .unwrap();
    assert_eq!(stored.site.as_deref(), Some("alice.example.test"));
    let (st, stale) = req(
        Method::PUT,
        Some(json!({ "policy": policy("alice.example.test"), "expectedRevision": rev })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{stale}");
}

#[tokio::test]
async fn ip_roles_outside_the_set_are_refused_not_saved_as_shared() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let (router, cookie, csrf) = root_session(&fix).await;
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/ips",
        &cookie,
        Some(&csrf),
        Some(json!({ "address": "192.0.2.77", "role": "reserved" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    assert!(
        !test_store(&fix)
            .get_ip_pool()
            .unwrap()
            .iter()
            .any(|ip| ip.address == "192.0.2.77"),
        "nothing was saved"
    );
}

#[tokio::test]
async fn ui_preferences_take_a_registered_theme_with_the_read_revision() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let (router, cookie, csrf) = root_session(&fix).await;
    let req = |method: Method, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xwhm,
                method,
                "/api/auth/ui-preferences",
                cookie,
                Some(csrf),
                body,
            )
            .await
        }
    };
    let (st, view) = req(Method::GET, None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["state"], json!("default"));
    assert_eq!(view["uiTheme"], json!("tools-grid"));
    assert_eq!(
        view["choices"],
        json!([{ "id": "tools-grid" }, { "id": "standard" }])
    );
    let (st, refused) = req(
        Method::PUT,
        Some(json!({ "uiTheme": "neon", "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{refused}");
    let (st, saved) = req(
        Method::PUT,
        Some(json!({ "uiTheme": "tools-grid", "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["state"], json!("saved"));
    assert_eq!(saved["uiTheme"], json!("tools-grid"));
    assert_ne!(saved["revision"], view["revision"]);
    let (st, reread) = req(Method::GET, None).await;
    assert_eq!(st, StatusCode::OK, "{reread}");
    assert_eq!(reread["uiTheme"], json!("tools-grid"));
    let (st, stale) = req(
        Method::PUT,
        Some(json!({ "uiTheme": "standard", "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{stale}");
}

#[tokio::test]
async fn fresh_panel_settings_show_defaults_and_role_review_names_no_changes() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let (router, cookie, csrf) = root_session(&fix).await;
    let (st, view) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/panel/settings",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["state"], json!("default"));
    assert_eq!(view["settings"]["liveUpdates"], json!(true), "{view}");

    let (st, roles) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/role-profile",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{roles}");
    let (st, same) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/role-profile/review",
        &cookie,
        Some(&csrf),
        Some(
            json!({ "profile": roles["state"]["profile"], "optional": roles["state"]["optional"] }),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{same}");
    assert_eq!(same["noChanges"], json!(true), "{same}");
    assert_eq!(same["changes"], json!([]), "{same}");
}

#[tokio::test]
async fn panel_api_tokens_need_an_explicit_expiry_of_at_most_a_year() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let (router, cookie, csrf) = root_session(&fix).await;
    for (days, ok) in [
        (Value::Null, false),
        (json!(366), false),
        (json!(0), false),
        (json!(365), true),
    ] {
        let mut body = json!({ "name": "ci-deploy", "scopes": ["*"] });
        if !days.is_null() {
            body["expiresInDays"] = days.clone();
        }
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            Method::POST,
            "/api/server/panel/api-tokens",
            &cookie,
            Some(&csrf),
            Some(body),
        )
        .await;
        assert_eq!(st.is_success(), ok, "{days}: {st} {res}");
    }
}

#[tokio::test]
async fn an_account_cannot_change_or_delete_a_neighbours_cron_job() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let store = test_store(&fix);
    let bob = store.get_account("bob").unwrap().unwrap().id;
    let job = store
        .create_cron_job(
            &bob,
            "30 2 * * *",
            "/bin/true",
            "bob nightly",
            true,
            None,
            &MutationOptions::default(),
        )
        .unwrap();
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let path = format!("/api/account/cron/{}", job.id);
    for (method, body) in [
        (Method::PATCH, Some(json!({ "command": "/bin/false" }))),
        (Method::DELETE, None),
    ] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xpanel,
            method,
            &path,
            &cookie,
            Some(&csrf),
            body,
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{res}");
    }
    let kept = store
        .get_cron_job(&job.id)
        .unwrap()
        .expect("bob's job stays");
    assert_eq!(kept.command, "/bin/true");
    assert_eq!(kept.account_id, bob);
}

#[tokio::test]
async fn panel_snapshot_restore_and_delete_reach_their_agent_routes_and_never_snapshot() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let req = |body: Value| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                Method::POST,
                "/api/server/panel-backups",
                &cookie,
                Some(&csrf),
                Some(body),
            )
            .await
        }
    };
    let file = "xpanel-control-20261216T020000Z.tar.gz";
    let (st, res) = req(json!({ "op": "restore", "file": file, "overwrite": true })).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["reconcile"], json!("applied"));
    let (st, res) = req(json!({ "op": "delete", "file": file })).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let log = agent_log(&fix);
    assert!(
        log.contains(&format!(
            r#"POST /host/panel-backups/{file}/restore HTTP/1.1 {{"overwrite":true}}"#
        )),
        "{log}"
    );
    assert!(
        log.contains(&format!("DELETE /host/panel-backups/{file} HTTP/1.1")),
        "{log}"
    );

    // A missing or path-like name and an unknown op never reach the agent.
    let before = agent_log(&fix);
    for body in [
        json!({ "op": "restore" }),
        json!({ "op": "delete", "file": "../etc/passwd" }),
        json!({ "op": "delete", "file": "a/b.tar.gz" }),
        json!({ "op": "snapshot" }),
        json!({}),
    ] {
        let (st, res) = req(body.clone()).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body} {res}");
    }
    assert_eq!(agent_log(&fix), before);
    assert!(
        !before.contains("POST /host/panel-backups HTTP"),
        "no snapshot was taken: {before}"
    );
}

#[tokio::test]
async fn file_restoration_refuses_mail_settings_and_trash_before_the_agent() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let before = agent_log(&fix);
    for (action, path) in [
        ("preview", "mail/cur/1"),
        ("restore", "etc"),
        ("restore", ".xpanel/state.json"),
        ("preview", ".trash"),
    ] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xpanel,
            Method::POST,
            &format!("/api/account/file-restoration/{action}"),
            &cookie,
            Some(&csrf),
            Some(json!({
                "file": "xpanel-backup-alice-20261216T020000Z.tar.gz",
                "paths": ["public_html/index.php", path],
                "destination": "in-place",
            })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{action} {path} {res}");
        assert_eq!(
            res["details"]["reason"],
            json!("path_not_restorable"),
            "{res}"
        );
        assert_eq!(res["details"]["path"], json!(path));
    }
    assert!(!agent_log(&fix)[before.len()..].contains("/file-restoration/"));
}

#[tokio::test]
async fn repair_runs_answer_accepted_only_for_queued_jobs() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let req = |path: &'static str, body: Value| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                Method::POST,
                path,
                &cookie,
                Some(&csrf),
                Some(body),
            )
            .await
        }
    };
    let (st, res) = req(
        "/api/accounts/repair/run",
        json!({ "accounts": ["alice"], "fixes": ["ownership"] }),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{res}");
    assert_eq!(res["job"]["kind"], json!("accounts.repair.ownership"));
    let (st, res) = req(
        "/api/accounts/repair/run",
        json!({ "accounts": ["alice"], "fixes": ["rerender"] }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["reconcile"], json!("applied"));
    let (st, res) = req(
        "/api/server/mail-reports/repair",
        json!({ "accounts": "all" }),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{res}");
    assert_eq!(res["accounts"], json!(1));
    let log = agent_log(&fix);
    assert!(
        log.contains(r#"POST /host/accounts/repair/run HTTP/1.1 {"accounts":["alice"],"fixes":["ownership"]}"#),
        "{log}"
    );
    assert!(
        log.contains(r#"POST /host/mail/maintenance/repair HTTP/1.1 {"accounts":"all"}"#),
        "{log}"
    );
}

#[tokio::test]
async fn account_health_reports_batches_saved_checks_and_host_reads_for_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let root = surface_session(&router, EntryPoint::Xwhm, "root").await;
    let ids = |row: &Value| -> Vec<String> {
        row["checks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let check = |row: &Value, id: &str| -> Value {
        row["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == id)
            .cloned()
            .unwrap()
    };

    // No agent answers: saved-state checks are graded, host checks stay unavailable.
    let (st, report) = root(Method::GET, "/api/accounts/health".into(), None).await;
    assert_eq!(st, StatusCode::OK, "{report}");
    assert_eq!(report["host"], json!("unavailable"));
    assert!(
        report["observedAt"]
            .as_str()
            .is_some_and(|t| t.ends_with('Z'))
    );
    assert_eq!(
        (report["pending"].clone(), report["truncated"].clone()),
        (json!([]), json!(false))
    );
    let rows = report["accounts"].as_array().unwrap();
    let names: Vec<&str> = rows
        .iter()
        .map(|r| r["username"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["alice", "bob"]);
    let alice = &rows[0];
    assert_eq!(alice["primaryDomain"], json!("alice.example.test"));
    assert_eq!(alice["status"], json!("active"));
    assert_eq!(
        ids(alice),
        [
            "status",
            "plan",
            "disk",
            "system-user",
            "home",
            "mailboxes",
            "certificates",
            "dns",
            "php"
        ]
    );
    assert_eq!(check(alice, "status")["reason"], json!("active"));
    assert_eq!(check(alice, "plan")["reason"], json!("plan_ok"));
    for id in ["disk", "system-user", "home", "mailboxes", "php"] {
        let c = check(alice, id);
        assert_eq!(
            (c["state"].as_str(), c["reason"].as_str()),
            (Some("unavailable"), Some("host_unread")),
            "{id}"
        );
    }
    let dns = check(alice, "dns");
    assert_eq!(
        dns["items"][0]["name"],
        json!("alice.example.test"),
        "{dns}"
    );
    let counted = |row: &Value, s: &str| {
        row["checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["state"] == s)
            .count() as u64
    };
    assert_eq!(alice["problems"].as_u64(), Some(counted(alice, "problem")));
    assert_eq!(alice["unavailable"].as_u64(), Some(5));

    // A suspended account and a plan that lost its feature list are problems from saved state.
    let store = test_store(&fix);
    let bob = store
        .list_stored_accounts(None)
        .unwrap()
        .into_iter()
        .find(|a| a.username == "bob")
        .unwrap();
    store
        .suspend_account(&bob.id, "billing", &MutationOptions::default())
        .unwrap();
    // The store refuses to delete a feature list a plan uses; the check finds one lost on disk.
    std::fs::remove_file(
        fix._sandbox
            .root
            .join(paths::feature_list(Scope::Server, &fix.global_fl_id)),
    )
    .unwrap();

    // A named batch reads only those accounts; the host answer replaces the host checks.
    std::fs::write(fix._sandbox.root.join("account-health-host"), b"").unwrap();
    let (st, report) = root(
        Method::GET,
        "/api/accounts/health?username=bob&username=alice&username=nobody".into(),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{report}");
    assert_eq!(report["host"], json!("read"));
    let rows = report["accounts"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "an unknown name is left out: {report}");
    let (alice, bob) = (&rows[0], &rows[1]);
    assert_eq!(check(alice, "disk")["reason"], json!("over_quota"));
    assert_eq!(check(alice, "system-user")["state"], json!("ok"));
    assert_eq!(check(alice, "home")["reason"], json!("host_unread"));
    assert_eq!(check(bob, "status")["reason"], json!("suspended"));
    assert_eq!(bob["status"], json!("suspended"));
    assert_eq!(check(bob, "plan")["reason"], json!("feature_list_missing"));
    assert_eq!(bob["problems"].as_u64(), Some(counted(bob, "problem")));
    assert!(
        agent_log(&fix)
            .contains(r#"POST /host/accounts/health HTTP/1.1 {"accounts":["alice","bob"]}"#),
        "{}",
        agent_log(&fix)
    );

    // Requests stay bounded and name only accounts.
    let many: Vec<String> = (0..51).map(|i| format!("username=u{i}")).collect();
    for path in [
        format!("/api/accounts/health?{}", many.join("&")),
        "/api/accounts/health?limit=1".to_owned(),
    ] {
        let (st, res) = root(Method::GET, path.clone(), None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{path} {res}");
    }

    // Resellers cannot read the host-wide report or repair accounts.
    let before = agent_log(&fix).len();
    let reseller = surface_session(&router, EntryPoint::Xwhm, "resellerb").await;
    for (method, path, body) in [
        (Method::GET, "/api/accounts/health", None),
        (
            Method::POST,
            "/api/accounts/repair/preview",
            Some(json!({ "accounts": ["bob"] })),
        ),
        (
            Method::POST,
            "/api/accounts/repair/run",
            Some(json!({ "accounts": ["bob"], "fixes": ["ownership"] })),
        ),
    ] {
        let (st, res) = reseller(method, path.into(), body).await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st} {res}"
        );
    }
    assert_eq!(agent_log(&fix).len(), before, "nothing reached the host");
}

/// A signed-in caller's request helper on one surface.
async fn surface_session(
    router: &axum::Router,
    ep: EntryPoint,
    user: &str,
) -> impl Fn(
    Method,
    String,
    Option<Value>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = (StatusCode, Value)>>> {
    let (st, cookie, csrf, body) = login_portal(router, ep, user, TEST_PASSWORD).await;
    assert_eq!(st, StatusCode::OK, "login {user}: {body}");
    let (router, cookie, csrf) = (router.clone(), cookie.unwrap(), csrf.unwrap());
    move |method: Method, path: String, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        Box::pin(async move {
            authed_request(&router, ep, method, &path, &cookie, Some(&csrf), body).await
        })
    }
}

#[tokio::test]
async fn account_limits_patch_merges_only_the_keys_sent_and_bandwidth_actions_take_account_lists() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let root = surface_session(&router, EntryPoint::Xwhm, "root").await;
    let (_, list) = root(Method::GET, "/api/accounts".into(), None).await;
    let alice = list["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["username"] == "alice")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let limits = format!("/api/accounts/{alice}/limits");
    let (st, out) = root(
        Method::PATCH,
        limits.clone(),
        Some(json!({ "resources": { "diskMb": 2048 } })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let (st, out) = root(
        Method::PATCH,
        limits.clone(),
        Some(json!({ "caps": { "mailboxes": 5 } })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{out}");
    assert_eq!(out["limits"]["resources"]["diskMb"], json!(2048));
    assert_eq!(out["limits"]["caps"]["mailboxes"], json!(5));
    let (_, out) = root(
        Method::PATCH,
        limits.clone(),
        Some(json!({ "resources": { "diskMb": null } })),
    )
    .await;
    assert!(out["limits"].get("resources").is_none(), "{out}");
    assert_eq!(out["limits"]["caps"]["mailboxes"], json!(5));
    let (st, _) = root(
        Method::PATCH,
        limits.clone(),
        Some(json!({ "resources": { "unknown": 1 } })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Reset needs a custom bandwidth limit; relief needs an account over its limit.
    let body = json!({ "accounts": [alice] });
    let (st, out) = root(
        Method::POST,
        "/api/accounts/bandwidth/reset".into(),
        Some(body.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{out}");
    let (_, out) = root(
        Method::PATCH,
        limits,
        Some(json!({ "resources": { "bandwidthMbMonth": 500 } })),
    )
    .await;
    assert_eq!(out["limits"]["resources"]["bandwidthMbMonth"], json!(500));
    let (st, out) = root(
        Method::POST,
        "/api/accounts/bandwidth/reset".into(),
        Some(body.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{out}");
    assert_eq!(out["enforcement"], json!("next_collection"));
    assert_eq!(out["accounts"][0]["username"], json!("alice"));
    let (st, _) = root(
        Method::POST,
        "/api/accounts/bandwidth/relief".into(),
        Some(body),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, _) = root(
        Method::POST,
        "/api/accounts/bandwidth/relief".into(),
        Some(json!({ "accounts": [] })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn dns_template_apply_builds_the_zone_and_zone_revisions_and_cleanup_follow_the_editor() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xpanel = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let alice = surface_session(&xpanel, EntryPoint::Xpanel, "alice").await;
    let (st, out) = alice(
        Method::POST,
        "/api/dns/templates/apply".into(),
        Some(json!({ "template": "standard", "domain": "alice.example.test" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let records = out["zone"]["records"].as_array().unwrap();
    assert_eq!(records.len(), 6);
    assert!(
        records
            .iter()
            .any(|r| r["type"] == "A" && r["content"] == "203.0.113.10")
    );
    assert!(
        records
            .iter()
            .any(|r| r["type"] == "MX" && r["content"] == "mail.alice.example.test")
    );
    let revision = out["revision"].clone();
    assert!(revision.is_string());
    let (_, list) = alice(Method::GET, "/api/dns/zones".into(), None).await;
    let listed = list["zones"]
        .as_array()
        .unwrap()
        .iter()
        .find(|z| z["name"] == "alice.example.test")
        .cloned()
        .unwrap();
    assert_eq!(listed["revision"], revision);

    let zone = "/api/dns/zones/alice.example.test".to_owned();
    let (st, _) = alice(
        Method::PUT,
        zone.clone(),
        Some(json!({ "records": [], "expectedZoneRevision": "0".repeat(64) })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, saved) = alice(
        Method::PUT,
        zone.clone(),
        Some(json!({ "records": [], "expectedZoneRevision": revision })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert!(saved["revision"].is_string() && saved["revision"] != revision);
    let (st, _) = alice(
        Method::DELETE,
        zone,
        Some(json!({ "expectedZoneRevision": revision })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    let xwhm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let root = surface_session(&xwhm, EntryPoint::Xwhm, "root").await;
    let (st, out) = root(
        Method::POST,
        "/api/dns/cleanup".into(),
        Some(json!({ "dryRun": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{out}");
    assert!(
        out["keptZones"]
            .as_array()
            .unwrap()
            .contains(&json!("alice.example.test"))
    );
    assert!(out["removedZones"].is_array());
    let (st, _) = root(
        Method::POST,
        "/api/dns/cleanup".into(),
        Some(json!({ "confirm": true })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn site_settings_and_reverse_proxy_answer_the_workspace_and_clear_what_null_clears() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xpanel = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let alice = surface_session(&xpanel, EntryPoint::Xpanel, "alice").await;
    let (_, ws) = alice(Method::GET, "/api/domains".into(), None).await;
    let domain = ws["domains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "alice.example.test")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let settings = format!("/api/domains/{domain}/site-settings");

    let (st, _) = alice(
        Method::PUT,
        settings.clone(),
        Some(json!({ "expectedRevision": "0".repeat(64), "suspended": true })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, out) = alice(
        Method::PUT,
        settings.clone(),
        Some(json!({ "expectedRevision": ws["revision"], "expiresAt": "2027-01-01" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{out}");
    assert!(out["domains"].is_array() && out["revision"].is_string());
    assert!(out["domain"]["expiresAt"].is_string());
    let (_, out) = alice(
        Method::PUT,
        settings.clone(),
        Some(json!({ "expectedRevision": out["revision"], "expiresAt": null })),
    )
    .await;
    assert!(
        out["domain"].get("expiresAt").is_none_or(Value::is_null),
        "{out}"
    );
    let (st, out) = alice(
        Method::PUT,
        settings.clone(),
        Some(json!({ "expectedRevision": out["revision"], "suspended": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{out}");
    assert_eq!(out["domain"]["site"]["stoppedByOwner"], json!(true));
    let (_, out) = alice(
        Method::PUT,
        settings,
        Some(json!({ "expectedRevision": out["revision"], "suspended": false })),
    )
    .await;
    assert!(out["domain"]["site"]["stoppedByOwner"].is_null(), "{out}");

    let proxy = format!("/api/domains/{domain}/reverse-proxy");
    let (st, out) = alice(Method::PUT, proxy.clone(), Some(json!({ "expectedRevision": out["revision"], "siteType": "proxy", "upstream": "http://127.0.0.1:3000" }))).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    assert_eq!(out["domain"]["siteType"], json!("proxy"));
    assert!(out["domains"].is_array());
    let (st, out) = alice(
        Method::PUT,
        proxy.clone(),
        Some(json!({ "expectedRevision": out["revision"], "siteType": "php" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{out}");
    assert_eq!(out["domain"]["siteType"], json!("php"));
    assert!(out["domain"]["upstream"].is_null());
    let (st, _) = alice(Method::PUT, proxy, Some(json!({ "expectedRevision": out["revision"], "siteType": "php", "upstream": "http://127.0.0.1:1" }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn reseller_patch_null_clears_and_suspension_takes_only_a_reason_and_plugins_are_checked() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xwhm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let root = surface_session(&xwhm, EntryPoint::Xwhm, "root").await;
    let rid = fix.reseller_b_id.clone();
    let (st, out) = root(
        Method::PATCH,
        format!("/api/resellers/{rid}"),
        Some(json!({ "sharedIp": null, "contactEmail": null })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{out}");
    assert!(out["reseller"].get("sharedIp").is_none(), "{out}");
    assert!(out["reseller"].get("contactEmail").is_none(), "{out}");

    let (st, _) = root(
        Method::POST,
        format!("/api/resellers/{rid}/suspend"),
        Some(json!({ "reason": "unpaid", "x": 1 })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, out) = root(
        Method::POST,
        format!("/api/resellers/{rid}/suspend"),
        Some(json!({ "reason": "unpaid" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{out}");
    assert!(out["changed"].is_array() && out.get("_changedAccountIds").is_none());
    let (st, _) = root(
        Method::POST,
        format!("/api/resellers/{rid}/suspend"),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, _) = root(
        Method::POST,
        format!("/api/resellers/{rid}/unsuspend"),
        Some(json!({ "reason": "x" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // A plugin import is a checked package, never a raw document appended as it came.
    let (st, _) = root(
        Method::POST,
        "/api/server/plugins".into(),
        Some(json!({ "package": { "name": "x" }, "overwrite": false })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = root(
        Method::POST,
        "/api/server/plugins".into(),
        Some(json!({ "anything": true })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (_, listed) = root(Method::GET, "/api/server/plugins".into(), None).await;
    assert_eq!(listed["plugins"], json!([]));
}

#[tokio::test]
async fn server_announcements_keep_ids_check_revisions_and_reach_only_their_audience() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let root = whm_root(&fix).await;
    let list = || "/api/server/announcements".to_owned();
    let (st, view) = root(Method::GET, list(), None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["state"], json!("default"));
    assert_eq!(view["announcements"], json!([]));
    assert!(
        !view["choices"]["plans"].as_array().unwrap().is_empty(),
        "{view}"
    );
    let input = |rev: &Value, title: &str, audience: Value| {
        json!({
            "title": { "en": title, "ar": "صيانة" },
            "body": { "en": "Line one\nline two", "ar": "نص" },
            "severity": "maintenance",
            "audience": audience,
            "startsAt": "2026-01-01T00:00:00.000Z",
            "endsAt": "2099-01-01T00:00:00.000Z",
            "expectedRevision": rev,
        })
    };

    let (st, made) = root(
        Method::POST,
        list(),
        Some(input(
            &view["revision"],
            "Maintenance",
            json!({ "kind": "accounts", "usernames": ["alice"] }),
        )),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{made}");
    let id = made["changed"].as_str().unwrap().to_owned();
    assert_eq!(made["announcements"][0]["id"], json!(id));
    assert_eq!(made["announcements"][0]["phase"], json!("live"));
    assert_eq!(
        made["announcements"][0]["body"]["en"],
        json!("Line one\nline two")
    );

    // A stale revision, markup, and an unknown audience save nothing.
    let saved = saved_json(&fix, "server/accounts/announcements.json");
    for body in [
        input(&view["revision"], "Again", json!({ "kind": "all" })),
        input(&made["revision"], "<b>x</b>", json!({ "kind": "all" })),
        input(
            &made["revision"],
            "Nobody",
            json!({ "kind": "accounts", "usernames": ["nobody"] }),
        ),
    ] {
        let (st, res) = root(Method::POST, list(), Some(body)).await;
        assert!(st.is_client_error(), "{st} {res}");
    }
    assert_eq!(
        saved_json(&fix, "server/accounts/announcements.json"),
        saved
    );

    // Only alice sees it, through the account list and the home view.
    let alice = owner_mailx_session(&fix).await;
    let (st, mine) = owner_mailx(&alice, Method::GET, "/api/account/announcements", None).await;
    assert_eq!(st, StatusCode::OK, "{mine}");
    assert_eq!(mine["announcements"][0]["id"], json!(id));
    assert!(mine["announcements"][0].get("audience").is_none(), "{mine}");
    let bob = test_store(&fix).get_account("bob").unwrap().unwrap();
    let theirs = fix
        .base_state
        .store_read("announcements.for_account", json!({ "accountId": bob.id }))
        .await
        .unwrap();
    assert_eq!(theirs["announcements"], json!([]));

    // Update keeps the id; archive takes it off every account.
    let item = format!("/api/server/announcements/{id}");
    let (st, put) = root(
        Method::PUT,
        item.clone(),
        Some(input(&made["revision"], "Moved", json!({ "kind": "all" }))),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{put}");
    assert_eq!(put["announcements"][0]["id"], json!(id));
    assert_eq!(put["announcements"][0]["title"]["en"], json!("Moved"));
    let (st, gone) = root(
        Method::POST,
        format!("{item}/archive"),
        Some(json!({ "expectedRevision": put["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{gone}");
    assert_eq!(gone["announcements"][0]["phase"], json!("archived"));
    let (_, mine) = owner_mailx(&alice, Method::GET, "/api/account/announcements", None).await;
    assert_eq!(mine["announcements"], json!([]));
    let (st, again) = root(
        Method::POST,
        format!("{item}/archive"),
        Some(json!({ "expectedRevision": gone["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{again}");

    // A reseller cannot manage server announcements.
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, _) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/announcements",
        &rc.unwrap(),
        rx.as_deref(),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(
        !agent_log(&fix).contains("POST /state/apply "),
        "announcements stay in the panel"
    );
}

#[tokio::test]
async fn account_templates_keep_ids_check_revisions_and_refuse_bad_zones() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let root = whm_root(&fix).await;
    let list = || "/api/server/account-templates".to_owned();
    let (st, view) = root(Method::GET, list(), None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["state"], json!("default"));
    assert_eq!(view["application"]["appliedToNewAccounts"], json!(true));
    let plan = view["plans"][0]["id"].clone();
    let input = |rev: &Value, name: &str, zone: &str| {
        json!({
            "name": name,
            "zone": zone,
            "defaultPage": { "title": "Welcome", "body": "Coming soon" },
            "suspendedPage": { "title": "", "body": "" },
            "planIds": [plan],
            "expectedRevision": rev,
        })
    };

    let (st, made) = root(
        Method::POST,
        list(),
        Some(input(&view["revision"], "Starter", "api 3600 A %ipv4%\n")),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{made}");
    let id = made["changed"].as_str().unwrap().to_owned();
    assert_eq!(made["templates"][0]["id"], json!(id));
    assert_eq!(made["templates"][0]["zone"], json!("api 3600 A %ipv4%"));

    // A bad line names its line; a stale revision answers 409; nothing is saved.
    let saved = saved_json(&fix, "server/account-templates.json");
    let (st, bad) = root(
        Method::POST,
        list(),
        Some(input(
            &made["revision"],
            "Other",
            "api 3600 A %ipv4%\nwww 3600 BOGUS x\n",
        )),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}");
    assert_eq!(bad["details"]["line"], json!(2), "{bad}");
    let (st, _) = root(
        Method::POST,
        list(),
        Some(input(&view["revision"], "Other", "")),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(saved_json(&fix, "server/account-templates.json"), saved);

    let item = format!("/api/server/account-templates/{id}");
    let (st, put) = root(
        Method::PUT,
        item.clone(),
        Some(input(
            &made["revision"],
            "Starter plus",
            "api 600 A %ipv4%\n",
        )),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{put}");
    assert_eq!(put["templates"][0]["id"], json!(id));
    assert_eq!(put["templates"][0]["name"], json!("Starter plus"));
    let (st, _) = root(
        Method::DELETE,
        item.clone(),
        Some(json!({ "expectedRevision": made["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, gone) = root(
        Method::DELETE,
        item,
        Some(json!({ "expectedRevision": put["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{gone}");
    assert_eq!(gone["templates"], json!([]));
}

#[tokio::test]
async fn account_proxy_rules_change_only_path_rules_of_owned_domains() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let store = test_store(&fix);
    let alice = store.get_account("alice").unwrap().unwrap();
    let domain_before = store
        .list_domains(Some(&alice.id))
        .unwrap()
        .into_iter()
        .find(|d| d.name == "alice.example.test")
        .unwrap();
    let s = owner_mailx_session(&fix).await;
    let root = "/api/account/domains/proxy-rules";
    let item = format!("{root}/alice.example.test");
    let rel = xpanel_state::paths::account_setting(
        &alice.username,
        xpanel_state::paths::AccountSetting::EdgeProxyRules,
    );

    let (st, view) = owner_mailx(&s, Method::GET, root, None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["state"], json!("default"));
    assert_eq!(view["limit"], json!(64));
    assert_eq!(view["runtimePorts"], json!([4000, 4100]));
    assert!(
        view["domains"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["name"] != "foreign.example.test")
    );

    // SSRF targets are refused with the reason; nothing is saved or applied.
    let applies = state_applies(&fix);
    for (target, code) in [
        ("http://127.0.0.1:3000", "loopback"),
        ("http://10.0.0.5:8081", "private_address"),
        ("http://169.254.169.254", "forbidden_range"),
        ("http://198.51.100.7:2083", "panel_port"),
    ] {
        let (st, res) = owner_mailx(
            &s,
            Method::POST,
            root,
            Some(json!({ "expectedRevision": view["revision"], "domainId": domain_before.id, "path": "/x", "target": target, "websocket": false, "hostHeader": "client", "headers": [] })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{target} {res}");
        assert!(res.to_string().contains(code), "{target} {res}");
    }
    assert_eq!(state_applies(&fix), applies);
    assert!(!fix._sandbox.root.join(&rel).exists());

    let (st, made) = owner_mailx(
        &s,
        Method::POST,
        root,
        Some(json!({ "expectedRevision": view["revision"], "domainId": domain_before.id, "path": "/app", "target": "http://127.0.0.1:4000", "websocket": true, "hostHeader": "client", "headers": [] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{made}");
    assert_eq!(made["rules"][0]["path"], json!("/app"));
    assert_eq!(made["rules"][0]["refusal"], Value::Null);
    assert_eq!(
        saved_json(&fix, &rel)["rules"][0]["domain"],
        json!("alice.example.test")
    );
    assert!(state_applies(&fix) > applies);

    // Stale revision and a duplicate path are refused; PUT and DELETE take the domain from the URL.
    let (st, _) = owner_mailx(
        &s,
        Method::PUT,
        &item,
        Some(json!({ "expectedRevision": view["revision"], "path": "/app", "target": "http://203.0.114.9", "websocket": false, "hostHeader": "upstream", "headers": [] })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, put) = owner_mailx(
        &s,
        Method::PUT,
        &item,
        Some(json!({ "expectedRevision": made["revision"], "path": "/app", "target": "http://203.0.114.9", "websocket": false, "hostHeader": "upstream", "headers": [] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{put}");
    assert_eq!(put["domain"]["name"], json!("alice.example.test"));
    assert_eq!(put["rules"][0]["target"], json!("http://203.0.114.9"));
    let (st, gone) = owner_mailx(
        &s,
        Method::DELETE,
        &item,
        Some(json!({ "expectedRevision": put["revision"], "path": "/app" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{gone}");
    assert_eq!(gone["rules"], json!([]));

    // Another account's domain is not found; the domain's own upstream is untouched.
    let (st, _) = owner_mailx(
        &s,
        Method::DELETE,
        &format!("{root}/foreign.example.test"),
        Some(json!({ "expectedRevision": gone["revision"], "path": "/app" })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let domain_after = test_store(&fix)
        .list_domains(Some(&alice.id))
        .unwrap()
        .into_iter()
        .find(|d| d.name == "alice.example.test")
        .unwrap();
    assert_eq!(domain_after.upstream, domain_before.upstream);
    assert_eq!(domain_after.proxy, domain_before.proxy);
}

#[tokio::test]
async fn network_tools_forward_checked_requests_for_the_owner_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let s = owner_mailx_session(&fix).await;
    let (st, dns) = owner_mailx(
        &s,
        Method::POST,
        "/api/account/network-tools/dns",
        Some(json!({ "name": "example.com", "type": "A" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{dns}");
    assert_eq!(dns["context"]["tool"], json!("dns"));
    assert_eq!(dns["result"]["status"], json!("answer"));
    let (st, port) = owner_mailx(
        &s,
        Method::POST,
        "/api/account/network-tools/port",
        Some(json!({ "host": "10.0.0.5", "port": 22 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{port}");
    assert_eq!(port["outcome"], json!("refused"));
    let log = agent_log(&fix);
    assert!(
        log.contains(
            r#"POST /accounts/alice/network-tools/port HTTP/1.1 {"host":"10.0.0.5","port":22}"#
        ),
        "{log}"
    );
    owner_mailx_refused_for_reseller(&fix, &[(Method::POST, "/api/account/network-tools/dns")])
        .await;
}

/// What another xPanel server answers on `GET /api/transfers/source/inventory`.
fn transfer_source_inventory() -> Value {
    json!({
        "source": { "hostname": "old.example.net", "version": "0.1.0" },
        "accounts": [
            { "username": "alice", "uid": 1001, "primaryDomain": "alice.example.test",
              "domains": ["alice.example.test"], "plan": "Gold", "diskBytes": 100,
              "databases": ["alice_wp"], "mailboxes": 1, "phpVersions": ["8.3"] },
            { "username": "carol", "uid": 1002, "primaryDomain": "carol.example.org",
              "domains": ["carol.example.org", "shop.carol.example.org"], "plan": "Gold",
              "diskBytes": 200, "databases": ["carol_shop"], "mailboxes": 2, "phpVersions": ["5.6"] },
        ],
        "plans": [{ "name": "Gold" }],
    })
}

#[tokio::test]
async fn cpanel_ssh_fetch_shows_host_keys_first_then_hands_the_archive_to_the_import_review() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let pinned = "SHA256:11/Y0rGkg3DxIaiSvr2vuLO+y2rprJXAIs7ZJ7qC3hc";
    let scan = json!({ "host": "cp.example.test", "port": 22, "cpanelUser": "bob", "targetUsername": "bobimp" });

    // RBAC: a reseller can neither scan nor fetch, and nothing reaches the host.
    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, body) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/transfers/cpanel-imports/ssh",
        &rc.unwrap(),
        rx.as_deref(),
        Some(scan.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    assert!(!agent_log(&fix).contains("/transfers/"));

    // Trust on first use: without a confirmed fingerprint the host keys are only shown.
    let root = whm_root(&fix).await;
    let (st, keys) = root(
        Method::POST,
        "/api/transfers/cpanel-imports/ssh".into(),
        Some(scan.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{keys}");
    assert_eq!(keys["hostKeys"][0]["fingerprint"], json!(pinned));
    assert_eq!(keys["stateChanged"], json!(false));
    assert!(agent_log(&fix).contains(
        r#"POST /transfers/ssh-host-keys HTTP/1.1 {"host":"cp.example.test","port":22}"#
    ));
    assert_eq!(
        saved_json(&fix, "server/transfers/cpanel-imports.json"),
        Value::Null
    );

    // A malformed fingerprint is refused before anything is saved or run.
    let mut bad = scan.clone();
    bad["hostKeyFingerprint"] = json!("SHA256:x");
    let (st, body) = root(
        Method::POST,
        "/api/transfers/cpanel-imports/ssh".into(),
        Some(bad),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(!agent_log(&fix).contains("/fetch "));

    // Root confirms the key: the host copies the archive, then the upload's own review reads it.
    let mut confirmed = scan;
    confirmed["hostKeyFingerprint"] = json!(pinned);
    let (st, created) = root(
        Method::POST,
        "/api/transfers/cpanel-imports/ssh".into(),
        Some(confirmed),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    assert_eq!(created["cpanelImports"][0]["state"], json!("fetching"));
    assert!(created.get("sources").is_none(), "{created}");
    let id = created["cpanelImports"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut review = Value::Null;
    for _ in 0..200 {
        let (_, ws) = root(Method::GET, "/api/transfers/sessions".into(), None).await;
        review = ws["cpanelImports"][0].clone();
        if review["state"] == "review" || review["state"] == "failed" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(review["state"], json!("review"), "{review}");
    let archive = cpanel_archive();
    assert_eq!(
        review["sha256"],
        json!(hex::encode(Sha256::digest(&archive)))
    );
    assert_eq!(review["source"], json!("bob"));
    let log = agent_log(&fix);
    assert!(log.contains(&format!(
        r#"POST /transfers/cpanel-imports/{id}/fetch HTTP/1.1 {{"cpanelUser":"bob","host":"cp.example.test","hostKeyFingerprint":"{pinned}","port":22}}"#
    )), "{log}");
    assert!(
        log.contains(&format!(
            r#"POST /transfers/cpanel-imports/{id}/inspect HTTP/1.1 {{"targetUsername":"bobimp"}}"#
        )),
        "{log}"
    );

    // Imported, then synced before the cut-over: only what changed since the source's own clock
    // read at the fetch, applied over the site without certificates; the account stays.
    let settle = |want: &'static str| {
        let root = &root;
        async move {
            let mut rec = Value::Null;
            for _ in 0..200 {
                let (_, ws) = root(Method::GET, "/api/transfers/sessions".into(), None).await;
                rec = ws["cpanelImports"][0].clone();
                if rec["state"] == want && rec["running"] == false {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            rec
        }
    };
    let path = format!("/api/transfers/cpanel-imports/{id}");
    let (st, early) = root(
        Method::PATCH,
        path.clone(),
        Some(json!({ "action": "sync", "expectedRevision": review["revision"] })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "only an imported account syncs: {early}"
    );
    let (st, body) = root(
        Method::PATCH,
        path.clone(),
        Some(json!({ "action": "import", "planFromSource": true, "expectedRevision": review["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{body}");
    let imported = settle("imported").await;
    assert_eq!(imported["state"], json!("imported"), "{imported}");
    let (st, body) = root(
        Method::PATCH,
        path.clone(),
        Some(json!({ "action": "sync", "expectedRevision": imported["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{body}");
    let synced = settle("imported").await;
    assert_eq!(
        synced["lastSync"]["changedSince"],
        json!(1_766_140_000),
        "{synced}"
    );
    assert_eq!(synced["lastSync"]["home"]["compared"], json!(true));
    assert!(synced["syncError"].is_null(), "{synced}");
    assert!(synced["createdAccountId"].is_string());
    let log = agent_log(&fix);
    assert!(log.contains(&format!(
        r#"POST /transfers/cpanel-imports/{id}/fetch HTTP/1.1 {{"changedSince":1766140000,"cpanelUser":"bob","host":"cp.example.test","hostKeyFingerprint":"{pinned}","port":22}}"#
    )), "{log}");
    assert_eq!(
        log.matches(&format!("POST /transfers/cpanel-imports/{id}/restore "))
            .count(),
        2,
        "{log}"
    );
    assert!(
        log.contains(
            r#""certificates":[],"databases":[{"sourceName":"bob_wp","target":"bobimp_wp"}]"#
        ),
        "{log}"
    );
}

#[tokio::test]
async fn cpanel_accounts_are_listed_over_ssh_and_fetched_one_after_another() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let root = whm_root(&fix).await;
    let pinned = "SHA256:11/Y0rGkg3DxIaiSvr2vuLO+y2rprJXAIs7ZJ7qC3hc";
    let source = json!({ "host": "cp.example.test", "port": 22, "hostKeyFingerprint": pinned });

    let (st, listed) = root(
        Method::POST,
        "/api/transfers/cpanel-imports/ssh/accounts".into(),
        Some(source.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{listed}");
    assert_eq!(listed["accounts"].as_array().unwrap().len(), 2);
    assert_eq!(listed["stateChanged"], json!(false));
    let mut extra = source.clone();
    extra["cpanelUser"] = json!("bob");
    let (st, _) = root(
        Method::POST,
        "/api/transfers/cpanel-imports/ssh/accounts".into(),
        Some(extra),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // A list is fetched as a queue; names stay as they are, so a target name is refused with it.
    let batch = |users: Value, more: Option<(&str, Value)>| {
        let mut b = source.clone();
        b["cpanelUsers"] = users;
        if let Some((k, v)) = more {
            b[k] = v;
        }
        b
    };
    for bad in [
        batch(json!([]), None),
        batch(json!(["bob", "bob"]), None),
        batch(json!(["bob"]), Some(("targetUsername", json!("other")))),
        batch(json!(["Bad"]), None),
    ] {
        let (st, body) = root(
            Method::POST,
            "/api/transfers/cpanel-imports/ssh".into(),
            Some(bad),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    }
    assert!(!agent_log(&fix).contains("/fetch "));
    let (st, created) = root(
        Method::POST,
        "/api/transfers/cpanel-imports/ssh".into(),
        Some(batch(json!(["bob", "dave", "erin"]), None)),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    let states: Vec<&str> = created["cpanelImports"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, ["fetching", "queued", "queued"]);
    let ids: Vec<String> = created["cpanelImports"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_owned())
        .collect();
    // A queued account can be taken out before its turn; the queue then skips it.
    let last = &created["cpanelImports"][2];
    let (st, body) = root(
        Method::PATCH,
        format!("/api/transfers/cpanel-imports/{}", ids[2]),
        Some(json!({ "expectedRevision": last["revision"], "action": "discard" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let mut settled = Vec::new();
    for _ in 0..400 {
        let (_, ws) = root(Method::GET, "/api/transfers/sessions".into(), None).await;
        settled = ws["cpanelImports"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["state"].as_str().unwrap().to_owned())
            .collect();
        if settled.iter().all(|s| s == "review" || s == "failed") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(settled, ["review", "review"]);
    let log = agent_log(&fix);
    let at = |needle: String| {
        log.find(&needle)
            .unwrap_or_else(|| panic!("{needle} not in {log}"))
    };
    let first_read = at(format!(
        "POST /transfers/cpanel-imports/{}/inspect ",
        ids[0]
    ));
    let second_fetch = at(format!(
        "POST /transfers/cpanel-imports/{}/fetch HTTP/1.1 {{\"cpanelUser\":\"dave\"",
        ids[1]
    ));
    assert!(
        first_read < second_fetch,
        "the second fetch waits for the first to be read"
    );
    assert!(
        !log.contains(&ids[2]),
        "the removed account is never fetched"
    );
}

async fn xmail_sign_in(router: &Router, body: Value) -> (StatusCode, Option<String>, Value) {
    let host = ORIGIN_XMAIL.strip_prefix("https://").unwrap();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/login")
        .header(header::HOST, host)
        .header(header::ORIGIN, ORIGIN_XMAIL)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-xpanel-ingress-secret", INGRESS_SECRET)
        .header("x-forwarded-proto", "https")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let cookie = resp
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(';').next().unwrap_or("").to_owned());
    let bytes = to_bytes(resp.into_body(), 256 * 1024).await.unwrap();
    (
        status,
        cookie,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn totp_code(secret: &str, offset_sec: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    xpanel_api::auth::build_totp(secret, "user", "xPanel")
        .unwrap()
        .generate(now + offset_sec)
        .to_string()
}

#[tokio::test]
async fn mailbox_password_change_checks_the_current_password_and_strength_then_applies_and_ends_sessions()
 {
    const MAILBOX: &str = "sec@alice.example.test";
    const NEW_PASSWORD: &str = "Nimbus-Quartz-Lantern-42";
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_mailbox(&fix, "alice", MAILBOX);
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xmail));
    let (st, cookie, csrf, _) =
        login_portal(&router, EntryPoint::Xmail, MAILBOX, TEST_PASSWORD).await;
    assert_eq!(st, StatusCode::OK);
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            let (st, body) = authed_request(
                router,
                EntryPoint::Xmail,
                method,
                path,
                cookie,
                Some(csrf),
                body,
            )
            .await;
            (st, data(body))
        }
    };

    let (st, view) = call(Method::GET, "/api/webmail/security", None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(
        view,
        json!({ "mailbox": MAILBOX, "mfaMode": "disabled", "totpEnabled": false, "enrolled": false,
            "secondFactor": { "protects": "xmail-sign-in", "mailProtocols": "password", "appPasswords": false } })
    );
    // Development mode keeps factor changes off, exactly as on the panel.
    let (st, body) = call(
        Method::POST,
        "/api/webmail/security/2fa/setup",
        Some(json!({ "password": TEST_PASSWORD })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");

    let (st, body) = call(
        Method::POST,
        "/api/webmail/security/password",
        Some(json!({ "currentPassword": "wrong-password", "newPassword": NEW_PASSWORD })),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "{body}");
    let (st, body) = call(
        Method::POST,
        "/api/webmail/security/password",
        Some(json!({ "currentPassword": TEST_PASSWORD, "newPassword": "password" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["reason"], json!("weak_password"), "{body}");
    assert_eq!(body["stateChanged"], json!(false), "{body}");
    let (st, body) = call(
        Method::POST,
        "/api/webmail/security/password",
        Some(json!({ "currentPassword": TEST_PASSWORD, "newPassword": NEW_PASSWORD, "extra": 1 })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        !agent_log(&fix).contains("POST /state/apply "),
        "a refused change reaches no host"
    );
    let unchanged = test_store(&fix)
        .get_service_user_by_login(MAILBOX)
        .unwrap()
        .unwrap();
    assert_eq!(
        unchanged.password_hash,
        format!("{{ARGON2ID}}{}", fix.root_pw_hash)
    );

    let (st, changed) = call(
        Method::POST,
        "/api/webmail/security/password",
        Some(json!({ "currentPassword": TEST_PASSWORD, "newPassword": NEW_PASSWORD })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{changed}");
    assert_eq!(changed["ok"], json!(true));
    assert_eq!(changed["reauthenticationRequired"], json!(true));
    assert!(!changed.to_string().contains(NEW_PASSWORD));
    // The Dovecot passdb hash of the mailbox service user, applied to the host in the same request.
    let saved = test_store(&fix)
        .get_service_user_by_login(MAILBOX)
        .unwrap()
        .unwrap();
    assert!(
        saved.password_hash.starts_with("{SHA512-CRYPT}$6$"),
        "{}",
        saved.password_hash
    );
    assert!(
        xpanel_api::auth::verify_service_password(NEW_PASSWORD, &saved.password_hash)
            .await
            .unwrap()
    );
    let log = agent_log(&fix);
    assert!(log.contains("POST /state/apply "), "{log}");
    assert!(!log.contains(NEW_PASSWORD) && !log.contains(TEST_PASSWORD));
    // Every mailbox session ended with the old password.
    let (st, _) = call(Method::GET, "/api/webmail/security", None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _, _, _) = login_portal(&router, EntryPoint::Xmail, MAILBOX, TEST_PASSWORD).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _, _, _) = login_portal(&router, EntryPoint::Xmail, MAILBOX, NEW_PASSWORD).await;
    assert_eq!(st, StatusCode::OK);

    // The account owner's panel session cannot reach the mailbox's own credentials.
    let panel = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, owner_cookie, owner_csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (st, body) = authed_request(
        &panel,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/webmail/security/password",
        &owner_cookie.unwrap(),
        owner_csrf.as_deref(),
        Some(json!({ "currentPassword": NEW_PASSWORD, "newPassword": TEST_PASSWORD })),
    )
    .await;
    assert!(!st.is_success(), "{st} {body}");
    assert_eq!(
        test_store(&fix)
            .get_service_user_by_login(MAILBOX)
            .unwrap()
            .unwrap()
            .password_hash,
        saved.password_hash
    );
}

#[tokio::test]
async fn mailbox_password_change_reports_an_unverified_apply_and_keeps_the_sessions() {
    const MAILBOX: &str = "sec@alice.example.test";
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_mailbox(&fix, "alice", MAILBOX);
    let sock_path = fix._sandbox.root.join("mailbox-apply-fail.sock");
    let listener = tokio::net::UnixListener::bind(&sock_path).expect("bind test unix socket");
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _ = read_request(&mut stream).await;
                let body = r#"{"code":"CONFIG_TEST_FAILED","detail":"doveconf -n failed"}"#;
                let resp = format!(
                    "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    let mut cfg = fix.base_state.config.clone();
    cfg.agent_socket_path = sock_path.clone();
    let agent = Arc::new(
        AgentClient::new(sock_path, "phase4b-agent-token-32-bytes-minimum!".into())
            .unwrap()
            .with_strict_ownership(false),
    );
    let router = build_router(AppState::from_parts(
        cfg,
        Some(EntryPoint::Xmail),
        fix.base_state.db.clone(),
        fix.base_state.store.clone(),
        agent,
        SERVER_SECRET.into(),
        Some(INGRESS_SECRET.into()),
    ));
    let (_, cookie, csrf, _) =
        login_portal(&router, EntryPoint::Xmail, MAILBOX, TEST_PASSWORD).await;
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let (st, body) = authed_request(
        &router,
        EntryPoint::Xmail,
        Method::POST,
        "/api/webmail/security/password",
        &cookie,
        Some(&csrf),
        Some(
            json!({ "currentPassword": TEST_PASSWORD, "newPassword": "Nimbus-Quartz-Lantern-42" }),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["stateChanged"], json!(true), "{body}");
    assert_eq!(body["verificationRequired"], json!(true), "{body}");
    assert_eq!(body["unknownOutcome"], json!(true), "{body}");
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xmail,
        Method::GET,
        "/api/webmail/security",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "the session stays until the change is verified"
    );
}

/// Sign-in is the subject: fourteen Argon2id derivations, so it runs in the full lane.
#[tokio::test]
#[ignore = "slow"]
async fn mailbox_totp_is_enrolled_with_the_password_and_then_required_at_xmail_sign_in() {
    const MAILBOX: &str = "otp@alice.example.test";
    let fix = setup_fixture(MfaRuntimeMode::Optional).await;
    seed_mailbox(&fix, "alice", MAILBOX);
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xmail));
    let (st, cookie, csrf, signed) =
        login_portal(&router, EntryPoint::Xmail, MAILBOX, TEST_PASSWORD).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(signed["totpEnabled"], json!(false));
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |path: &'static str, body: Value| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            let (st, body) = authed_request(
                router,
                EntryPoint::Xmail,
                Method::POST,
                path,
                cookie,
                Some(csrf),
                Some(body),
            )
            .await;
            (st, data(body))
        }
    };

    let (st, body) = call(
        "/api/webmail/security/2fa/enable",
        json!({ "code": "123456" }),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{body}");
    let (st, body) = call(
        "/api/webmail/security/2fa/setup",
        json!({ "password": "wrong-password" }),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "{body}");
    let (st, setup) = call(
        "/api/webmail/security/2fa/setup",
        json!({ "password": TEST_PASSWORD }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{setup}");
    let secret = setup["secret"].as_str().unwrap().to_owned();
    assert!(
        setup["otpauthUrl"]
            .as_str()
            .unwrap()
            .starts_with("otpauth://totp/xMail:"),
        "{setup}"
    );
    assert!(
        setup["otpauthUrl"]
            .as_str()
            .unwrap()
            .contains(&format!("secret={secret}"))
    );
    assert!(setup["qrCodeSvg"].as_str().unwrap().starts_with("<svg"));
    assert!(setup["expiresAt"].is_string());
    let recovery: Vec<String> = setup["recoveryCodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(recovery.len(), 8);
    let (st, view) = authed_request(
        &router,
        EntryPoint::Xmail,
        Method::GET,
        "/api/webmail/security",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        data(view)["enrolled"],
        json!(false),
        "pending until a code proves it"
    );

    let (st, body) = call(
        "/api/webmail/security/2fa/enable",
        json!({ "code": "abcdef" }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    let (st, enabled) = call(
        "/api/webmail/security/2fa/enable",
        json!({ "code": totp_code(&secret, 0) }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{enabled}");
    assert_eq!(enabled["totpEnabled"], json!(true));
    assert!(!enabled.to_string().contains(&secret));

    // Sign-in: the password alone, a wrong code or a wrong password never opens a session.
    let next_code = totp_code(&secret, 30);
    let (st, set_cookie, body) = xmail_sign_in(
        &router,
        json!({ "username": MAILBOX, "password": TEST_PASSWORD }),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["mfaRequired"], json!(true), "{body}");
    assert!(set_cookie.is_none());
    let (st, set_cookie, body) = xmail_sign_in(
        &router,
        json!({ "username": MAILBOX, "password": TEST_PASSWORD, "totpCode": "000000" }),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["reason"], json!("invalid_totp"), "{body}");
    assert!(set_cookie.is_none());
    let (st, _, body) = xmail_sign_in(
        &router,
        json!({ "username": MAILBOX, "password": "wrong-password", "totpCode": next_code }),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "{body}");
    assert!(body.get("mfaRequired").is_none(), "{body}");
    let (st, set_cookie, body) = xmail_sign_in(
        &router,
        json!({ "username": MAILBOX, "password": TEST_PASSWORD, "totpCode": next_code }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(set_cookie.is_some());
    assert_eq!(body["session"]["mfaVerified"], json!(true));
    assert_eq!(body["totpEnabled"], json!(true));
    let (st, _, body) = xmail_sign_in(
        &router,
        json!({ "username": MAILBOX, "password": TEST_PASSWORD, "totpCode": next_code }),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::UNAUTHORIZED,
        "a spent step is refused: {body}"
    );
    let (st, _, body) = xmail_sign_in(
        &router,
        json!({ "username": MAILBOX, "password": TEST_PASSWORD, "recoveryCode": recovery[0] }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (st, _, body) = xmail_sign_in(
        &router,
        json!({ "username": MAILBOX, "password": TEST_PASSWORD, "recoveryCode": recovery[0] }),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["reason"], json!("invalid_recovery_code"), "{body}");

    // Disable needs the password and a fresh factor.
    let (st, body) = call(
        "/api/webmail/security/2fa/disable",
        json!({ "password": TEST_PASSWORD, "code": "000000" }),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "{body}");
    let (st, body) = call(
        "/api/webmail/security/2fa/disable",
        json!({ "password": "wrong-password", "recoveryCode": recovery[1] }),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "{body}");
    let (st, disabled) = call(
        "/api/webmail/security/2fa/disable",
        json!({ "password": TEST_PASSWORD, "recoveryCode": recovery[1] }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{disabled}");
    assert_eq!(disabled["totpEnabled"], json!(false));
    let (st, _, body) = xmail_sign_in(
        &router,
        json!({ "username": MAILBOX, "password": TEST_PASSWORD }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["totpEnabled"], json!(false));
    // No secret reaches the host agent.
    let log = agent_log(&fix);
    assert!(!log.contains(&secret) && !log.contains(&recovery[2]) && !log.contains(TEST_PASSWORD));
}

#[tokio::test]
async fn account_creation_applies_the_plan_template_zone_and_refuses_an_unreadable_file() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let root = whm_root(&fix).await;
    let list = "/api/server/account-templates".to_owned();
    let (_, view) = root(Method::GET, list.clone(), None).await;
    let (st, made) = root(
        Method::POST,
        list.clone(),
        Some(json!({
            "name": "Shop",
            "zone": "shop 3600 CNAME www.%domain%.\napi 3600 A %ipv4%\nv6 3600 AAAA %ipv6%\n",
            "defaultPage": { "title": "Welcome", "body": "Coming soon" },
            "suspendedPage": { "title": "", "body": "" },
            "planIds": [fix.global_plan_id],
            "expectedRevision": view["revision"],
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{made}");
    assert_eq!(made["application"]["appliedToNewAccounts"], json!(true));
    assert_eq!(made["application"]["defaultPagePublished"], json!(true));
    let applies = state_applies(&fix);
    assert!(
        applies > 0,
        "a template change republishes the account pages"
    );

    let create = |username: &str| {
        json!({
            "username": username,
            "primaryDomain": format!("{username}.example.test"),
            "planId": fix.global_plan_id,
            "password": TEST_PASSWORD,
        })
    };
    let (st, res) = root(
        Method::POST,
        "/api/accounts".into(),
        Some(create("tmplshop")),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{res}");
    assert_eq!(res["dnsZone"]["state"], json!("created"), "{res}");
    let store = test_store(&fix);
    let acc = store.get_account("tmplshop").unwrap().unwrap();
    let zone = store.get_zone("tmplshop.example.test").unwrap().unwrap();
    let find = |name: &str| {
        zone.records
            .iter()
            .find(|r| r.name == name)
            .map(|r| (serde_json::to_value(r.r#type).unwrap(), r.content.clone()))
    };
    assert_eq!(
        find("shop"),
        Some((json!("CNAME"), "www.tmplshop.example.test.".to_owned())),
        "{zone:?}"
    );
    assert_eq!(find("api"), Some((json!("A"), acc.ipv4.clone())));
    assert_eq!(find("v6"), None, "an IPv6 record is left out without IPv6");
    assert!(
        find("www").is_some() && find("@").is_some(),
        "defaults stay"
    );

    // A templates file this panel did not write refuses the creation before anything is saved.
    fs::write(
        fix._sandbox.root.join("server/account-templates.json"),
        "{\"templates\":[{\"id\":\"x\"}]}",
    )
    .unwrap();
    let (st, res) = root(
        Method::POST,
        "/api/accounts".into(),
        Some(create("tmplbad")),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{res}");
    assert_eq!(res["details"]["reason"], json!("account_templates_invalid"));
    assert!(store.get_account("tmplbad").unwrap().is_none());
    assert!(store.get_zone("tmplbad.example.test").unwrap().is_none());

    // Templates are root's alone.
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (rc, rcsrf) = whm_login(&router, "resellerb").await;
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        &list,
        &rc,
        Some(&rcsrf),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

/// A GET whose answer is not JSON, with its headers; `cookie` is empty for an anonymous call.
async fn raw_get(
    router: &Router,
    ep: EntryPoint,
    path: &str,
    cookie: &str,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let origin = origin_for(ep);
    let mut req = Request::builder()
        .method(Method::GET)
        .uri(path)
        .header(header::HOST, origin.strip_prefix("https://").unwrap())
        .header("x-xpanel-ingress-secret", INGRESS_SECRET)
        .header("x-forwarded-proto", "https");
    if !cookie.is_empty() {
        req = req.header(header::COOKIE, cookie);
    }
    let resp = router
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (status, headers) = (resp.status(), resp.headers().clone());
    let bytes = to_bytes(resp.into_body(), 8 * 1024 * 1024).await.unwrap();
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

#[tokio::test]
async fn the_language_policy_decides_the_offered_locales_and_catalogs_download() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let (router, cookie, csrf) = root_session(&fix).await;
    let (_, view) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/panel/languages",
        &cookie,
        None,
        None,
    )
    .await;
    let (st, saved) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/server/panel/languages",
        &cookie,
        Some(&csrf),
        Some(json!({ "offered": ["ar"], "defaultLocale": "ar", "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");

    // Every panel's sign-in context offers only the policy's locales, with its default.
    let xpanel = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (st, _, body) = raw_get(&xpanel, EntryPoint::Xpanel, "/api/auth/context", "").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let ctx: Value = serde_json::from_str(&body).unwrap();
    let ctx = data(ctx);
    assert_eq!(ctx["defaultLocale"], json!("ar"), "{ctx}");
    assert_eq!(
        ctx["offeredLocales"],
        json!([{ "tag": "ar", "name": "Arabic", "nativeName": "العربية", "dir": "rtl", "script": "Arab" }])
    );
    let owner = owner_mailx_session(&fix).await;
    let (st, prefs) =
        owner_mailx(&owner, Method::GET, "/api/auth/personal-preferences", None).await;
    assert_eq!(st, StatusCode::OK, "{prefs}");
    assert_eq!(prefs["choices"]["locales"], json!(["ar"]));

    // The download link answers the catalog in effect as a PO attachment.
    let (st, headers, po) = raw_get(
        &router,
        EntryPoint::Xwhm,
        "/api/server/panel/languages/ar/catalog",
        &cookie,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{po}");
    assert_eq!(
        headers[header::CONTENT_DISPOSITION],
        "attachment; filename=\"ar.po\""
    );
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/x-gettext-translation")
    );
    let parsed = xpanel_core::i18n::parse_po(&po).expect("a valid PO file");
    assert!(parsed.entries.iter().any(|e| !e.translation.is_empty()));
    let (st, headers, pot) = raw_get(
        &router,
        EntryPoint::Xwhm,
        "/api/server/panel/languages/en/catalog",
        &cookie,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        headers[header::CONTENT_DISPOSITION],
        "attachment; filename=\"en.pot\""
    );
    let template = xpanel_core::i18n::parse_po(&pot).unwrap();
    assert!(template.entries.iter().all(|e| e.translation.is_empty()));
    let (st, _, _) = raw_get(
        &router,
        EntryPoint::Xwhm,
        "/api/server/panel/languages/zz/catalog",
        &cookie,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Only root downloads catalogs.
    let (_, rc, _, _) = login_portal(&router, EntryPoint::Xwhm, "resellera", TEST_PASSWORD).await;
    let (st, _, _) = raw_get(
        &router,
        EntryPoint::Xwhm,
        "/api/server/panel/languages/ar/catalog",
        &rc.unwrap(),
    )
    .await;
    assert!(
        matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{st}"
    );
}

#[tokio::test]
async fn calendar_sharing_reaches_the_host_as_the_signed_in_mailbox() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_mailbox(&fix, "alice", "inbox@alice.example.test");
    seed_mailbox(&fix, "alice", "team@alice.example.test");
    let alice = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xmail));
    let (st, cookie, csrf, _) = login_portal(
        &router,
        EntryPoint::Xmail,
        "inbox@alice.example.test",
        TEST_PASSWORD,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let grant = json!({ "principal": "team@alice.example.test", "permission": "read-write",
        "expectedRevision": "a".repeat(64), "mailbox": "info@foreign.example.test" });
    for method in [Method::POST, Method::DELETE] {
        let (st, body) = authed_request(
            &router,
            EntryPoint::Xmail,
            method,
            "/api/webmail/calendars/calendar/share",
            &cookie,
            Some(&csrf),
            Some(grant.clone()),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{body}");
    }
    let log = agent_log(&fix);
    let lines: Vec<&str> = log
        .lines()
        .filter(|l| {
            l.contains("/mail/op/webmail.calendars.share ")
                || l.contains("/mail/op/webmail.calendars.unshare ")
        })
        .collect();
    assert_eq!(lines.len(), 2, "{log}");
    for line in lines {
        let body: Value = serde_json::from_str(line.split_once(" HTTP/1.1 ").unwrap().1).unwrap();
        // The host op names the caller's own mailbox; the grant stays inside the body.
        assert_eq!(body["mailbox"], "inbox@alice.example.test", "{line}");
        assert_eq!(body["accountId"], alice.id.as_str(), "{line}");
        assert_eq!(body["id"], "calendar");
        assert_eq!(body["body"]["principal"], "team@alice.example.test");
    }
    let calls = log.matches("/mail/op/webmail.calendars.").count();

    // An id escape, a query and a caller without a session are refused before the host.
    for path in [
        "/api/webmail/calendars/..%2Fx/share",
        "/api/webmail/calendars/calendar/share?principal=x",
    ] {
        let (st, _) = authed_request(
            &router,
            EntryPoint::Xmail,
            Method::POST,
            path,
            &cookie,
            Some(&csrf),
            Some(grant.clone()),
        )
        .await;
        assert!(st.is_client_error(), "{path}: {st}");
    }
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xmail,
        Method::POST,
        "/api/webmail/calendars/calendar/share",
        "",
        Some(&csrf),
        Some(grant),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(
        agent_log(&fix)
            .matches("/mail/op/webmail.calendars.")
            .count(),
        calls
    );
}

#[tokio::test]
async fn transfer_sessions_discover_select_resolve_and_review_as_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let root = whm_root(&fix).await;
    let token = format!("xp_{}", "Ab1-".repeat(10) + "Zz_");

    // This server's own source inventory: observed accounts, disk usage and plans.
    let (st, own) = root(Method::GET, "/api/transfers/source/inventory".into(), None).await;
    assert_eq!(st, StatusCode::OK, "{own}");
    assert_eq!(own["source"]["hostname"], json!("panel.example.test"));
    assert_eq!(own["accounts"][0]["username"], json!("alice"));
    assert_eq!(own["accounts"][0]["diskBytes"], json!(4096));

    let (_, creds) = root(Method::GET, "/api/transfers/credentials".into(), None).await;
    let (st, creds) = root(
        Method::POST,
        "/api/transfers/credentials".into(),
        Some(json!({ "label": "old", "token": token, "expectedRevision": creds["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{creds}");
    let token_id = creds["credentials"][0]["id"].clone();
    let auth =
        json!({ "kind": "api-token", "url": "https://old.example.net:2087", "tokenId": token_id });

    // RBAC: a reseller cannot open a transfer session.
    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, body) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/transfers/sessions",
        &rc.unwrap(),
        rx.as_deref(),
        Some(json!({ "auth": auth })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");

    let (st, ws) = root(Method::GET, "/api/transfers/sessions".into(), None).await;
    assert_eq!(st, StatusCode::OK, "{ws}");
    assert_eq!(ws["sessions"], json!([]));
    assert_eq!(ws["capabilities"]["discover"], json!(true));
    assert_eq!(ws["capabilities"]["execute"], json!(true));
    // A live transfer needs the source linked as a node first.
    let (st, body) = root(
        Method::POST,
        "/api/transfers/sessions".into(),
        Some(json!({ "auth": auth, "live": true })),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{body}");
    assert_eq!(body["details"]["reason"], json!("node_not_linked"));
    for bad in [
        json!({ "auth": auth, "live": "yes" }),
        json!({ "auth": { "kind": "api-token", "url": "https://old.example.net", "tokenId": token_id, "token": token } }),
        json!({ "auth": { "kind": "api-token", "url": "http://old.example.net", "tokenId": token_id } }),
    ] {
        let (st, body) = root(Method::POST, "/api/transfers/sessions".into(), Some(bad)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    }
    let (st, created) = root(
        Method::POST,
        "/api/transfers/sessions".into(),
        Some(json!({ "auth": auth })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    assert_eq!(created["session"]["state"], json!("created"));
    let id = created["session"]["id"].as_str().unwrap().to_owned();
    let item = format!("/api/transfers/sessions/{id}");

    let (st, body) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": "0".repeat(64), "action": "discover" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert!(!agent_log(&fix).contains("/transfers/source-call"));
    let (st, found) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": created["revision"], "action": "discover" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{found}");
    assert_eq!(found["session"]["state"], json!("inventoried"));
    assert_eq!(found["summary"]["foundCount"], json!(2));
    assert_eq!(found["discovery"]["totalDiskBytes"], json!(300));
    // The token reached the host once, in the request body; it is in no answer and no saved file.
    let log = agent_log(&fix);
    assert!(log.contains(&format!(
        r#"POST /transfers/source-call HTTP/1.1 {{"method":"GET","path":"/api/transfers/source/inventory","tlsFingerprint":null,"token":"{token}","url":"https://old.example.net:2087"}}"#
    )), "{log}");
    assert!(!found.to_string().contains(&token));
    assert!(
        !fs::read_to_string(fix._sandbox.root.join("server/transfers/sessions.json"))
            .unwrap()
            .contains(&token)
    );

    let (st, selected) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": found["revision"], "action": "select", "accounts": ["alice", "carol"], "plans": ["Gold"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{selected}");
    let ids: Vec<&str> = selected["session"]["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        ["username:alice", "domain:alice:alice.example.test"],
        "{selected}"
    );
    let (st, body) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": selected["revision"], "action": "review" })),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{body}");

    // Every conflict is settled in one step, or none is: an unknown one changes nothing.
    let skip = |id: &str| json!({ "conflictId": id, "resolution": { "action": "skip" } });
    let (st, res) = root(
        Method::PATCH,
        item.clone(),
        Some(
            json!({ "expectedRevision": selected["revision"], "action": "resolve-many",
                     "resolutions": [skip("username:alice"), skip("username:nobody")] }),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{res}");
    let (st, res) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": selected["revision"], "action": "resolve-many",
                     "resolutions": [skip("username:alice"), skip("domain:alice:alice.example.test")] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let rev = res["revision"].clone();
    let (st, reviewed) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": rev, "action": "review" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{reviewed}");
    // The pre-flight reads this server's disk and PHP versions for the accounts left.
    let (st, checked) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "action": "preflight" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{checked}");
    assert_eq!(checked["preflight"]["accounts"], 1);
    assert_eq!(checked["preflight"]["blocking"], json!([]), "{checked}");
    assert_eq!(reviewed["session"]["state"], json!("reviewed"));
    assert_eq!(reviewed["review"]["skipped"], json!(["alice"]));
    assert_eq!(reviewed["review"]["accounts"][0]["target"], json!("carol"));
    assert_eq!(
        reviewed["review"]["accounts"][0]["phpFallback"],
        json!(["5.6"])
    );
    assert_eq!(
        reviewed["review"]["plans"],
        json!([{ "source": "Gold", "action": "create", "target": "Gold" }])
    );
    assert_eq!(reviewed["summary"]["readyCount"], json!(1));
    assert_eq!(reviewed["buildPreview"][0]["target"], json!("carol"));
    assert_eq!(reviewed["digest"].as_str().unwrap().len(), 64);

    // A run confirms the digest the page showed: another one is refused and nothing starts.
    let (st, body) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": reviewed["revision"], "action": "run", "digest": "0".repeat(64) })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert!(!agent_log(&fix).contains("/package"));
    let (st, body) = root(Method::DELETE, item.clone(), None).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    let (st, cancelled) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": reviewed["revision"], "action": "cancel" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{cancelled}");
    let (st, body) = root(Method::DELETE, item, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (_, ws) = root(Method::GET, "/api/transfers/sessions".into(), None).await;
    assert_eq!(ws["sessions"], json!([]));
}

#[tokio::test]
async fn phpmyadmin_sign_on_reaches_the_owner_account_route_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let s = owner_mailx_session(&fix).await;
    let (st, view) = owner_mailx(
        &s,
        Method::GET,
        "/api/account/database-engines/phpmyadmin",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["signon"]["state"], json!("ready"));
    assert_eq!(view["context"]["username"], json!("alice"));
    let (st, issued) = owner_mailx(
        &s,
        Method::POST,
        "/api/account/database-engines/phpmyadmin/sign-on",
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{issued}");
    assert_eq!(issued["ticket"].as_str().map(str::len), Some(43));
    assert!(issued.get("password").is_none());
    let log = agent_log(&fix);
    assert!(
        log.contains("GET /accounts/alice/database-engines/phpmyadmin HTTP/1.1"),
        "{log}"
    );
    assert!(
        log.contains("POST /accounts/alice/database-engines/phpmyadmin/sign-on HTTP/1.1 {}"),
        "{log}"
    );
    owner_mailx_refused_for_reseller(
        &fix,
        &[
            (Method::GET, "/api/account/database-engines/phpmyadmin"),
            (
                Method::POST,
                "/api/account/database-engines/phpmyadmin/sign-on",
            ),
        ],
    )
    .await;
}

#[tokio::test]
async fn phpmyadmin_access_is_validated_saved_with_revision_and_applied() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let root = whm_root(&fix).await;
    let path = "/api/server/databases/phpmyadmin-access".to_owned();
    let (st, view) = root(Method::GET, path.clone(), None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["state"], json!("read"));
    assert_eq!(view["publicAccess"], json!(false));
    assert_eq!(view["httpsPort"], json!(8009));
    assert_eq!(view["actions"]["save"], json!(true));
    assert_eq!(view["host"]["phpVersions"], json!(["8.3"]));
    let revision = view["revision"].as_str().unwrap().to_owned();
    let body = |https: u16, rev: &str| {
        json!({ "publicAccess": true, "httpPort": null, "httpsPort": https, "phpVersion": "8.3",
                "basicAuthUser": "ops", "basicAuthPassword": "Gate-Keeper-2026", "expectedRevision": rev })
    };
    let (st, res) = root(Method::PUT, path.clone(), Some(body(2083, &revision))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    assert_eq!(res["details"]["reason"], json!("phpmyadmin_port_reserved"));
    let (st, res) = root(Method::PUT, path.clone(), Some(body(8009, &"0".repeat(64)))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    assert!(!agent_log(&fix).contains("POST /state/apply"));
    let (st, saved) = root(Method::PUT, path.clone(), Some(body(8009, &revision))).await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["application"]["status"], json!("applied"));
    assert_eq!(saved["basicAuthUser"], json!("ops"));
    assert_ne!(saved["revision"], json!(revision));
    let file = saved_json(&fix, "server/panel/phpmyadmin-access.json");
    assert_eq!(file["publicAccess"], json!(true));
    assert_eq!(file["httpPort"], Value::Null);
    assert!(
        file["basicAuth"]["hash"]
            .as_str()
            .unwrap()
            .starts_with("$6$")
    );
    let raw = fs::read_to_string(
        fix._sandbox
            .root
            .join("server/panel/phpmyadmin-access.json"),
    )
    .unwrap();
    assert!(!raw.contains("Gate-Keeper-2026"));
    let log = agent_log(&fix);
    assert!(log.contains("POST /state/apply"), "{log}");
    assert!(
        !log.contains("Gate-Keeper-2026"),
        "the password never reaches the host"
    );
    // The saved file is what the agent compiles from.
    let access = xpanel_agent::phpmyadmin::read_access(&fix._sandbox.root);
    assert!(access.public_access);
    assert_eq!(access.basic_auth.map(|a| a.user), Some("ops".to_owned()));
}

#[tokio::test]
async fn account_containers_reach_the_agent_for_their_owner_and_their_ports_are_proxied() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let store = test_store(&fix);
    let alice = store.get_account("alice").unwrap().unwrap();
    let domain = store
        .list_domains(Some(&alice.id))
        .unwrap()
        .into_iter()
        .find(|d| d.name == "alice.example.test")
        .unwrap();
    let s = owner_mailx_session(&fix).await;
    let run = json!({ "op": "container.run", "expectedRevision": "0".repeat(64),
        "container": { "name": "web", "image": "docker.io/library/nginx:1.27-alpine", "env": {},
                       "publish": { "port": null, "containerPort": 80 } } });
    let (st, res) = owner_mailx(&s, Method::POST, "/api/account/runtime", Some(run)).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let log = agent_log(&fix);
    assert!(
        log.contains("POST /accounts/alice/runtime HTTP/1.1")
            && log.contains(r#""image":"docker.io/library/nginx:1.27-alpine""#)
            && log.contains(r#""op":"container.run""#),
        "the owner's container reaches the agent for its own account: {log}"
    );
    let (st, res) = owner_mailx(
        &s,
        Method::GET,
        "/api/account/runtime/log?target=ctr%3Aweb",
        None,
    )
    .await;
    assert!(st.is_success(), "{res}");
    assert!(agent_log(&fix).contains("GET /accounts/alice/runtime/log?target=ctr%3Aweb "));

    // The published container port is a loopback target of the owner's proxy rules; a stopped
    // container's port is not.
    let root = "/api/account/domains/proxy-rules";
    let (st, view) = owner_mailx(&s, Method::GET, root, None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["runtimePorts"], json!([4000, 4100]));
    let rule = |target: &str| {
        json!({ "expectedRevision": view["revision"], "domainId": domain.id, "path": "/web",
                "target": target, "websocket": false, "hostHeader": "client", "headers": [] })
    };
    let (st, res) = owner_mailx(&s, Method::POST, root, Some(rule("http://127.0.0.1:5100"))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    assert!(res.to_string().contains("loopback"), "{res}");
    let (st, made) = owner_mailx(&s, Method::POST, root, Some(rule("http://127.0.0.1:4100"))).await;
    assert_eq!(st, StatusCode::CREATED, "{made}");
    assert_eq!(made["rules"][0]["refusal"], Value::Null);

    // A reseller session is refused the owner's runtime routes, and nothing reaches the host.
    owner_mailx_refused_for_reseller(
        &fix,
        &[
            (Method::POST, "/api/account/runtime"),
            (Method::GET, "/api/account/runtime/log?target=ctr%3Aweb"),
        ],
    )
    .await;
}

#[tokio::test]
async fn site_software_catalog_import_offer_and_release_upload_reach_the_agent() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for (method, path) in [
        (Method::PUT, "/api/server/site-software"),
        (Method::POST, "/api/server/site-software/catalog"),
        (Method::POST, "/api/server/site-software/artifacts"),
    ] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            method,
            path,
            &cookie,
            Some(&csrf),
            Some(json!({})),
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st} {res}"
        );
    }
    assert_eq!(agent_log(&fix), "");

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let req = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };
    let (st, view) = req(Method::GET, "/api/server/site-software", None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["host"]["catalog"]["state"], "read");
    assert_eq!(view["host"]["trust"]["keyIds"], json!(["rel-1"]));
    assert_eq!(
        view["actions"],
        json!({ "importCatalog": true, "uploadRelease": true, "runJobs": true })
    );
    assert_eq!(view["offer"]["state"], "default");
    let rev = view["offer"]["revision"].clone();

    // Only applications of the verified catalog can be added.
    let (st, res) = req(
        Method::PUT,
        "/api/server/site-software",
        Some(json!({ "offered": ["wordpress"], "expectedRevision": rev })),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{res}");
    assert_eq!(res["details"]["reason"], "application_not_in_catalog");
    let (st, saved) = req(
        Method::PUT,
        "/api/server/site-software",
        Some(json!({ "offered": ["drupal"], "expectedRevision": rev })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["offer"]["offered"], json!(["drupal"]));
    assert_eq!(saved["host"]["catalog"]["applications"][0]["id"], "drupal");
    assert_eq!(
        saved_json(&fix, "server/site-software.json")["offered"],
        json!(["drupal"])
    );
    let (st, res) = req(
        Method::PUT,
        "/api/server/site-software",
        Some(json!({ "offered": [], "expectedRevision": rev })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");

    let (st, res) = req(
        Method::POST,
        "/api/server/site-software/catalog",
        Some(json!({ "envelope": 1 })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    assert!(!agent_log(&fix).contains("POST /host/site-software/import"));
    let (st, res) = req(
        Method::POST,
        "/api/server/site-software/catalog",
        Some(json!({ "envelope": "{\"keyId\":\"rel-1\"}" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(
        res["import"],
        json!({ "outcome": "imported", "reason": null })
    );
    assert_eq!(res["host"]["catalog"]["sequence"], 4);
    assert_eq!(res["offer"]["offered"], json!(["drupal"]));
    assert!(
        agent_log(&fix).contains(
            r#"POST /host/site-software/import HTTP/1.1 {"envelope":"{\"keyId\":\"rel-1\"}"}"#
        ),
        "{}",
        agent_log(&fix)
    );

    let chunk =
        json!({ "appId": "drupal", "version": "11.1.0", "offset": 0, "contentBase64": "AAECAw==" });
    let (st, res) = req(
        Method::POST,
        "/api/server/site-software/artifacts",
        Some(chunk.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res, json!({ "received": 4, "complete": true, "bytes": 4 }));
    assert!(agent_log(&fix).contains(&format!(
        "POST /host/site-software/artifacts HTTP/1.1 {chunk}"
    )));

    // A job names one listed installation and an update or removal before it reaches the agent.
    let (st, res) = req(
        Method::POST,
        "/api/server/site-software/instances/jobs",
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    assert!(!agent_log(&fix).contains("/host/site-software/instances"));
}

#[tokio::test]
async fn site_compression_choice_reaches_the_agent_only_for_its_owner() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let op = json!({ "op": "compression.save", "expectedRevision": "0".repeat(64),
        "mode": "types", "types": ["text/css"] });
    let user = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "resellera");
    if let (Some(cookie), Some(csrf)) = (cookie, csrf) {
        let (st, res) = authed_request(
            &user,
            EntryPoint::Xpanel,
            Method::POST,
            "/api/account/runtime",
            &cookie,
            Some(&csrf),
            Some(op.clone()),
        )
        .await;
        assert!(st.is_client_error(), "{st} {res}");
    }
    assert!(!agent_log(&fix).contains("/runtime "));

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (st, res) = authed_request(
        &user,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/runtime",
        &cookie.unwrap(),
        Some(&csrf.unwrap()),
        Some(op.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert!(
        agent_log(&fix).contains(&format!("POST /accounts/alice/runtime HTTP/1.1 {op}")),
        "{}",
        agent_log(&fix)
    );
}

#[tokio::test]
async fn saved_state_change_publishes_a_scoped_live_event_only_its_account_receives() {
    use xpanel_api::ws::{EventResyncOptions, EventSubscriber};
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (st, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    assert_eq!(st, StatusCode::OK);
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let (st, view) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/auth/ui-preferences",
        &cookie,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    let before = fix.base_state.hub.latest_seq();
    let (st, saved) = authed_request(
        &router,
        EntryPoint::Xpanel,
        Method::PUT,
        "/api/auth/ui-preferences",
        &cookie,
        Some(&csrf),
        Some(json!({ "uiTheme": "standard", "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");

    let since = |subscriber: &EventSubscriber| {
        fix.base_state
            .hub
            .resync_for(
                subscriber,
                &EventResyncOptions {
                    after_seq: Some(before),
                    ..EventResyncOptions::default()
                },
            )
            .events
            .into_iter()
            .filter(|e| e.event.kind == "state.changed")
            .collect::<Vec<_>>()
    };
    let root = EventSubscriber::Root {
        id: "root".into(),
        username: "root".into(),
    };
    let seen = since(&root);
    assert_eq!(seen.len(), 1, "one event per saved change: {seen:?}");
    let event = &seen[0].event;
    assert_eq!(
        event.data,
        json!({ "op": "ui_preferences.put", "resource": "ui_preferences" })
    );
    let alice_account = event.scope.account_id.clone().expect("account scope");
    assert!(event.scope.mailbox_login.is_none());

    let user = |account_id: &str, mailbox: Option<&str>| EventSubscriber::User {
        id: "u".into(),
        username: "u".into(),
        account_id: account_id.into(),
        mailbox_login: mailbox.map(str::to_owned),
    };
    assert_eq!(since(&user(&alice_account, None)).len(), 1);
    assert!(since(&user("another-account", None)).is_empty());
    assert!(since(&user(&alice_account, Some("info@alice.example.test"))).is_empty());
    let other_reseller = EventSubscriber::Reseller {
        id: fix.reseller_b_id.clone(),
        username: "resellerb".into(),
        owned_account_ids: Default::default(),
    };
    assert!(since(&other_reseller).is_empty());
}

#[tokio::test]
async fn switching_to_openlitespeed_needs_it_installed_and_a_refused_apply_keeps_apache() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let root = whm_root(&fix).await;
    let path = "/api/server/settings".to_owned();
    let engine = || {
        saved_json(&fix, &paths::server_record(ServerRecord::Settings))["settings"]["engine"]
            .clone()
    };
    let (st, view) = root(Method::GET, path.clone(), None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(engine(), json!("apache"));
    let mut body = view["settings"].clone();
    body["engine"] = json!("openlitespeed");
    body["markSetupComplete"] = json!(false);

    // Not installed: refused before anything is saved or applied.
    let (st, res) = root(Method::PUT, path.clone(), Some(body.clone())).await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    assert_eq!(res["details"]["reason"], json!("host_gated"));
    assert_eq!(engine(), json!("apache"));
    let log = agent_log(&fix);
    assert!(
        log.contains("GET /host/services/openlitespeed HTTP/1.1"),
        "{log}"
    );
    assert!(!log.contains("POST /state/apply"), "{log}");

    // Installed, but its configuration test fails: the saved engine goes back to Apache.
    let marker = |name: &str| fix._sandbox.root.join(name);
    fs::write(marker("ols-installed"), "").unwrap();
    fs::write(marker("ols-config-test-fails"), "").unwrap();
    let (st, res) = root(Method::PUT, path.clone(), Some(body.clone())).await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{res}");
    assert_eq!(res["code"], json!("CONFIG_TEST_FAILED"), "{res}");
    assert_eq!(res["details"]["stateChanged"], json!(false), "{res}");
    assert_eq!(engine(), json!("apache"));
    assert!(agent_log(&fix).contains("POST /state/apply refused"));

    // The host accepts it: saved and applied.
    fs::remove_file(marker("ols-config-test-fails")).unwrap();
    let (st, res) = root(Method::PUT, path.clone(), Some(body.clone())).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["settings"]["engine"], json!("openlitespeed"));
    assert_eq!(engine(), json!("openlitespeed"));
    assert!(agent_log(&fix).contains("POST /state/apply HTTP/1.1"));

    // Back to Apache needs no OpenLiteSpeed check.
    let checks = agent_log(&fix)
        .matches("GET /host/services/openlitespeed")
        .count();
    body["engine"] = json!("apache");
    let (st, res) = root(Method::PUT, path.clone(), Some(body.clone())).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(engine(), json!("apache"));
    assert_eq!(
        agent_log(&fix)
            .matches("GET /host/services/openlitespeed")
            .count(),
        checks
    );

    // A reseller cannot switch the server's engine.
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (st, cookie, csrf, res) =
        login_portal(&router, EntryPoint::Xwhm, "resellera", TEST_PASSWORD).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    body["engine"] = json!("openlitespeed");
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::PUT,
        &path,
        &cookie.unwrap(),
        Some(&csrf.unwrap()),
        Some(body),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{res}");
    assert_eq!(engine(), json!("apache"));
}

#[tokio::test]
async fn dns_cluster_members_are_proved_sealed_synced_and_answered_through_the_agent() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let req = |method: Method, path: &str, body: Option<Value>| {
        let (router, cookie, csrf, path) = (
            router.clone(),
            cookie.clone(),
            csrf.clone(),
            path.to_owned(),
        );
        async move {
            authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                &path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };
    let member_token = format!("xpdc_{}", "M".repeat(43));
    let (_, view) = req(Method::GET, "/api/server/dns-cluster", None).await;
    let (st, view) = req(
        Method::PUT,
        "/api/server/dns-cluster",
        Some(
            json!({ "enabled": true, "failureThreshold": 5, "expectedRevision": view["revision"] }),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    let add = |rev: &Value| {
        json!({ "name": "ns3.example.test", "address": "192.0.2.3", "port": 2087, "pin": "b".repeat(64),
        "token": member_token, "role": "synchronize", "expectedRevision": rev })
    };
    let (st, res) = req(
        Method::POST,
        "/api/server/dns-cluster/members",
        Some(add(&json!("0".repeat(64)))),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    // The member is proved over its pinned channel first, then saved with its token sealed.
    let (st, view) = req(
        Method::POST,
        "/api/server/dns-cluster/members",
        Some(add(&view["revision"])),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    let log = agent_log(&fix);
    let hello = log
        .lines()
        .find(|l| l.starts_with("POST /host/dns-cluster/hello "))
        .unwrap();
    assert!(
        hello.contains(&member_token) && hello.contains(r#""pin":"bbbb"#),
        "{hello}"
    );
    let saved = saved_json(&fix, "server/dns/cluster.json");
    let sealed = saved["members"][0]["tokenSealed"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(sealed.len(), 152);
    let raw = fs::read_to_string(fix._sandbox.root.join("server/dns/cluster.json")).unwrap();
    assert!(!raw.contains(&member_token));
    assert!(saved["members"][0].get("token").is_none());
    // Views carry what the agent observed and never a token or a sealed token.
    let text = view.to_string();
    assert!(
        !text.contains(&member_token) && !text.contains(&sealed),
        "{view}"
    );
    assert_eq!(view["observation"], "read");
    assert_eq!(view["members"][0]["runtime"]["state"], "ok");
    assert_eq!(view["conflicts"][0]["reason"], "modified_here");
    assert_eq!(view["pin"], "d".repeat(64));
    // Synchronising hands the agent the unsealed token for this request only.
    let (st, res) = req(
        Method::POST,
        "/api/server/dns-cluster/sync",
        Some(json!({ "mode": "one-all", "zone": "example.test", "member": null, "includeMissing": false, "force": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["members"][0]["written"], 1);
    assert!(!res.to_string().contains(&member_token));
    let log = agent_log(&fix);
    let sync = log
        .lines()
        .find(|l| l.starts_with("POST /host/dns-cluster/sync "))
        .unwrap();
    assert!(
        sync.contains(r#""mode":"push""#) && sync.contains(r#""zone":"example.test""#),
        "{sync}"
    );
    assert!(
        sync.contains(&member_token) && sync.contains(r#""failureThreshold":5"#),
        "{sync}"
    );
    let (st, res) = req(
        Method::POST,
        "/api/server/dns-cluster/sync",
        Some(json!({ "mode": "one-here", "zone": "example.test", "member": "ns3.example.test", "includeMissing": false, "force": true })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    let (st, res) = req(
        Method::POST,
        "/api/server/dns-cluster/members/ns3.example.test/reset",
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert!(agent_log(&fix).contains("POST /host/dns-cluster/reset "));
    // A new token is proved before it replaces the saved one.
    let new_token = format!("xpdc_{}", "N".repeat(43));
    let (st, view) = req(
        Method::PUT,
        "/api/server/dns-cluster/members/ns3.example.test",
        Some(json!({ "role": "write-only", "pin": null, "token": new_token, "expectedRevision": res["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["members"][0]["role"], "write-only");
    assert!(agent_log(&fix).contains(&new_token));
    let resealed = saved_json(&fix, "server/dns/cluster.json")["members"][0]["tokenSealed"].clone();
    assert_ne!(resealed, json!(sealed));
    assert!(
        !fs::read_to_string(fix._sandbox.root.join("server/dns/cluster.json"))
            .unwrap()
            .contains(&new_token)
    );

    // Calls from another member: its token, from its own address, for an active root.
    let (st, issued) = req(
        Method::POST,
        "/api/server/dns-cluster/inbound",
        Some(json!({ "name": "ns2.example.test", "address": "192.0.2.2", "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{issued}");
    let inbound = issued["token"].as_str().unwrap().to_owned();
    let peer = |method: Method, path: &str, token: &str, ip: &str, body: Option<Value>| {
        let mut b = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "panel.example.test:2087")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header("x-xpanel-ingress-secret", INGRESS_SECRET)
            .header("x-forwarded-proto", "https")
            .header("x-real-ip", ip);
        if body.is_some() {
            b = b.header(header::CONTENT_TYPE, "application/json");
        }
        let request = b
            .body(body.map_or_else(Body::empty, |v| Body::from(v.to_string())))
            .unwrap();
        let router = router.clone();
        async move {
            let resp = router.oneshot(request).await.unwrap();
            let st = resp.status();
            let v: Value =
                serde_json::from_slice(&to_bytes(resp.into_body(), 65536).await.unwrap())
                    .unwrap_or(Value::Null);
            (st, v)
        }
    };
    let (st, res) = peer(
        Method::GET,
        "/api/cluster/dns/hello",
        &inbound,
        "192.0.2.2",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res, json!({ "protocol": 1, "member": "ns2.example.test" }));
    let (st, res) = peer(
        Method::GET,
        "/api/cluster/dns/hello",
        &inbound,
        "192.0.2.9",
        None,
    )
    .await;
    assert_eq!(
        (st, res["code"].clone()),
        (StatusCode::FORBIDDEN, json!("address_not_allowed"))
    );
    let (st, res) = peer(
        Method::GET,
        "/api/cluster/dns/hello",
        &member_token,
        "192.0.2.2",
        None,
    )
    .await;
    assert_eq!(
        (st, res["code"].clone()),
        (StatusCode::UNAUTHORIZED, json!("token_invalid"))
    );
    let text = "$ORIGIN example.test.\n@ 3600 IN SOA ns1.example.test. hostmaster.example.test. 7 3600 1800 1209600 3600\n";
    let (st, res) = peer(
        Method::PUT,
        "/api/cluster/dns/zones/example.test",
        &inbound,
        "192.0.2.2",
        Some(json!({ "serial": 7, "text": text, "force": false })),
    )
    .await;
    assert_eq!(
        (st, res["outcome"].clone()),
        (StatusCode::OK, json!("written")),
        "{res}"
    );
    let forwarded = agent_log(&fix);
    let put = forwarded
        .lines()
        .find(|l| l.starts_with("POST /host/dns-cluster/peer "))
        .unwrap();
    assert!(
        put.contains(r#""op":"put""#)
            && put.contains(r#""peer":"ns2.example.test""#)
            && put.contains(r#""zone":"example.test""#),
        "{put}"
    );
    assert!(!put.contains(&inbound));
    let (st, res) = peer(
        Method::PUT,
        "/api/cluster/dns/zones/example.test",
        &inbound,
        "192.0.2.2",
        Some(json!({ "serial": 7, "text": text })),
    )
    .await;
    assert_eq!(
        (st, res["code"].clone()),
        (StatusCode::UNPROCESSABLE_ENTITY, json!("body_invalid"))
    );
    // Turned off, members are refused and nothing is synchronised.
    let (_, view) = req(Method::GET, "/api/server/dns-cluster", None).await;
    let (st, _) = req(
        Method::PUT,
        "/api/server/dns-cluster",
        Some(json!({ "enabled": false, "failureThreshold": 5, "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, res) = peer(
        Method::GET,
        "/api/cluster/dns/hello",
        &inbound,
        "192.0.2.2",
        None,
    )
    .await;
    assert_eq!(
        (st, res["code"].clone()),
        (StatusCode::FORBIDDEN, json!("cluster_disabled"))
    );
    let (st, res) = req(
        Method::POST,
        "/api/server/dns-cluster/sync",
        Some(json!({ "mode": "all-all", "zone": null, "member": null, "includeMissing": false, "force": false })),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{res}");
    assert_eq!(res["details"]["reason"], "cluster_disabled");

    // Resellers reach none of it.
    let (_, rb_cookie, rb_csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellerb");
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/dns-cluster/members",
        &rb_cookie.unwrap(),
        Some(&rb_csrf.unwrap()),
        Some(add(&view["revision"])),
    )
    .await;
    assert!(
        matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{st}"
    );
}

/// A host transfer task as the agent answers it: a package of alice, or any finished step.
fn transfer_task(state: &str) -> Value {
    json!({
        "id": "6f1c1c2e-8a43-4c1e-9a7e-2f0c5b9d4e11", "kind": "package", "username": "alice",
        "state": state, "createdAt": "2026-12-16T00:00:00.000Z", "updatedAt": "2026-12-16T00:00:01.000Z",
        "error": null,
        "result": {
            "artifacts": [{ "name": "account.tar.gz", "bytes": 2048, "sha256": "a".repeat(64) }],
            "home": { "bytes": 2048, "compared": true },
            "databases": [{ "name": "carol_shop" }],
        },
    })
}

const TRANSFER_PACKAGE: &str = "0b0e6f53-2f7e-4c5e-9a43-9e1c7c2b1f00";

fn transfer_signature(token: &str, manifest: &Value) -> String {
    use hmac::{Hmac, KeyInit, Mac};
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(token.as_bytes()).unwrap();
    mac.update(manifest.to_string().as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// The account carol as old.example.net packages it.
fn transfer_carol_bundle() -> Value {
    let domain = |name: &str, kind: &str, parent: Value, root: &str| {
        json!({
            "name": name, "kind": kind, "parent": parent, "docRoot": root, "siteType": "php",
            "upstream": null, "redirect": null, "php": { "version": "5.6" }, "wildcard": false,
            "suspended": false, "expiresAt": null, "pathQuotaMb": "unlimited",
        })
    };
    json!({
        "account": { "username": "carol", "home": "/home/carol", "primaryDomain": "carol.example.org",
                     "contactEmail": "carol@carol.example.org", "ipv4": "203.0.113.9" },
        "plan": {},
        "domains": [
            domain("carol.example.org", "primary", Value::Null, "/home/carol/public_html"),
            domain("shop.carol.example.org", "subdomain", json!("carol.example.org"), "/home/carol/shop"),
        ],
        "databases": [{ "name": "carol_shop" }],
        "databaseUsers": [{ "name": "carol_shop", "authPlugin": "mysql_native_password",
                            "authString": format!("*{}", "AB12".repeat(10)),
                            "grants": [{ "database": "carol_shop", "privileges": ["SELECT", "INSERT"] }] }],
        "mailboxes": [{ "login": "info@carol.example.org", "passwordHash": "{SHA512-CRYPT}$6$saltsalt$abcdefghijklmnop",
                        "services": { "email": true, "ftp": false, "webdisk": false },
                        "mailboxQuotaMb": 1024, "ftpDir": "" }],
        "zones": [{ "name": "carol.example.org", "records": [
            { "name": "www", "type": "CNAME", "ttl": 3600, "content": "carol.example.org.", "priority": null },
        ] }],
        "cron": [{ "schedule": "*/5 * * * *", "command": "/usr/bin/php /home/carol/public_html/cron.php",
                   "comment": "queue", "enabled": true, "maxRuntimeSec": null }],
    })
}

/// What old.example.net answers each transfer source route, signed with the token sent.
fn transfer_source_reply(sent: &Value) -> Value {
    let path = sent["path"].as_str().unwrap_or_default();
    let base = "/api/transfers/source/accounts/carol/package";
    let body = match (sent["method"].as_str().unwrap_or_default(), path) {
        ("GET", "/api/transfers/source/inventory") => transfer_source_inventory(),
        ("POST", p) if p == base => json!({ "package": TRANSFER_PACKAGE }),
        ("GET", p) if p == format!("{base}/{TRANSFER_PACKAGE}") => {
            let manifest = json!({
                "source": "old.example.net", "username": "carol", "package": TRANSFER_PACKAGE,
                "createdAt": "2026-12-16T00:00:00.000Z",
                "artifacts": [{ "name": "account.tar.gz", "bytes": 2048, "sha256": "a".repeat(64) }],
                "bundle": transfer_carol_bundle(),
            });
            let signature =
                transfer_signature(sent["token"].as_str().unwrap_or_default(), &manifest);
            json!({ "state": "ready", "manifest": manifest, "signature": signature })
        }
        ("DELETE", _) => json!({ "discarded": true }),
        _ => return json!({ "status": 404, "contentType": "application/json", "body": "{}" }),
    };
    json!({ "status": 200, "contentType": "application/json", "body": body.to_string() })
}

/// A request that authenticates with an API token and no cookie.
async fn bearer_request(
    router: &Router,
    method: Method,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value, Vec<u8>) {
    let origin = origin_for(EntryPoint::Xwhm);
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, origin.strip_prefix("https://").unwrap())
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("x-xpanel-ingress-secret", INGRESS_SECRET)
        .header("x-forwarded-proto", "https");
    let req_body = match body {
        Some(v) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let resp = router
        .clone()
        .oneshot(builder.body(req_body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 256 * 1024)
        .await
        .unwrap()
        .to_vec();
    (
        status,
        data(serde_json::from_slice(&bytes).unwrap_or(Value::Null)),
        bytes,
    )
}

#[tokio::test]
async fn transfer_source_packages_need_a_scoped_root_token_and_sign_their_manifest() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let root = whm_root(&fix).await;
    let package = "/api/transfers/source/accounts/alice/package";

    // A cookie session holds no token to sign with.
    let (st, body) = root(Method::POST, package.into(), Some(json!({}))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    let mut tokens = Vec::new();
    for (name, scopes) in [
        ("other", json!(["backups:read"])),
        ("source", json!(["lifecycle:read"])),
    ] {
        let (st, made) = root(
            Method::POST,
            "/api/server/panel/api-tokens".into(),
            Some(json!({ "name": name, "scopes": scopes, "expiresInDays": 1 })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "{made}");
        tokens.push(made["secret"].as_str().unwrap().to_owned());
    }
    // The route policy names the scope: lifecycle read, for every package route.
    let (other, token) = (&tokens[0], &tokens[1]);
    let (st, body, _) = bearer_request(&whm, Method::POST, package, other, Some(json!({}))).await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "a token without the lifecycle scope cannot package: {body}"
    );
    let (st, body, _) = bearer_request(
        &whm,
        Method::POST,
        package,
        token,
        Some(json!({ "base": TRANSFER_PACKAGE })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    let (st, body, _) = bearer_request(
        &whm,
        Method::POST,
        "/api/transfers/source/accounts/zed/package",
        token,
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{body}");
    assert!(!agent_log(&fix).contains("POST /transfers/tasks"));

    let (st, started, _) =
        bearer_request(&whm, Method::POST, package, token, Some(json!({}))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{started}");
    let id = started["package"].as_str().unwrap().to_owned();
    assert!(
        agent_log(&fix)
            .contains(r#"POST /transfers/tasks HTTP/1.1 {"kind":"package","username":"alice"}"#)
    );

    let (st, ready, _) =
        bearer_request(&whm, Method::GET, &format!("{package}/{id}"), token, None).await;
    assert_eq!(st, StatusCode::OK, "{ready}");
    assert_eq!(ready["state"], json!("ready"));
    let manifest = &ready["manifest"];
    assert_eq!(
        ready["signature"],
        json!(transfer_signature(token, manifest))
    );
    assert_eq!(manifest["source"], json!("panel.example.test"));
    assert_eq!(manifest["package"], json!(id));
    assert_eq!(manifest["artifacts"][0]["name"], json!("account.tar.gz"));
    assert_eq!(manifest["bundle"]["account"]["username"], json!("alice"));
    assert!(
        manifest["bundle"]["domains"]
            .as_array()
            .is_some_and(|d| !d.is_empty())
    );
    // Another account's name never reads this package.
    let (st, _, _) = bearer_request(
        &whm,
        Method::GET,
        &format!("/api/transfers/source/accounts/bob/package/{id}"),
        token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, _, _) = bearer_request(
        &whm,
        Method::GET,
        &format!("{package}/{id}/account.tar.gz"),
        token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(agent_log(&fix).contains(&format!("GET /transfers/packages/{id}/account.tar.gz ")));
    let (st, _, _) = bearer_request(
        &whm,
        Method::GET,
        &format!("{package}/{id}/etc.tar.gz"),
        token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, body, _) = bearer_request(
        &whm,
        Method::DELETE,
        &format!("{package}/{id}"),
        other,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    let (st, body, _) = bearer_request(
        &whm,
        Method::DELETE,
        &format!("{package}/{id}"),
        token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "discarded": true }));
    assert!(agent_log(&fix).contains(&format!("DELETE /transfers/tasks/{id} ")));
}

#[tokio::test]
async fn transfer_run_moves_a_reviewed_account_and_records_each_result() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let root = whm_root(&fix).await;
    let token = format!("xp_{}", "Ab1-".repeat(10) + "Zz_");
    let (_, creds) = root(Method::GET, "/api/transfers/credentials".into(), None).await;
    let (_, creds) = root(
        Method::POST,
        "/api/transfers/credentials".into(),
        Some(json!({ "label": "old", "token": token, "expectedRevision": creds["revision"] })),
    )
    .await;
    let auth = json!({ "kind": "api-token", "url": "https://old.example.net:2087", "tokenId": creds["credentials"][0]["id"] });
    let (_, created) = root(
        Method::POST,
        "/api/transfers/sessions".into(),
        Some(json!({ "auth": auth })),
    )
    .await;
    let item = format!(
        "/api/transfers/sessions/{}",
        created["session"]["id"].as_str().unwrap()
    );
    let (_, found) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": created["revision"], "action": "discover" })),
    )
    .await;
    let (_, selected) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": found["revision"], "action": "select", "accounts": ["carol"], "plans": [] })),
    )
    .await;
    let (st, resolved) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": selected["revision"], "action": "resolve", "conflictId": "plan-missing:carol", "resolution": { "action": "map-plan", "to": "StandardPlan" } })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{resolved}");
    let (st, reviewed) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": resolved["revision"], "action": "review" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{reviewed}");
    let run = json!({ "expectedRevision": reviewed["revision"], "action": "run", "digest": reviewed["digest"] });

    // RBAC: a reseller cannot run it; a stale revision changes nothing.
    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, _) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::PATCH,
        &item,
        &rc.unwrap(),
        rx.as_deref(),
        Some(run.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let mut stale = run.clone();
    stale["expectedRevision"] = json!("0".repeat(64));
    let (st, body) = root(Method::PATCH, item.clone(), Some(stale)).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    let (st, body) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": reviewed["revision"], "action": "stop" })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "only a running transfer stops: {body}"
    );
    assert!(!agent_log(&fix).contains("/package"));

    let (st, started) = root(Method::PATCH, item.clone(), Some(run.clone())).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{started}");
    assert_eq!(started["session"]["state"], json!("applying"));
    let mut session = Value::Null;
    for _ in 0..400 {
        let (_, ws) = root(Method::GET, "/api/transfers/sessions".into(), None).await;
        session = ws["sessions"][0].clone();
        if session["session"]["state"] != "applying" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let s = &session["session"];
    assert_eq!(s["state"], json!("completed"), "{session}");
    assert_eq!(s["progress"]["carol"]["phase"], json!("done"), "{session}");
    assert_eq!(s["progress"]["carol"]["bytes"], json!(2048), "{session}");
    assert!(
        s["progress"]["carol"]["phaseStartedAt"].is_string(),
        "{session}"
    );
    let result = &s["results"]["carol"];
    assert_eq!(
        result["domains"],
        json!(["carol.example.org", "shop.carol.example.org"])
    );
    assert_eq!(result["databases"], json!(["carol_shop"]));
    assert_eq!(result["mailboxes"], json!(1));
    assert_eq!(result["cronJobs"], json!(1));
    assert_eq!(result["home"], json!({ "bytes": 2048, "compared": true }));
    assert_eq!(result["plan"], json!("StandardPlan"));
    assert_eq!(result["rolledBack"], json!(false));

    // The account is rebuilt here from the signed bundle, with a fresh uid and the mapped plan.
    let store = test_store(&fix);
    let carol = store.get_account("carol").unwrap().expect("carol moved");
    assert_eq!(result["createdAccountId"], json!(carol.id));
    let plan = store
        .list_plans(None)
        .unwrap()
        .into_iter()
        .find(|p| p.id == carol.plan_id)
        .unwrap();
    assert_eq!(plan.name, "StandardPlan");
    let shop = store
        .list_domains(Some(&carol.id))
        .unwrap()
        .into_iter()
        .find(|d| d.name == "shop.carol.example.org")
        .expect("subdomain moved");
    assert_eq!(shop.doc_root, format!("{}/shop", carol.home));
    let snap = store.read_snapshot().unwrap();
    assert!(
        snap.databases
            .iter()
            .any(|d| d.account_id == carol.id && d.name == "carol_shop")
    );
    let user = snap
        .database_users
        .iter()
        .find(|u| u.name == "carol_shop")
        .expect("db user moved");
    assert_eq!(user.auth_string, format!("*{}", "AB12".repeat(10)));
    assert_eq!(user.grants.len(), 1);
    let mailbox = snap
        .service_users
        .iter()
        .find(|m| m.login == "info@carol.example.org")
        .expect("mailbox moved");
    assert_eq!(
        mailbox.password_hash,
        "{SHA512-CRYPT}$6$saltsalt$abcdefghijklmnop"
    );
    let job = snap
        .cron_jobs
        .iter()
        .find(|j| j.account_id == carol.id)
        .expect("cron moved");
    assert_eq!(
        job.command,
        format!("/usr/bin/php {}/public_html/cron.php", carol.home)
    );

    // Every host step ran in order; the source package and the copy were removed.
    let log = agent_log(&fix);
    let at = |needle: &str| {
        log.find(needle)
            .unwrap_or_else(|| panic!("{needle} missing: {log}"))
    };
    let package = at(r#""method":"POST","path":"/api/transfers/source/accounts/carol/package""#);
    let fetch = at(r#""kind":"fetch""#);
    // The account is saved and applied here after the copy, before the restore.
    let import = fetch
        + log[fetch..]
            .find("POST /state/apply ")
            .expect("import applied");
    let restore = at(
        r#"{"databases":[{"source":"carol_shop","target":"carol_shop"}],"fetch":"6f1c1c2e-8a43-4c1e-9a7e-2f0c5b9d4e11","kind":"restore","username":"carol"}"#,
    );
    assert!(
        package < fetch && fetch < import && import < restore,
        "{log}"
    );
    assert!(log.contains(&format!(r#""method":"DELETE","path":"/api/transfers/source/accounts/carol/package/{TRANSFER_PACKAGE}""#)));
    // The token went to the host only; the session file and its answers never hold it.
    assert!(!session.to_string().contains(&token));
    assert!(
        !fs::read_to_string(fix._sandbox.root.join("server/transfers/sessions.json"))
            .unwrap()
            .contains(&token)
    );

    // A finished run does not run again, and nothing was moved live to revert.
    let (st, _) = root(Method::PATCH, item.clone(), Some(json!({ "expectedRevision": session["revision"], "action": "run", "digest": reviewed["digest"] }))).await;
    assert_eq!(st, StatusCode::CONFLICT);
    // The moved account was checked here before it counted as moved.
    let checked = serde_json::to_string(&session).unwrap();
    assert!(checked.contains(r#""verification":{"#), "{session}");
    assert!(!checked.contains(r#""state":"failed""#), "{session}");
    // Nor is a completed one retried: it has no account left to move.
    let (st, body) = root(Method::PATCH, item.clone(), Some(json!({ "expectedRevision": session["revision"], "action": "retry", "digest": reviewed["digest"] }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    let db = fix.base_state.db.clone().unwrap();
    let audit = serde_json::to_string(
        &xpanel_db::repos::audit::list_audit(&db, &Default::default()).unwrap(),
    )
    .unwrap();
    for action in [
        "transfer.run.started",
        "transfer.account.done",
        "transfer.run.finished",
    ] {
        assert!(audit.contains(action), "{action}: {audit}");
    }
    let (st, body) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "action": "revert", "account": "carol" })),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{body}");
    assert_eq!(body["details"]["reason"], json!("revert_preview_required"));
    let (st, body) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "action": "revert-preview", "account": "carol" })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{body}");

    // A restart in the middle of the move: the run is read back as stopped, and a retry removes
    // what it left here, by the id it recorded, and moves the account again.
    let file = fix._sandbox.root.join("server/transfers/sessions.json");
    let mut saved: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    let left = store.get_account("carol").unwrap().unwrap().id;
    for s in saved["sessions"].as_array_mut().into_iter().flatten() {
        s["state"] = json!("applying");
        s["progress"]["carol"]["phase"] = json!("reconciling");
        s["results"]["carol"] = json!({ "createdAccountId": left });
    }
    fs::write(&file, saved.to_string()).unwrap();
    let (_, listed) = root(Method::GET, "/api/transfers/sessions".into(), None).await;
    let stopped = listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == session["id"])
        .unwrap()
        .clone();
    assert_eq!(stopped["session"]["state"], json!("failed"), "{stopped}");
    let (st, body) = root(Method::PATCH, item.clone(), Some(json!({ "expectedRevision": stopped["revision"], "action": "retry", "digest": reviewed["digest"] }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{body}");
    let mut resumed = Value::Null;
    for _ in 0..400 {
        let (_, ws) = root(Method::GET, "/api/transfers/sessions".into(), None).await;
        resumed = ws["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == session["id"])
            .unwrap()
            .clone();
        if resumed["session"]["state"] != "applying" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(
        resumed["session"]["progress"]["carol"]["phase"],
        json!("done"),
        "{resumed}"
    );
    let again = store.get_account("carol").unwrap().unwrap().id;
    assert_ne!(again, left, "the leftover account was replaced");

    let (st, body) = root(Method::DELETE, item, None).await;
    assert_eq!(
        st,
        StatusCode::OK,
        "a finished session can be removed: {body}"
    );
}

#[tokio::test]
async fn phppgadmin_sign_on_reaches_the_owner_account_route_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let s = owner_mailx_session(&fix).await;
    let (st, view) = owner_mailx(
        &s,
        Method::GET,
        "/api/account/database-engines/phppgadmin",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["client"], json!("phppgadmin"));
    assert_eq!(view["signon"]["state"], json!("ready"));
    let (st, issued) = owner_mailx(
        &s,
        Method::POST,
        "/api/account/database-engines/phppgadmin/sign-on",
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{issued}");
    assert_eq!(issued["client"], json!("phppgadmin"));
    assert_eq!(issued["ticket"].as_str().map(str::len), Some(43));
    assert!(issued.get("password").is_none());
    let log = agent_log(&fix);
    assert!(
        log.contains("GET /accounts/alice/database-engines/phppgadmin HTTP/1.1"),
        "{log}"
    );
    assert!(
        log.contains("POST /accounts/alice/database-engines/phppgadmin/sign-on HTTP/1.1 {}"),
        "{log}"
    );
    owner_mailx_refused_for_reseller(
        &fix,
        &[
            (Method::GET, "/api/account/database-engines/phppgadmin"),
            (
                Method::POST,
                "/api/account/database-engines/phppgadmin/sign-on",
            ),
        ],
    )
    .await;
}

#[tokio::test]
async fn database_service_files_keys_and_backups_reach_the_host_for_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let root = whm_root(&fix).await;
    let base = "/api/server/databases/services";
    for (path, body, host) in [
        (
            "postgresql/hba",
            json!({ "text": "local all postgres peer\n", "expectedRevision": "r1" }),
            r#"POST /host/databases/services/postgresql/hba HTTP/1.1 {"expectedRevision":"r1","text":"local all postgres peer\n"}"#,
        ),
        (
            "redis/keys",
            json!({ "db": 0, "cursor": "0", "match": "" }),
            r#"POST /host/databases/services/redis/keys HTTP/1.1 {"cursor":"0","db":0,"match":""}"#,
        ),
        (
            "redis/password",
            json!({ "password": "Strong-Pass_2026!" }),
            "POST /host/databases/services/redis/password HTTP/1.1",
        ),
        (
            "mongodb/backup",
            json!({ "database": null }),
            r#"POST /host/databases/services/mongodb/backup HTTP/1.1 {"database":null}"#,
        ),
    ] {
        let (st, res) = root(Method::POST, format!("{base}/{path}"), Some(body)).await;
        assert_eq!(st, StatusCode::OK, "{path}: {res}");
        assert!(
            agent_log(&fix).contains(host),
            "{path}: {}",
            agent_log(&fix)
        );
    }
    let (st, res) = root(Method::GET, format!("{base}/redis/versions"), None).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert!(agent_log(&fix).contains("GET /host/databases/services/redis/versions HTTP"));
    owner_mailx_refused_for_reseller(
        &fix,
        &[
            (Method::GET, "/api/server/databases/services/redis/config"),
            (Method::POST, "/api/server/databases/services/redis/config"),
            (Method::POST, "/api/server/databases/services/redis/keys"),
            (
                Method::POST,
                "/api/server/databases/services/mongodb/restore",
            ),
            (
                Method::POST,
                "/api/server/databases/services/mongodb/import",
            ),
        ],
    )
    .await;
}

#[tokio::test]
async fn a_refused_host_change_is_audited_with_the_error_the_client_saw() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let root = whm_root(&fix).await;
    let (st, res) = root(
        Method::POST,
        "/api/server/databases/services/mongodb/database".to_owned(),
        Some(json!({ "name": "taken", "user": "taken_owner", "password": "Strong-Pass_2026!" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    let db = fix.base_state.db.clone().unwrap();
    let audit = xpanel_db::repos::audit::list_audit(&db, &Default::default()).unwrap();
    let entry = audit
        .iter()
        .find(|e| e.action == "server.databases.services.mongodb.database")
        .expect("the refused change is audited");
    assert_eq!(entry.outcome, xpanel_core::AuditOutcome::Failed);
    assert_eq!(
        serde_json::to_value(&entry.detail).unwrap(),
        json!({ "error": { "code": "CONFLICT", "message": "the database taken already exists",
            "reason": "database_exists" } })
    );
    let text = serde_json::to_string(&audit).unwrap();
    assert!(
        !text.contains("Strong-Pass_2026!") && !text.contains("taken_owner"),
        "the request never reaches the audit: {text}"
    );
}

#[tokio::test]
async fn a_mongodb_archive_arrives_in_chunks_and_is_handed_to_the_host_once() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let root = whm_root(&fix).await;
    let path = "/api/server/databases/services/mongodb/import".to_owned();
    let (st, res) = root(
        Method::POST,
        path.clone(),
        Some(json!({ "filename": "dump.zip", "bytes": 6 })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    let (st, started) = root(
        Method::POST,
        path.clone(),
        Some(json!({ "filename": "shop.archive.gz", "bytes": 6 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{started}");
    assert_eq!(started["chunkBytes"], json!(4 * 1024 * 1024));
    let id = started["id"].as_str().unwrap().to_owned();
    let chunk = |offset: u64, data: &str| json!({ "offset": offset, "data": data });
    let (st, res) = root(Method::PUT, format!("{path}/{id}"), Some(chunk(0, "YWJj"))).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["complete"], json!(false));
    let (st, res) = root(Method::PUT, format!("{path}/{id}"), Some(chunk(0, "ZGVm"))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    assert_eq!(res["details"]["received"], json!(3));
    assert!(!agent_log(&fix).contains("services/mongodb/import"));
    let (st, res) = root(Method::PUT, format!("{path}/{id}"), Some(chunk(3, "ZGVm"))).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["complete"], json!(true));
    let archive = fix
        ._sandbox
        .root
        .join(format!("server/transfers/mongodb/{id}.archive.gz"));
    assert_eq!(fs::read(&archive).unwrap(), b"abcdef");
    let log = agent_log(&fix);
    assert!(
        log.contains(&format!(
            r#"POST /host/databases/services/mongodb/import HTTP/1.1 {{"filename":"shop.archive.gz","id":"{id}"}}"#
        )),
        "{log}"
    );
    // The finished upload is closed: a late chunk finds nothing.
    let (st, res) = root(Method::PUT, format!("{path}/{id}"), Some(chunk(6, "Zw=="))).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{res}");
}

#[tokio::test]
async fn backup_destination_retention_and_space_are_read_and_applied_by_the_agent() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let (router, cookie, csrf) = root_session(&fix).await;
    let call = |method: Method, path: String, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xwhm,
                method,
                &path,
                cookie,
                Some(csrf),
                body,
            )
            .await
        }
    };
    let lifecycle = "/api/backups/workspace/destination-lifecycle".to_owned();
    let revision = call(Method::GET, lifecycle.clone(), None).await.1["revision"].clone();
    let (st, res) = call(
        Method::POST,
        "/api/backups/workspace/destinations".into(),
        Some(json!({
            "name": "Offsite", "kind": "sftp", "endpoint": "sftp://backup.example.test:2222",
            "bucket": null, "region": null, "pathPrefix": "/srv/backups", "username": "bk",
            "retentionDays": 30, "credentialRef": "offsite", "expectedRevision": revision,
        })),
    )
    .await;
    assert!(st.is_success(), "{res}");
    let id = res["destination"]["id"].as_str().unwrap().to_owned();

    let (st, res) = call(
        Method::GET,
        format!("/api/backups/workspace/destinations/{id}/retention"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["rows"][0]["action"], "delete", "{res}");
    assert_eq!(res["planDigest"], "aa");
    let (st, res) = call(
        Method::GET,
        format!("/api/backups/workspace/destinations/{id}/space"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["space"]["freeBytes"], 5);
    assert!(agent_log(&fix).contains(&format!(
        "GET /host/backups/destinations/{id}/retention HTTP/1.1"
    )));

    // A stale workspace revision or a malformed plan digest never reaches the agent.
    let digest = "a".repeat(64);
    let (st, _) = call(
        Method::POST,
        format!("/api/backups/workspace/destinations/{id}/retention"),
        Some(json!({ "expectedRevision": "stale", "expectedPlanDigest": digest })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let revision = call(Method::GET, lifecycle.clone(), None).await.1["revision"].clone();
    let (st, _) = call(
        Method::POST,
        format!("/api/backups/workspace/destinations/{id}/retention"),
        Some(json!({ "expectedRevision": revision, "expectedPlanDigest": "x" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(!agent_log(&fix).contains("POST /host/backups/destinations/"));
    let (st, res) = call(
        Method::POST,
        format!("/api/backups/workspace/destinations/{id}/retention"),
        Some(json!({ "expectedRevision": revision, "expectedPlanDigest": digest })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["outcome"], "verified");
    assert!(agent_log(&fix).contains(&format!(
        "POST /host/backups/destinations/{id}/retention HTTP/1.1 {{\"expectedPlanDigest\":\"{digest}\"}}"
    )));

    let (_, cookie, _, _) =
        login_portal(&router, EntryPoint::Xwhm, "resellera", TEST_PASSWORD).await;
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::GET,
        &format!("/api/backups/workspace/destinations/{id}/retention"),
        &cookie.unwrap(),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn contact_sharing_reaches_the_host_as_the_signed_in_mailbox_with_its_grant() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_mailbox(&fix, "alice", "inbox@alice.example.test");
    seed_mailbox(&fix, "alice", "team@alice.example.test");
    let alice = fix.base_state.store.get_account("alice").unwrap().unwrap();
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xmail));
    let (st, cookie, csrf, _) = login_portal(
        &router,
        EntryPoint::Xmail,
        "inbox@alice.example.test",
        TEST_PASSWORD,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let grant = json!({ "principal": "team@alice.example.test", "permission": "read",
        "expectedRevision": "a".repeat(64) });
    for method in [Method::POST, Method::DELETE] {
        let (st, body) = authed_request(
            &router,
            EntryPoint::Xmail,
            method,
            "/api/webmail/contacts/c1/share",
            &cookie,
            Some(&csrf),
            Some(grant.clone()),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{body}");
    }
    let log = agent_log(&fix);
    let lines: Vec<&str> = log
        .lines()
        .filter(|l| {
            l.contains("/mail/op/webmail.contacts.share ")
                || l.contains("/mail/op/webmail.contacts.unshare ")
        })
        .collect();
    assert_eq!(lines.len(), 2, "{log}");
    for line in lines {
        let body: Value = serde_json::from_str(line.split_once(" HTTP/1.1 ").unwrap().1).unwrap();
        // The host op names the caller's own mailbox; a revoke carries its grant too.
        assert_eq!(body["mailbox"], "inbox@alice.example.test", "{line}");
        assert_eq!(body["accountId"], alice.id.as_str(), "{line}");
        assert_eq!(body["id"], "c1");
        assert_eq!(
            body["body"]["principal"], "team@alice.example.test",
            "{line}"
        );
        assert_eq!(body["body"]["expectedRevision"], "a".repeat(64), "{line}");
    }
    let calls = log.matches("/mail/op/webmail.contacts.").count();

    // An id escape, a query and a caller without a session are refused before the host.
    for path in [
        "/api/webmail/contacts/..%2Fx/share",
        "/api/webmail/contacts/c1/share?principal=x",
    ] {
        let (st, _) = authed_request(
            &router,
            EntryPoint::Xmail,
            Method::POST,
            path,
            &cookie,
            Some(&csrf),
            Some(grant.clone()),
        )
        .await;
        assert!(st.is_client_error(), "{path}: {st}");
    }
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xmail,
        Method::POST,
        "/api/webmail/contacts/c1/share",
        "",
        Some(&csrf),
        Some(grant),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(
        agent_log(&fix)
            .matches("/mail/op/webmail.contacts.")
            .count(),
        calls
    );
}

#[tokio::test]
async fn php_extension_switches_reach_the_agent_for_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let op = json!({
        "operation": "set-extension", "version": "8.3", "extension": "intl",
        "enabled": false, "expectedRevision": "a".repeat(64),
    });
    let (_, rcookie, rcsrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let before = agent_log(&fix);
    for path in [
        "/api/server/php/manage/preview",
        "/api/server/php/manage/apply",
    ] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            Method::POST,
            path,
            rcookie.as_deref().unwrap(),
            rcsrf.as_deref(),
            Some(op.clone()),
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st} {res}"
        );
    }
    assert_eq!(agent_log(&fix), before, "nothing reached the agent");

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    for path in [
        "/api/server/php/manage/preview",
        "/api/server/php/manage/apply",
    ] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            Method::POST,
            path,
            cookie.as_deref().unwrap(),
            csrf.as_deref(),
            Some(op.clone()),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{path}: {res}");
    }
    let log = agent_log(&fix);
    for path in ["/host/php/manage/preview", "/host/php/manage/apply"] {
        let line = log
            .lines()
            .find(|l| l.contains(&format!("POST {path} HTTP/1.1 ")))
            .unwrap_or_else(|| panic!("{path} not called: {log}"));
        let body: Value = serde_json::from_str(line.split_once(" HTTP/1.1 ").unwrap().1).unwrap();
        // The switch reaches the host job exactly as reviewed: one module, one version, one state.
        assert_eq!(body, op, "{line}");
    }
}

#[tokio::test]
async fn dependency_installs_reach_the_agent_for_the_owner_with_a_csrf_token_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let op = json!({ "op": "app.deps", "expectedRevision": "0".repeat(64), "name": "blog" });
    let user = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let cookie = cookie.unwrap();
    let before = agent_log(&fix);
    let (st, _) = authed_request(
        &user,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/runtime",
        &cookie,
        None,
        Some(op.clone()),
    )
    .await;
    assert!(st.is_client_error(), "no CSRF token: {st}");
    assert_eq!(agent_log(&fix), before, "nothing reached the agent");
    let (st, res) = authed_request(
        &user,
        EntryPoint::Xpanel,
        Method::POST,
        "/api/account/runtime",
        &cookie,
        Some(&csrf.unwrap()),
        Some(op.clone()),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::ACCEPTED,
        "an install runs in the background: {res}"
    );
    let log = agent_log(&fix);
    let line = log
        .lines()
        .find(|l| l.contains("POST /accounts/alice/runtime HTTP/1.1 "))
        .unwrap_or_else(|| panic!("{log}"));
    let body: Value = serde_json::from_str(line.split_once(" HTTP/1.1 ").unwrap().1).unwrap();
    assert_eq!(body, op, "the owner's own account, the reviewed operation");
}

#[tokio::test]
async fn mongodb_access_databases_and_version_switches_reach_the_host_for_root_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let root = whm_root(&fix).await;
    let base = "/api/server/databases/services";
    let secret = "Strong-Pass_2026!";
    let job =
        json!({ "job": { "id": "j1", "status": "queued", "kind": "database.service.change" } });
    for (path, body, host, reply) in [
        (
            "mongodb/auth",
            json!({ "enabled": true }),
            r#"POST /host/databases/services/mongodb/auth HTTP/1.1 {"enabled":true}"#,
            json!({ "saved": true, "enabled": true }),
        ),
        (
            "mongodb/database",
            json!({ "name": "shop", "user": "shop_owner", "password": secret, "server": "local" }),
            r#"POST /host/databases/services/mongodb/database HTTP/1.1 {"name":"shop","password":"Strong-Pass_2026!","server":"local","user":"shop_owner"}"#,
            json!({ "name": "shop", "user": "shop_owner" }),
        ),
        (
            "mongodb/database-delete",
            json!({ "names": ["shop"], "confirmation": "shop" }),
            r#"POST /host/databases/services/mongodb/database-delete HTTP/1.1 {"confirmation":"shop","names":["shop"]}"#,
            json!({ "removed": ["shop"] }),
        ),
        (
            "mongodb/user-password",
            json!({ "database": "shop", "user": "shop_owner", "password": secret }),
            r#"POST /host/databases/services/mongodb/user-password HTTP/1.1 {"database":"shop","password":"Strong-Pass_2026!","user":"shop_owner"}"#,
            json!({ "database": "shop", "user": "shop_owner", "saved": true }),
        ),
        (
            "redis/version",
            json!({ "version": "5:7.2.4-1" }),
            r#"POST /host/databases/services/redis/version HTTP/1.1 {"version":"5:7.2.4-1"}"#,
            job.clone(),
        ),
        (
            "postgresql/version",
            json!({ "major": 17, "confirmation": "17" }),
            r#"POST /host/databases/services/postgresql/version HTTP/1.1 {"confirmation":"17","major":17}"#,
            job.clone(),
        ),
        (
            "postgresql/data-directory",
            json!({ "target": "/srv/postgresql", "confirmation": "/srv/postgresql" }),
            r#"POST /host/databases/services/postgresql/data-directory HTTP/1.1 {"confirmation":"/srv/postgresql","target":"/srv/postgresql"}"#,
            job.clone(),
        ),
    ] {
        let (st, res) = root(Method::POST, format!("{base}/{path}"), Some(body)).await;
        assert_eq!(st, StatusCode::OK, "{path}: {res}");
        assert_eq!(res, reply, "{path}");
        assert!(
            agent_log(&fix).contains(host),
            "{path}: {}",
            agent_log(&fix)
        );
    }
    // The password travels to the agent only: no file the API keeps holds it.
    fn files(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                files(&path, out);
            } else {
                out.push(path);
            }
        }
    }
    let mut all = Vec::new();
    files(&fix._sandbox.root, &mut all);
    for path in all.iter().filter(|p| !p.ends_with("agent-drops.log")) {
        let text = std::fs::read(path).unwrap_or_default();
        assert!(
            !String::from_utf8_lossy(&text).contains(secret),
            "{} holds the password",
            path.display()
        );
    }
    owner_mailx_refused_for_reseller(
        &fix,
        &[
            (Method::POST, "/api/server/databases/services/mongodb/auth"),
            (
                Method::POST,
                "/api/server/databases/services/mongodb/database",
            ),
            (
                Method::POST,
                "/api/server/databases/services/mongodb/user-password",
            ),
            (Method::POST, "/api/server/databases/services/redis/version"),
            (
                Method::POST,
                "/api/server/databases/services/postgresql/data-directory",
            ),
        ],
    )
    .await;
}

#[tokio::test]
async fn website_backups_forward_the_chosen_site_and_stream_downloads_for_the_owner_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let site = "55555555-5555-4555-8555-555555555555";
    let s = owner_mailx_session(&fix).await;
    let (st, view) = owner_mailx(
        &s,
        Method::GET,
        &format!("/api/account/website-backups?domainId={site}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert!(
        agent_log(&fix).contains(&format!(
            "GET /accounts/alice/website-backups?domainId={site} HTTP/1.1"
        )),
        "the page's site choice reaches the agent: {}",
        agent_log(&fix)
    );
    let before = agent_log(&fix);
    for path in [
        "/api/account/website-backups?domainId=../x",
        "/api/account/website-backups?path=/etc",
        "/api/account/website-backups/download?domainId=55555555-5555-4555-8555-555555555555&id=../../x",
        "/api/account/website-backups/download?domainId=55555555-5555-4555-8555-555555555555",
    ] {
        let (st, res) = owner_mailx(&s, Method::GET, path, None).await;
        assert!(st.is_client_error(), "{path}: {st} {res}");
    }
    assert_eq!(agent_log(&fix), before, "no bad selector reaches the host");
    let op = json!({ "op": "create", "domainId": site, "databases": [], "notify": null });
    let (st, res) = owner_mailx(
        &s,
        Method::POST,
        "/api/account/website-backups",
        Some(op.clone()),
    )
    .await;
    assert!(st.is_success(), "{st} {res}");
    let log = agent_log(&fix);
    let line = log
        .lines()
        .find(|l| l.contains("POST /accounts/alice/website-backups HTTP/1.1 "))
        .unwrap_or_else(|| panic!("{log}"));
    let body: Value = serde_json::from_str(line.split_once(" HTTP/1.1 ").unwrap().1).unwrap();
    assert_eq!(body, op);
    let (st, _) = authed_request(
        &s.0,
        EntryPoint::Xpanel,
        Method::GET,
        &format!(
            "/api/account/website-backups/download?domainId={site}&id=20261216T020000Z-0123abcd"
        ),
        &s.1,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(agent_log(&fix).contains(&format!(
        "GET /accounts/alice/website-backups/{site}/20261216T020000Z-0123abcd/download HTTP/1.1"
    )));
    owner_mailx_refused_for_reseller(
        &fix,
        &[
            (Method::GET, "/api/account/website-backups"),
            (Method::POST, "/api/account/website-backups"),
            (
                Method::GET,
                "/api/account/website-backups/download?domainId=55555555-5555-4555-8555-555555555555&id=20261216T020000Z-0123abcd",
            ),
        ],
    )
    .await;
}

#[tokio::test]
async fn private_cache_operations_reach_the_agent_exactly_as_sent_by_the_owner() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let s = owner_mailx_session(&fix).await;
    for op in [
        json!({ "op": "cache.save", "expectedRevision": "0".repeat(64), "service": "redis", "enabled": true, "memoryMb": 64 }),
        json!({ "op": "cache.flush", "expectedRevision": "0".repeat(64), "service": "memcached" }),
    ] {
        let (st, res) =
            owner_mailx(&s, Method::POST, "/api/account/runtime", Some(op.clone())).await;
        assert_eq!(st, StatusCode::OK, "{res}");
        let log = agent_log(&fix);
        let sent = log
            .lines()
            .filter(|l| l.contains("POST /accounts/alice/runtime HTTP/1.1 "))
            .map(|l| serde_json::from_str::<Value>(l.split_once(" HTTP/1.1 ").unwrap().1).unwrap())
            .any(|b| b == op);
        assert!(sent, "{op}: {log}");
    }
    owner_mailx_refused_for_reseller(&fix, &[(Method::POST, "/api/account/runtime")]).await;
}

#[tokio::test]
async fn archived_zones_are_restored_as_saved_records_and_applied() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let alice_id = test_store(&fix).get_account("alice").unwrap().unwrap().id;
    seed_zone(
        &fix,
        "alice.example.test",
        Some(&alice_id),
        json!([
            { "id": "11111111-1111-4111-8111-111111111111", "zone": "alice.example.test", "name": "www", "type": "A", "ttl": 300, "content": "203.0.113.10" }
        ]),
    );
    let (router, cookie, csrf) = root_session(&fix).await;
    let parts = |zones: Value, databases: Value| {
        json!({
            "file": "xpanel-backup-alice-20261216T020000Z.tar.gz",
            "expectedArchiveSha256": "a".repeat(64),
            "databases": databases,
            "zones": zones,
        })
    };
    // A zone the account does not hold now is refused before the archive is read.
    let before = agent_log(&fix);
    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/backups/components/alice/parts",
        &cookie,
        Some(&csrf),
        Some(parts(json!(["foreign.example.test"]), json!([]))),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{res}");
    assert_eq!(agent_log(&fix), before);

    let (st, res) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/backups/components/alice/parts",
        &cookie,
        Some(&csrf),
        Some(parts(json!(["alice.example.test"]), json!(["alice_wp"]))),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let res = data(res);
    assert_eq!(
        res["restored"],
        json!({ "databases": ["alice_wp"], "zones": ["alice.example.test"] })
    );
    let zone = saved_json(
        &fix,
        &paths::zone(Scope::Account("alice"), "alice.example.test"),
    );
    // Exactly the archived saved records: nothing rendered (SOA, DKIM, CalDAV) is added.
    assert_eq!(
        zone["records"],
        json!([{ "id": "22222222-2222-4222-8222-222222222222", "zone": "alice.example.test", "name": "www", "type": "A", "ttl": 300, "content": "203.0.113.99", "priority": null }]),
        "{zone}"
    );
    assert_eq!(
        zone["accountId"],
        json!(alice_id),
        "the zone keeps its owner"
    );
    let log = agent_log(&fix);
    let zones_at = log
        .find("POST /accounts/alice/backups/components/zones HTTP/1.1")
        .unwrap_or_else(|| panic!("{log}"));
    assert!(
        log[zones_at..].contains("POST /state/apply"),
        "the saved zone is applied: {log}"
    );
    let parts_line = log
        .lines()
        .find(|l| l.contains("POST /accounts/alice/backups/components/parts HTTP/1.1 "))
        .unwrap();
    let body: Value = serde_json::from_str(parts_line.split_once(" HTTP/1.1 ").unwrap().1).unwrap();
    assert_eq!(
        body["zones"],
        json!([]),
        "the agent loads only the databases"
    );
    assert_eq!(body["databases"], json!(["alice_wp"]));

    // A reseller that does not own alice reaches nothing.
    let before = agent_log(&fix);
    let (_, rc, rcsrf, _) =
        login_portal(&router, EntryPoint::Xwhm, "resellera", TEST_PASSWORD).await;
    let (st, _) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/backups/components/alice/parts",
        &rc.unwrap(),
        rcsrf.as_deref(),
        Some(parts(json!(["alice.example.test"]), json!([]))),
    )
    .await;
    assert!(
        matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{st}"
    );
    assert_eq!(agent_log(&fix), before);
}

#[tokio::test]
async fn web_statistics_policy_locks_choices_and_runs_reach_the_saved_file_and_the_agent() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let store = test_store(&fix);
    let alice = store.get_account("alice").unwrap().unwrap().id;
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));

    // A reseller reaches neither root's policy nor a run.
    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (reseller_cookie, reseller_csrf) = (rc.unwrap(), rx.unwrap());
    for (method, path) in [
        (Method::PUT, "/api/server/web-stats"),
        (Method::POST, "/api/server/web-stats/process"),
    ] {
        let (st, res) = authed_request(
            &whm,
            EntryPoint::Xwhm,
            method,
            path,
            &reseller_cookie,
            Some(&reseller_csrf),
            Some(json!({ "username": "alice" })),
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st} {res}"
        );
    }
    assert_eq!(agent_log(&fix), "");

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let root = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (whm.clone(), cookie.clone(), csrf.clone());
        async move {
            let (st, b) = authed_request(
                &router,
                EntryPoint::Xwhm,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await;
            (st, data(b))
        }
    };
    let (st, view) = root(Method::GET, "/api/server/web-stats", None).await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["policy"]["intervalHours"], 24.0);
    assert_eq!(view["policy"]["engines"]["awstats"]["available"], true);
    assert_eq!(view["host"]["engines"]["awstats"], true, "{view}");
    assert_eq!(view["actions"]["save"], true);
    assert!(agent_log(&fix).contains("GET /host/web-stats/status "));

    let mut policy = view["policy"].clone();
    policy["intervalHours"] = json!(0.3);
    let (st, res) = root(
        Method::PUT,
        "/api/server/web-stats",
        Some(json!({ "revision": view["revision"], "policy": policy })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    assert!(res.to_string().contains("intervalHours"), "{res}");
    policy["intervalHours"] = json!(6);
    policy["engines"]["awstats"]["available"] = json!(false);
    policy["blackoutHours"] = json!([2, 3]);
    let (st, res) = root(
        Method::PUT,
        "/api/server/web-stats",
        Some(json!({ "revision": "0".repeat(64), "policy": policy })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "a stale revision changes nothing: {res}"
    );
    let (st, saved) = root(
        Method::PUT,
        "/api/server/web-stats",
        Some(json!({ "revision": view["revision"], "policy": policy })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    let file = saved_json(&fix, "server/web-stats.json");
    assert_eq!(file["policy"]["intervalHours"], 6.0);
    assert_eq!(file["policy"]["blackoutHours"], json!([2, 3]));
    assert_eq!(file["policy"]["engines"]["awstats"]["available"], false);

    let (st, res) = root(
        Method::POST,
        "/api/server/web-stats/process",
        Some(json!({ "username": "alice" })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{res}");
    assert_eq!(res["state"], "started");
    assert!(
        agent_log(&fix).contains(r#"POST /host/web-stats/process HTTP/1.1 {"username":"alice"}"#),
        "{}",
        agent_log(&fix)
    );

    // The reseller's locks join the same file under its own id.
    let (st, locks) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/resellers/web-stats",
        &reseller_cookie,
        Some(&reseller_csrf),
        None,
    )
    .await;
    let locks = data(locks);
    assert_eq!(st, StatusCode::OK, "{locks}");
    assert_eq!(locks["available"], json!(["analog", "webalizer"]));
    let (st, res) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::PUT,
        "/api/resellers/web-stats",
        &reseller_cookie,
        Some(&reseller_csrf),
        Some(json!({ "revision": locks["revision"], "locks": { "webalizer": false } })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let file = saved_json(&fix, "server/web-stats.json");
    let locked: Vec<_> = file["resellerLocks"]
        .as_object()
        .unwrap()
        .values()
        .collect();
    assert_eq!(locked, [&json!({ "webalizer": false })]);
    assert_eq!(
        file["policy"]["intervalHours"], 6.0,
        "root's policy is kept"
    );

    // The owner reads the agent's view and saves a choice for an engine it may switch.
    let panel = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, uc, ux, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (user_cookie, user_csrf) = (uc.unwrap(), ux.unwrap());
    let owner = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (panel.clone(), user_cookie.clone(), user_csrf.clone());
        async move {
            let (st, b) = authed_request(
                &router,
                EntryPoint::Xpanel,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await;
            (st, data(b))
        }
    };
    let (st, res) = owner(
        Method::GET,
        "/api/account/web-stats?site=alice.example.test&scheme=https",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["context"]["username"], "alice");
    assert!(
        agent_log(&fix)
            .contains("GET /accounts/alice/web-stats?site=alice.example.test&scheme=https "),
        "{}",
        agent_log(&fix)
    );
    let revision = saved["revision"].as_str().unwrap().to_owned();
    let (st, res) = owner(
        Method::PUT,
        "/api/account/web-stats",
        Some(json!({ "revision": revision, "sites": { "alice.example.test": ["webalizer"] } })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "the reseller's save moved the revision: {res}"
    );
    let (_, current) = root(Method::GET, "/api/server/web-stats", None).await;
    let revision = current["revision"].clone();
    let (st, res) = owner(
        Method::PUT,
        "/api/account/web-stats",
        Some(json!({ "revision": revision, "sites": { "alice.example.test": ["awstats", "webalizer"] } })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "root withholds AWStats: {res}");
    assert!(res.to_string().contains("web_stats_choice_locked"), "{res}");
    let (st, res) = owner(
        Method::PUT,
        "/api/account/web-stats",
        Some(json!({ "revision": revision, "sites": { "foreign.example.test": [] } })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{res}");
    let (st, res) = owner(
        Method::PUT,
        "/api/account/web-stats",
        Some(json!({ "revision": revision, "sites": { "alice.example.test": ["webalizer"] } })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(
        saved_json(&fix, "server/web-stats.json")["choices"][&alice]["alice.example.test"],
        json!(["webalizer"])
    );

    // A generated Webalizer page is served sandboxed: no script runs from visitors' text.
    let (st, headers, _) = raw_get(
        &panel,
        EntryPoint::Xpanel,
        "/api/account/web-stats/webalizer/https/alice.example.test/index.html",
        &user_cookie,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        headers[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .starts_with("sandbox allow-same-origin; default-src 'none'")
    );
    assert!(
        agent_log(&fix).contains(
            "GET /accounts/alice/web-stats/webalizer/https/alice.example.test/index.html "
        )
    );
}

#[tokio::test]
async fn web_app_stage_and_deploy_reach_the_agent_for_the_owner_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let stage = json!({ "op": "webapp.stage", "expectedRevision": "0".repeat(64), "app": {
        "name": "shop", "source": { "kind": "git", "url": "https://git.example.test/shop.git", "branch": null },
        "subfolder": null, "domainId": Uuid::new_v4().to_string(), "path": "/" } });
    let (st, _) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/account/runtime",
        &rc.unwrap(),
        rx.as_deref(),
        Some(stage.clone()),
    )
    .await;
    assert!(
        st.is_client_error(),
        "a reseller has no account workspace: {st}"
    );
    assert_eq!(agent_log(&fix), "");

    let user = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let deploy =
        json!({ "op": "webapp.redeploy", "expectedRevision": "0".repeat(64), "name": "shop" });
    let mode = json!({ "op": "webapp.mode", "expectedRevision": "0".repeat(64), "name": "shop", "mode": "development" });
    for (op, want) in [
        (&stage, StatusCode::ACCEPTED),
        (&deploy, StatusCode::ACCEPTED),
        (&mode, StatusCode::OK),
    ] {
        let (st, res) = authed_request(
            &user,
            EntryPoint::Xpanel,
            Method::POST,
            "/api/account/runtime",
            &cookie,
            Some(&csrf),
            Some(op.clone()),
        )
        .await;
        assert_eq!(st, want, "{op}: {res}");
    }
    let log = agent_log(&fix);
    let sent: Vec<Value> = log
        .lines()
        .filter_map(|l| l.split_once("POST /accounts/alice/runtime HTTP/1.1 "))
        .map(|(_, body)| serde_json::from_str(body).unwrap())
        .collect();
    assert_eq!(
        sent,
        [stage, deploy, mode],
        "the owner's own account, each operation unchanged"
    );
}

#[tokio::test]
async fn site_applications_install_with_a_database_remove_and_root_jobs_reach_the_agent() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let store = test_store(&fix);
    let alice = fix
        .base_state
        .store
        .get_account("alice")
        .expect("read alice")
        .expect("alice exists");
    std::fs::write(fix._sandbox.root.join("application-account"), &alice.id).unwrap();
    store
        .server_settings()
        .write_json(
            "site-software.json",
            &json!({ "version": 1, "offered": ["broken", "demo"], "updatedAt": "2026-12-16T00:00:00.000Z" }),
        )
        .unwrap();
    let dbs = || {
        store
            .list_databases(Some(&alice.id))
            .unwrap()
            .into_iter()
            .map(|d| (d.name, d.trashed_at.is_some()))
            .collect::<Vec<_>>()
    };
    let users = || {
        store
            .list_database_users(Some(&alice.id))
            .unwrap()
            .into_iter()
            .map(|u| u.name)
            .collect::<Vec<_>>()
    };

    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, path: String, body: Option<Value>| {
        let (router, cookie, csrf) = (router.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &router,
                EntryPoint::Xpanel,
                method,
                &path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };

    // The selection reaches the agent; only offered applications reach the owner.
    let (st, view) = call(
        Method::GET,
        "/api/account/applications?domainId=dom-1&path=blog".into(),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(
        view["catalog"]["applications"],
        json!([{ "id": "demo", "name": "Demo", "versions": ["1.0.0"] }])
    );
    assert!(agent_log(&fix).contains("GET /accounts/alice/applications?domainId=dom-1&path=blog "));
    let (st, res) = call(
        Method::GET,
        "/api/account/applications?other=1".into(),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");

    let install = |app: &str| {
        json!({ "domainId": "dom-1", "path": "blog", "action": "install", "appId": app, "version": "1.0.0",
            "expectedRevision": "c".repeat(64), "expectedCatalogRevision": "d".repeat(64) })
    };
    // Credentials are the panel's to add, and an application root does not offer is refused.
    let mut forged = install("demo");
    forged["database"] =
        json!({ "name": "alice_x", "user": "alice_x", "password": "p", "host": "localhost" });
    let (st, res) = call(
        Method::POST,
        "/api/account/applications/jobs".into(),
        Some(forged),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    let (st, res) = call(
        Method::POST,
        "/api/account/applications/jobs".into(),
        Some(install("other")),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{res}");
    assert_eq!(res["details"]["reason"], "application_not_offered");
    assert!(!agent_log(&fix).contains("POST /accounts/alice/applications/jobs"));

    // The agent names the database; the API creates it with its own user, then the install runs
    // with a generated password that only the agent request carries.
    let (st, res) = call(
        Method::POST,
        "/api/account/applications/jobs".into(),
        Some(install("demo")),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["job"]["status"], "succeeded");
    assert_eq!(dbs(), vec![("alice_appdeadbeef".to_owned(), false)]);
    assert_eq!(users(), vec!["alice_appdeadbeef".to_owned()]);
    let log = agent_log(&fix);
    let jobs: Vec<&str> = log
        .lines()
        .filter(|l| l.starts_with("POST /accounts/alice/applications/jobs"))
        .collect();
    assert_eq!(jobs.len(), 2, "{log}");
    assert!(!jobs[0].contains("\"database\""));
    let sent: Value = serde_json::from_str(jobs[1].split_once(" HTTP/1.1 ").unwrap().1).unwrap();
    let password = sent["database"]["password"].as_str().unwrap();
    assert!(password.len() >= 32 && sent["database"]["host"] == "localhost");
    assert!(!res.to_string().contains(password));
    fn holds(dir: &std::path::Path, needle: &str) -> bool {
        std::fs::read_dir(dir).unwrap().flatten().any(|e| {
            let p = e.path();
            if p.is_dir() {
                holds(&p, needle)
            } else {
                p.file_name().is_some_and(|n| n != "agent-drops.log")
                    && std::fs::read(&p).is_ok_and(|b| String::from_utf8_lossy(&b).contains(needle))
            }
        })
    }
    assert!(
        !holds(&fix._sandbox.root, password),
        "the password is saved nowhere"
    );
    assert!(
        log.contains("POST /state/apply"),
        "the database is applied to the host"
    );

    // A removal moves the database it retired to the trash and deletes its user.
    let remove = json!({ "domainId": "dom-1", "path": "blog", "action": "remove", "appId": "demo",
        "expectedRevision": "c".repeat(64), "expectedCatalogRevision": "d".repeat(64) });
    let (st, res) = call(
        Method::POST,
        "/api/account/applications/jobs".into(),
        Some(remove),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["job"]["detail"]["databaseRetired"], true);
    assert!(res.get("retired").is_none());
    assert_eq!(dbs(), vec![("alice_appdeadbeef".to_owned(), true)]);
    assert!(users().is_empty());

    // An install that did not happen purges the database created for it.
    store
        .delete_database(
            &store.list_databases(Some(&alice.id)).unwrap()[0].id,
            &Default::default(),
        )
        .unwrap();
    let (st, res) = call(
        Method::POST,
        "/api/account/applications/jobs".into(),
        Some(install("broken")),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{res}");
    assert_eq!(res["details"]["reason"], "application_readback_unverified");
    assert!(
        dbs().is_empty() && users().is_empty(),
        "{:?} {:?}",
        dbs(),
        users()
    );

    // Recovery purges the database of an install it rolled back.
    let (st, res) = call(
        Method::POST,
        "/api/account/applications/recover".into(),
        Some(json!({ "domainId": "dom-1", "path": "blog" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["results"][0]["state"], "restored");
    assert!(res.get("discard").is_none());

    // Root: the WHM list, and an update bound to the reviewed row and the target read now.
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let (_, rcookie, rcsrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (rcookie, rcsrf) = (rcookie.unwrap(), rcsrf.unwrap());
    let (st, _) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::GET,
        "/api/server/site-software/instances",
        &rcookie,
        None,
        None,
    )
    .await;
    assert!(
        matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{st}"
    );
    let (st, _) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/server/software/one-click/deploy",
        &rcookie,
        Some(&rcsrf),
        Some(install("demo")),
    )
    .await;
    assert!(
        matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{st}"
    );
    assert!(!agent_log(&fix).contains("/host/site-software/"));

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let root = |method: Method, path: &'static str, body: Option<Value>| {
        let (whm, cookie, csrf) = (whm.clone(), cookie.clone(), csrf.clone());
        async move {
            authed_request(
                &whm,
                EntryPoint::Xwhm,
                method,
                path,
                &cookie,
                Some(&csrf),
                body,
            )
            .await
        }
    };
    let (st, list) = root(Method::GET, "/api/server/site-software/instances", None).await;
    assert_eq!(st, StatusCode::OK, "{list}");
    assert_eq!(list["instances"][0]["appId"], "demo");
    let update = |record: String| {
        json!({ "username": "alice", "domainId": "dom-1", "path": "", "action": "update",
            "expectedRecord": record, "version": "1.1.0" })
    };
    let (st, res) = root(
        Method::POST,
        "/api/server/site-software/instances/jobs",
        Some(update("f".repeat(64))),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    assert!(!agent_log(&fix).contains("POST /host/site-software/jobs"));
    let (st, res) = root(
        Method::POST,
        "/api/server/site-software/instances/jobs",
        Some(update("e".repeat(64))),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["job"]["kind"], "application.update");
    let log = agent_log(&fix);
    assert!(
        log.contains("GET /host/site-software/target?domainId=dom-1&path= "),
        "{log}"
    );
    let job = log
        .lines()
        .find(|l| l.starts_with("POST /host/site-software/jobs"))
        .unwrap();
    let sent: Value = serde_json::from_str(job.split_once(" HTTP/1.1 ").unwrap().1).unwrap();
    assert_eq!(
        sent,
        json!({ "domainId": "dom-1", "path": "", "action": "update", "appId": "demo", "version": "1.1.0",
            "expectedRevision": "c".repeat(64), "expectedCatalogRevision": "d".repeat(64) })
    );

    // One-click: root installs into any site, with the same database preparation.
    let mut deploy = install("demo");
    deploy.as_object_mut().unwrap().remove("action");
    let (st, res) = root(
        Method::POST,
        "/api/server/software/one-click/deploy",
        Some(deploy),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["job"]["kind"], "application.install");
    assert_eq!(dbs(), vec![("alice_appdeadbeef".to_owned(), false)]);
}

#[tokio::test]
async fn container_changes_reach_the_agent_for_root_only_and_unchanged() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let rev = "e".repeat(64);
    let cases = [
        (
            "/api/server/software/containers/op",
            json!({ "account": "alice", "expectedRevision": rev, "action": { "op": "stack.save", "name": "shop",
                "yaml": "services:\n  web:\n    image: docker.io/library/nginx:1.27\n", "env": null, "notes": "", "template": null } }),
        ),
        (
            "/api/server/software/containers/policy",
            json!({ "expectedRevision": rev, "policy": { "registries": [{ "host": "ghcr.io", "namespace": null, "mirror": null }],
                "templates": [], "feedUrl": null, "publicPorts": false } }),
        ),
        (
            "/api/server/software/containers/catalog",
            json!({ "envelope": null, "url": "https://feed.example.test/apps.json" }),
        ),
        (
            "/api/server/software/containers/action",
            json!({ "engine": "podman", "containerId": "f".repeat(64), "action": "restart", "expectedRevision": rev }),
        ),
    ];
    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for (path, body) in &cases {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            Method::POST,
            path,
            &cookie,
            Some(&csrf),
            Some(body.clone()),
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "reseller {path}: {st} {res}"
        );
    }
    assert!(
        !agent_log(&fix).contains("/host/software/containers"),
        "no reseller change reached the agent"
    );

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for (path, body) in &cases {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            Method::POST,
            path,
            &cookie,
            Some(&csrf),
            Some(body.clone()),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "root {path}: {res}");
        let agent = path.replace("/api/server/software/", "/host/software/");
        let log = agent_log(&fix);
        let sent = log
            .lines()
            .find_map(|l| l.strip_prefix(&format!("POST {agent} HTTP/1.1 ")))
            .unwrap_or_else(|| panic!("{path} never reached the agent: {log}"));
        assert_eq!(
            serde_json::from_str::<Value>(sent).unwrap(),
            *body,
            "{path} forwarded unchanged"
        );
    }
}

#[tokio::test]
async fn theme_packages_install_load_for_the_chooser_and_leave_the_built_in_theme_unchanged() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let (router, cookie, csrf) = root_session(&fix).await;
    let send = |method: Method, path: &'static str, body: Option<Value>| {
        let (router, cookie, csrf) = (&router, &cookie, &csrf);
        async move {
            authed_request(
                router,
                EntryPoint::Xwhm,
                method,
                path,
                cookie,
                Some(csrf),
                body,
            )
            .await
        }
    };
    let css = |path: String, cookie: String| {
        let router = router.clone();
        async move {
            let origin = origin_for(EntryPoint::Xwhm);
            let req = Request::builder()
                .method(Method::GET)
                .uri(path)
                .header(header::HOST, origin.strip_prefix("https://").unwrap())
                .header(header::ORIGIN, origin)
                .header(header::COOKIE, cookie)
                .header("x-xpanel-ingress-secret", INGRESS_SECRET)
                .header("x-forwarded-proto", "https")
                .body(Body::empty())
                .unwrap();
            let resp = router.oneshot(req).await.unwrap();
            let (status, ctype) = (
                resp.status(),
                resp.headers().get(header::CONTENT_TYPE).cloned(),
            );
            let bytes = to_bytes(resp.into_body(), 256 * 1024).await.unwrap();
            (status, ctype, String::from_utf8(bytes.to_vec()).unwrap())
        }
    };
    let pkg = json!({ "format": "xpanel-theme-package-v1", "id": "acme", "name": "Acme",
        "version": "1.0.0", "base": "standard",
        "tokens": { "light": { "--accent": "#0f766e", "--bg": "#f6f7f7", "--surface": "#ffffff", "--text": "#111827" },
            "dark": { "--accent": "#5eead4", "--bg": "#0b1414", "--surface": "#132020", "--text": "#e5f2f0" } } });

    // The built-in themes alone: no stylesheet, so the interface loads nothing and is unchanged.
    let (st, prefs) = send(Method::GET, "/api/auth/ui-preferences", None).await;
    assert_eq!(st, StatusCode::OK, "{prefs}");
    let prefs = data(prefs);
    assert_eq!(
        (&prefs["uiTheme"], &prefs["stylesheet"], &prefs["choices"]),
        (
            &json!("tools-grid"),
            &Value::Null,
            &json!([{ "id": "tools-grid" }, { "id": "standard" }])
        )
    );
    let (st, _, _) = css(
        "/api/auth/ui-themes/standard/tokens.css".to_owned(),
        cookie.clone(),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Refusals change nothing: a script key, a wrong media type, an oversized body.
    let mut script = pkg.clone();
    script["script"] = json!("alert(1)");
    let (st, res) = send(Method::POST, "/api/server/themes", Some(script)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    assert_eq!(res["details"]["reason"], "package_format", "{res}");
    let (st, _) = raw_request(
        &router,
        Method::POST,
        "/api/server/themes",
        &cookie,
        &csrf,
        "application/zip",
        pkg.to_string().into_bytes(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let mut big = pkg.clone();
    big["name"] = json!("x".repeat(70 * 1024));
    let (st, res) = raw_request(
        &router,
        Method::POST,
        "/api/server/themes",
        &cookie,
        &csrf,
        "application/json",
        big.to_string().into_bytes(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    assert_eq!(res["details"]["reason"], "package_size", "{res}");
    assert_eq!(
        saved_json(&fix, "server/panel/themes/acme.json"),
        Value::Null
    );

    let (st, res) = send(Method::POST, "/api/server/themes", Some(pkg.clone())).await;
    assert_eq!(st, StatusCode::CREATED, "{res}");
    let res = data(res);
    assert_eq!(res["themes"][2]["id"], "acme");
    assert_eq!(res["themes"][2]["state"], "installed");
    assert_eq!(res["themes"][2]["installedBy"], "root");
    let saved = saved_json(&fix, "server/panel/themes/acme.json");
    assert_eq!(saved["version"], 1);
    assert_eq!(saved["package"], pkg);
    assert_eq!(saved["sha256"], res["themes"][2]["sha256"]);
    let (st, res) = send(Method::POST, "/api/server/themes", Some(pkg.clone())).await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    assert_eq!(res["details"]["reason"], "theme_exists");
    let (st, res) = send(Method::GET, "/api/server/themes/acme/package", None).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(data(res), pkg);
    let (st, res) = send(
        Method::POST,
        "/api/server/themes/acme/clone",
        Some(json!({ "id": "acme-blue", "name": "Acme blue" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{res}");
    assert_eq!(
        saved_json(&fix, "server/panel/themes/acme-blue.json")["package"]["tokens"],
        pkg["tokens"]
    );

    // A user chooses the package; the interface gets its scoped stylesheet.
    let user = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, ucookie, ucsrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (ucookie, ucsrf) = (ucookie.unwrap(), ucsrf.unwrap());
    let (_, view) = authed_request(
        &user,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/auth/ui-preferences",
        &ucookie,
        None,
        None,
    )
    .await;
    let view = data(view);
    assert_eq!(view["choices"][2], json!({ "id": "acme", "label": "Acme" }));
    let (st, chosen) = authed_request(
        &user,
        EntryPoint::Xpanel,
        Method::PUT,
        "/api/auth/ui-preferences",
        &ucookie,
        Some(&ucsrf),
        Some(json!({ "uiTheme": "acme", "expectedRevision": view["revision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{chosen}");
    let chosen = data(chosen);
    assert_eq!(
        (&chosen["state"], &chosen["uiTheme"]),
        (&json!("saved"), &json!("acme"))
    );
    let href = chosen["stylesheet"].as_str().unwrap().to_owned();
    assert!(
        href.starts_with("/api/auth/ui-themes/acme/tokens.css?v="),
        "{href}"
    );
    let origin = origin_for(EntryPoint::Xpanel);
    let req = Request::builder()
        .method(Method::GET)
        .uri(&href)
        .header(header::HOST, origin.strip_prefix("https://").unwrap())
        .header(header::ORIGIN, origin)
        .header(header::COOKIE, &ucookie)
        .header("x-xpanel-ingress-secret", INGRESS_SECRET)
        .header("x-forwarded-proto", "https")
        .body(Body::empty())
        .unwrap();
    let resp = user.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()[header::CONTENT_TYPE],
        "text/css; charset=utf-8"
    );
    let body = String::from_utf8(
        to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert_eq!(
        body,
        ":root[data-theme=\"light\"][data-ui-theme=\"acme\"]{--accent:#0f766e;--bg:#f6f7f7;--surface:#ffffff;--text:#111827}\n\
         :root[data-theme=\"dark\"][data-ui-theme=\"acme\"]{--accent:#5eead4;--bg:#0b1414;--surface:#132020;--text:#e5f2f0}\n"
    );
    let (st, _, _) = css(
        "/api/auth/ui-themes/nope/tokens.css".to_owned(),
        cookie.clone(),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _, _) = css(
        "/api/auth/ui-themes/acme/tokens.css".to_owned(),
        String::new(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // A reseller can neither list nor install, nor a user reach the WHM route.
    let (_, rcookie, rcsrf, _) =
        login_portal(&router, EntryPoint::Xwhm, "resellera", TEST_PASSWORD).await;
    let (rcookie, rcsrf) = (rcookie.unwrap(), rcsrf.unwrap());
    for (method, path, body) in [
        (Method::GET, "/api/server/themes", None),
        (
            Method::POST,
            "/api/server/themes",
            Some(json!({ "id": "x" })),
        ),
        (Method::DELETE, "/api/server/themes/acme", None),
    ] {
        let (st, res) = authed_request(
            &router,
            EntryPoint::Xwhm,
            method,
            path,
            &rcookie,
            Some(&rcsrf),
            body,
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{path} {res}");
    }
    assert!(saved_json(&fix, "server/panel/themes/acme.json").is_object());

    // Built-in themes stay protected; deleting a package drops the user back to the built-in one.
    let (st, res) = send(Method::DELETE, "/api/server/themes/standard", None).await;
    assert_eq!(
        (st, &res["details"]["reason"]),
        (StatusCode::FORBIDDEN, &json!("built_in_theme"))
    );
    let (st, res) = send(Method::GET, "/api/server/themes/standard/package", None).await;
    assert_eq!(
        (st, &res["details"]["reason"]),
        (StatusCode::NOT_FOUND, &json!("built_in_theme"))
    );
    let (st, res) = send(Method::DELETE, "/api/server/themes/acme", None).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(
        saved_json(&fix, "server/panel/themes/acme.json"),
        Value::Null
    );
    let (_, view) = authed_request(
        &user,
        EntryPoint::Xpanel,
        Method::GET,
        "/api/auth/ui-preferences",
        &ucookie,
        None,
        None,
    )
    .await;
    let view = data(view);
    assert_eq!(
        (&view["state"], &view["uiTheme"], &view["stylesheet"]),
        (&json!("invalid"), &json!("tools-grid"), &Value::Null)
    );
    assert!(!agent_log(&fix).contains("themes"));
}

/// The certificate pins in the node tests: this server's own, the linked node's, and the one the
/// node presents once its certificate is renewed (the `node-cert-renewed` marker).
const NODE_SELF_PIN: &str = "c";
const NODE_PEER_PIN: &str = "b";
const NODE_RENEWED_PIN: &str = "d";
/// The credential the linked node hands back when it joins.
const NODE_PEER_TOKEN: &str = "xp_BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";

/// A linked node's identity: its id repeats the first letter of its hostname, or `f` when that
/// letter is not a hex digit.
fn node_peer_identity(host: &str) -> Value {
    let letter = host
        .chars()
        .next()
        .filter(char::is_ascii_hexdigit)
        .unwrap_or('f')
        .to_string();
    json!({
        "id": format!("node_{}", letter.repeat(16)), "hostname": host, "port": 2087,
        "fingerprint": NODE_PEER_PIN.repeat(64), "version": env!("CARGO_PKG_VERSION"),
    })
}

/// What the agent's pinned call to a linked node reports: nothing is answered on another pin,
/// and `down.example.test` cannot be told to unlink.
fn node_peer_reply(sent: &Value, renewed: bool) -> Value {
    let url = sent["url"].as_str().unwrap_or_default();
    let host = url
        .trim_start_matches("https://")
        .split(':')
        .next()
        .unwrap_or_default();
    let presented = if renewed {
        NODE_RENEWED_PIN
    } else {
        NODE_PEER_PIN
    }
    .repeat(64);
    let pinned = sent["tlsFingerprint"]
        .as_str()
        .unwrap_or_default()
        .replace(':', "")
        .to_lowercase();
    if pinned != presented {
        return json!({ "outcome": "fingerprint_mismatch" });
    }
    let path = sent["path"].as_str().unwrap_or_default();
    if host == "down.example.test" && path == "/api/server/nodes/peer/unlink" {
        return json!({ "outcome": "node_unreachable" });
    }
    let mut identity = node_peer_identity(host);
    if renewed {
        identity["fingerprint"] = json!(NODE_RENEWED_PIN.repeat(64));
    }
    let body = match (sent["method"].as_str().unwrap_or_default(), path) {
        ("GET", "/api/server/nodes/peer/identity") => identity,
        ("POST", "/api/server/nodes/peer/join") => {
            json!({ "node": identity, "token": NODE_PEER_TOKEN })
        }
        ("POST", "/api/server/nodes/peer/unlink") => json!({ "unlinked": true }),
        ("POST", "/api/server/nodes/peer/pin") => json!({ "repinned": true }),
        ("POST", "/api/server/nodes/peer/config/apply") => {
            json!({ "applied": true, "repeated": false })
        }
        ("POST", "/api/server/nodes/peer/config/rollback") => json!({ "rolledBack": true }),
        ("POST", "/api/server/nodes/peer/migration-grant") => json!({ "received": true }),
        ("GET", "/api/server/nodes/peer/config/export") => node_settings_export(),
        ("POST", "/api/server/nodes/peer/migration-grant/revoke") => json!({ "removed": true }),
        ("POST", "/api/server/nodes/peer/live/carol/freeze") => {
            json!({ "frozen": true, "repeated": false })
        }
        ("POST", "/api/server/nodes/peer/live/carol/cutover") => {
            json!({ "cutover": true, "repeated": false, "zones": 1 })
        }
        ("POST", "/api/server/nodes/peer/live/carol/revert") => json!({ "reverted": true }),
        _ => {
            return json!({ "outcome": "answered", "status": 404, "body": { "code": "NOT_FOUND" } });
        }
    };
    json!({ "outcome": "answered", "status": 200, "body": body })
}

fn node_link_code(host: &str, pin: &str) -> String {
    use base64::Engine;
    let raw = json!([host, 2087, pin.repeat(64), format!("xp_{}", "A".repeat(43))]).to_string();
    format!(
        "xpn1.{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
    )
}

#[tokio::test]
async fn linked_nodes_join_verify_repin_push_configuration_and_unlink_over_the_pinned_channel() {
    use base64::Engine;
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let root = whm_root(&fix).await;

    // This server invites: the code carries its public xWHM address, its pin and a token.
    let (st, invited) = root(
        Method::POST,
        "/api/server/nodes/invitations".into(),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{invited}");
    let code = invited["code"].as_str().unwrap();
    let decoded: Value = serde_json::from_slice(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(code.strip_prefix("xpn1.").unwrap())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(decoded[0], "panel.example.test");
    assert_eq!(decoded[1], 2087);
    assert_eq!(decoded[2], NODE_SELF_PIN.repeat(64));
    let invite_token = decoded[3].as_str().unwrap().to_owned();
    let (_, view) = root(Method::GET, "/api/server/nodes".into(), None).await;
    assert_eq!(view["invitations"]["active"], 1);
    assert_eq!(view["channel"]["verification"], "available");
    // A root session is not a node: the peer routes take a node credential only.
    let (st, res) = root(Method::GET, "/api/server/nodes/peer/identity".into(), None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{res}");

    // The edge node joins with the code's token; this server proves it on its claimed pin first.
    let edge = node_peer_identity("edge.example.test");
    let join = "/api/server/nodes/peer/join";
    let (st, joined, _) = bearer_request(
        &whm,
        Method::POST,
        join,
        &invite_token,
        Some(json!({ "node": edge, "token": NODE_PEER_TOKEN })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{joined}");
    assert_eq!(joined["node"]["hostname"], "panel.example.test");
    let link_token = joined["token"].as_str().unwrap().to_owned();
    assert!(agent_log(&fix).contains("/api/server/nodes/peer/identity"));
    // The code is spent, and the link token reaches the peer routes only.
    let (st, _, _) = bearer_request(&whm, Method::POST, join, &invite_token, Some(json!({}))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, own, _) = bearer_request(
        &whm,
        Method::GET,
        "/api/server/nodes/peer/identity",
        &link_token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{own}");
    assert_eq!(own, joined["node"]);
    for (method, path) in [
        (Method::GET, "/api/server/nodes"),
        (Method::POST, "/api/server/nodes/link"),
        (Method::POST, "/api/server/cluster/versions"),
    ] {
        let (st, res, _) = bearer_request(&whm, method, path, &link_token, Some(json!({}))).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{path}: {res}");
    }
    let (st, res, _) = bearer_request(&whm, Method::POST, join, &link_token, Some(json!({}))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{res}");
    assert_eq!(res["details"]["reason"], "invitation_required");
    let (_, view) = root(Method::GET, "/api/server/nodes".into(), None).await;
    let node = &view["config"]["nodes"][0];
    assert_eq!(
        (node["id"].clone(), node["role"].clone()),
        (edge["id"].clone(), json!("all"))
    );
    assert_eq!(view["invitations"]["active"], 0);
    let shown = view.to_string();
    assert!(!shown.contains(NODE_PEER_TOKEN) && !shown.contains("inboundTokenId"));
    let secrets = fix._sandbox.root.join("server/node-credentials.json");
    assert!(
        !fs::read_to_string(&secrets)
            .unwrap()
            .contains(NODE_PEER_TOKEN)
    );
    assert!(
        !fs::read_to_string(fix._sandbox.root.join("server/managed-nodes.json"))
            .unwrap()
            .contains(NODE_PEER_TOKEN)
    );
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&secrets).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    // As a member, this server takes the edge node's push: every file validates first, what it
    // held is kept, and only the newest push goes back, unless the file changed since.
    let schedule = fix._sandbox.root.join("server/maintenance-schedule.json");
    fs::write(&schedule, json!({ "updater": "0 3 * * *" }).to_string()).unwrap();
    let pushed = json!({ "updater": "30 2 * * *" });
    let digest = |v: &Value| {
        hex::encode(Sha256::digest(
            json!([["maintenance-schedule", v]]).to_string(),
        ))
    };
    let apply = |version: u64, value: Value, digest: String| json!({ "version": version, "digest": digest, "sections": { "maintenance-schedule": value } });
    let peer = |path: &'static str, body: Value| {
        let (whm, token) = (whm.clone(), link_token.clone());
        async move { bearer_request(&whm, Method::POST, path, &token, Some(body)).await }
    };
    let applied_path = "/api/server/nodes/peer/config/apply";
    let rollback_path = "/api/server/nodes/peer/config/rollback";
    let (st, res, _) = peer(applied_path, apply(1, pushed.clone(), "0".repeat(64))).await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{res}");
    assert_eq!(res["details"]["reason"], "digest_mismatch");
    let bad = json!({ "updater": "30 2 * * 7" });
    let (st, res, _) = peer(applied_path, apply(1, bad.clone(), digest(&bad))).await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{res}");
    assert_eq!(res["details"]["reason"], "section_invalid");
    assert_eq!(
        saved_json(&fix, "server/maintenance-schedule.json")["updater"],
        "0 3 * * *"
    );
    let (st, res, _) = peer(applied_path, apply(1, pushed.clone(), digest(&pushed))).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res, json!({ "applied": true, "repeated": false }));
    assert_eq!(saved_json(&fix, "server/maintenance-schedule.json"), pushed);
    let (_, res, _) = peer(applied_path, apply(1, pushed.clone(), digest(&pushed))).await;
    assert_eq!(res["repeated"], true);
    let (st, res, _) = peer(rollback_path, json!({ "version": 1, "overwrite": false })).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(
        saved_json(&fix, "server/maintenance-schedule.json")["updater"],
        "0 3 * * *"
    );
    let (st, res, _) = peer(rollback_path, json!({ "version": 1, "overwrite": false })).await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{res}");
    assert_eq!(res["details"]["reason"], "not_latest");
    let (st, _, _) = peer(applied_path, apply(2, pushed.clone(), digest(&pushed))).await;
    assert_eq!(st, StatusCode::OK);
    fs::write(&schedule, json!({ "updater": "15 4 * * *" }).to_string()).unwrap();
    let (st, res, _) = peer(rollback_path, json!({ "version": 2, "overwrite": false })).await;
    assert_eq!(st, StatusCode::CONFLICT, "{res}");
    assert_eq!(res["details"]["reason"], "local_changes");
    let (st, _, _) = peer(rollback_path, json!({ "version": 2, "overwrite": true })).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        saved_json(&fix, "server/maintenance-schedule.json")["updater"],
        "0 3 * * *"
    );

    // The node unlinks itself: its credential is revoked with the link.
    let (st, res, _) = peer("/api/server/nodes/peer/unlink", json!({})).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res, json!({ "unlinked": true }));
    let (_, view) = root(Method::GET, "/api/server/nodes".into(), None).await;
    assert_eq!(view["config"]["nodes"], json!([]));
    let (st, _, _) = peer("/api/server/nodes/peer/unlink", json!({})).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // This server links to the edge node: both directions are proved before anything is saved.
    let link = |host: &str, pin: &str| json!({ "code": node_link_code(host, pin), "label": "Edge", "role": "web" });
    let (st, view) = root(
        Method::POST,
        "/api/server/nodes/link".into(),
        Some(link("edge.example.test", NODE_PEER_PIN)),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{view}");
    assert_eq!(
        view["config"]["nodes"][0]["fingerprint"],
        NODE_PEER_PIN.repeat(64)
    );
    for (host, pin, status, reason) in [
        (
            "edge.example.test",
            NODE_PEER_PIN,
            StatusCode::CONFLICT,
            "node_already_linked",
        ),
        (
            "panel.example.test",
            NODE_PEER_PIN,
            StatusCode::CONFLICT,
            "self_link",
        ),
        (
            "down.example.test",
            "e",
            StatusCode::PRECONDITION_FAILED,
            "fingerprint_mismatch",
        ),
    ] {
        let (st, res) = root(
            Method::POST,
            "/api/server/nodes/link".into(),
            Some(link(host, pin)),
        )
        .await;
        assert_eq!(st, status, "{host}: {res}");
        assert_eq!(res["details"]["reason"], reason, "{host}");
    }
    let (st, res) = root(
        Method::POST,
        "/api/server/nodes/link".into(),
        Some(json!({ "code": "xpn1.bad", "label": "Edge", "role": "web" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    let edge_id = edge["id"].as_str().unwrap().to_owned();
    let verify = || {
        root(
            Method::POST,
            "/api/server/nodes/verify".into(),
            Some(json!({ "id": edge_id })),
        )
    };
    let (st, res) = verify().await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["enrollment"], "verified");
    // A renewed certificate fails closed; root re-pins only once the node answers on the new pin.
    fs::write(fix._sandbox.root.join("node-cert-renewed"), "").unwrap();
    let (_, res) = verify().await;
    assert_eq!(
        (
            res["enrollment"].clone(),
            res["reason"].clone(),
            res["observedFingerprint"].clone()
        ),
        (
            json!("unreachable"),
            json!("fingerprint_mismatch"),
            json!(NODE_RENEWED_PIN.repeat(64))
        )
    );
    let rev = res_rev(&root(Method::GET, "/api/server/nodes".into(), None).await.1);
    let item = format!("/api/server/nodes/{edge_id}");
    let (st, res) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedSavedRevision": rev, "fingerprint": "e".repeat(64) })),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{res}");
    assert_eq!(res["details"]["reason"], "fingerprint_mismatch");
    let (st, res) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedSavedRevision": rev, "fingerprint": NODE_RENEWED_PIN.repeat(64) })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(
        res["config"]["nodes"][0]["fingerprint"],
        NODE_RENEWED_PIN.repeat(64)
    );
    assert_eq!(verify().await.1["enrollment"], "verified");

    // The configuration cluster: members answer under their credential; a push runs one member
    // at a time and each member can go back.
    let (st, cluster) = root(Method::GET, "/api/server/cluster".into(), None).await;
    assert_eq!(st, StatusCode::OK, "{cluster}");
    assert_eq!(cluster["sections"].as_array().unwrap().len(), 4);
    assert_eq!(cluster["nodes"][0]["id"], edge_id);
    let members = json!({ "members": [edge_id], "expectedRevision": cluster["revision"] });
    let (st, cluster) = root(
        Method::PUT,
        "/api/server/cluster/members".into(),
        Some(members.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{cluster}");
    assert_eq!(cluster["members"], json!([edge_id]));
    let (st, _) = root(
        Method::PUT,
        "/api/server/cluster/members".into(),
        Some(members),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, res) = root(
        Method::POST,
        "/api/server/cluster/versions".into(),
        Some(json!({ "sections": ["nope"], "note": "" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    assert_eq!(res["details"]["reason"], "section_unknown");
    let (st, cluster) = root(
        Method::POST,
        "/api/server/cluster/versions".into(),
        Some(json!({ "sections": ["maintenance-schedule", "sign-in-policy"], "note": "Night updates" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{cluster}");
    let version = &cluster["versions"][0];
    assert_eq!(version["number"], 1);
    assert_eq!(
        version["sections"],
        json!(["maintenance-schedule", "sign-in-policy"])
    );
    let (st, res) = root(
        Method::POST,
        "/api/server/cluster/versions/1/push".into(),
        Some(json!({ "members": ["node_ffffffffffffffff"] })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");
    assert_eq!(res["details"]["reason"], "not_a_member");
    let (st, res) = root(
        Method::POST,
        "/api/server/cluster/versions/1/push".into(),
        Some(json!({ "members": [edge_id] })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{res}");
    let mut state = Value::Null;
    for _ in 0..200 {
        let (_, cluster) = root(Method::GET, "/api/server/cluster".into(), None).await;
        state = cluster["versions"][0]["pushes"][&edge_id]["state"].clone();
        if state == "applied" || state == "failed" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(state, "applied");
    assert!(agent_log(&fix).contains("/api/server/nodes/peer/config/apply"));
    let (st, cluster) = root(
        Method::POST,
        "/api/server/cluster/versions/1/rollback".into(),
        Some(json!({ "member": edge_id, "overwrite": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{cluster}");
    assert_eq!(
        cluster["versions"][0]["pushes"][&edge_id]["state"],
        "rolled_back"
    );
    let (st, _) = root(
        Method::POST,
        "/api/server/cluster/versions/9/rollback".into(),
        Some(json!({ "member": edge_id, "overwrite": false })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Unlinking tells the peer first; a peer that cannot be told is unlinked only with force.
    fs::remove_file(fix._sandbox.root.join("node-cert-renewed")).unwrap();
    let (st, view) = root(
        Method::POST,
        "/api/server/nodes/link".into(),
        Some(link("down.example.test", NODE_PEER_PIN)),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{view}");
    let down = format!(
        "/api/server/nodes/{}",
        node_peer_identity("down.example.test")["id"]
            .as_str()
            .unwrap()
    );
    let rev = view["savedRevision"].clone();
    let (st, res) = root(
        Method::DELETE,
        down.clone(),
        Some(json!({ "expectedSavedRevision": rev })),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{res}");
    assert_eq!(res["details"]["reason"], "node_unreachable");
    let (st, view) = root(
        Method::DELETE,
        down,
        Some(json!({ "expectedSavedRevision": rev, "force": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["peerNotified"], false);
    // The edge node is pinned on its renewed certificate, which it no longer presents.
    let (st, res) = root(
        Method::DELETE,
        item.clone(),
        Some(json!({ "expectedSavedRevision": view["savedRevision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{res}");
    assert_eq!(res["details"]["reason"], "fingerprint_mismatch");
    fs::write(fix._sandbox.root.join("node-cert-renewed"), "").unwrap();
    let (st, view) = root(
        Method::DELETE,
        item,
        Some(json!({ "expectedSavedRevision": view["savedRevision"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{view}");
    assert_eq!(view["peerNotified"], true);
    assert_eq!(view["config"]["nodes"], json!([]));
    let (_, cluster) = root(Method::GET, "/api/server/cluster".into(), None).await;
    assert_eq!(cluster["members"], json!([]));

    // Resellers reach no node or cluster route.
    let (_, rb_cookie, rb_csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellerb");
    let (rb_cookie, rb_csrf) = (rb_cookie.unwrap(), rb_csrf.unwrap());
    for (method, path) in [
        (Method::GET, "/api/server/cluster"),
        (Method::POST, "/api/server/nodes/invitations"),
        (Method::POST, "/api/server/nodes/link"),
        (Method::GET, "/api/server/nodes/peer/identity"),
        (Method::POST, "/api/server/cluster/versions"),
    ] {
        let (st, _) = authed_request(
            &whm,
            EntryPoint::Xwhm,
            method,
            path,
            &rb_cookie,
            Some(&rb_csrf),
            Some(json!({})),
        )
        .await;
        assert!(
            matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path}: {st}"
        );
    }
}

/// This server invites and `host` joins as a linked node; the token the node then calls with.
async fn linked_node_token(fix: &TestFixture, whm: &Router, host: &str) -> String {
    use base64::Engine;
    let root = whm_root(fix).await;
    let (st, invited) = root(
        Method::POST,
        "/api/server/nodes/invitations".into(),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{invited}");
    let decoded: Value = serde_json::from_slice(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(
                invited["code"]
                    .as_str()
                    .unwrap()
                    .strip_prefix("xpn1.")
                    .unwrap(),
            )
            .unwrap(),
    )
    .unwrap();
    let (st, joined, _) = bearer_request(
        whm,
        Method::POST,
        "/api/server/nodes/peer/join",
        decoded[3].as_str().unwrap(),
        Some(json!({ "node": node_peer_identity(host), "token": NODE_PEER_TOKEN })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{joined}");
    joined["token"].as_str().unwrap().to_owned()
}

/// The portable settings a source exports: one schedule of its own, the rest on defaults.
fn node_settings_export() -> Value {
    let sections = json!({
        "maintenance-schedule": { "updater": "*/30 4 * * 1" },
        "sign-in-policy": null, "tweak-settings": null, "update-preferences": null,
    });
    let pairs: Vec<Value> = sections
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| json!([k, v]))
        .collect();
    let digest = hex::encode(Sha256::digest(Value::Array(pairs).to_string().as_bytes()));
    json!({ "digest": digest, "sections": sections })
}

#[tokio::test]
async fn server_settings_come_from_a_granting_source_and_roll_back_exactly() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let root = whm_root(&fix).await;
    let link_token = linked_node_token(&fix, &whm, "edge.example.test").await;
    let (_, view) = root(Method::GET, "/api/server/nodes".into(), None).await;
    let id = view["config"]["nodes"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let path = format!("/api/transfers/server-settings/{id}");
    let before = fix
        .base_state
        .store
        .server_settings()
        .read_value_if_exists("maintenance-schedule.json")
        .unwrap();

    let (st, preview) = root(Method::GET, path.clone(), None).await;
    assert_eq!(st, StatusCode::OK, "{preview}");
    let row = |p: &Value, s: &str| {
        p["sections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == s)
            .unwrap()
            .clone()
    };
    assert_eq!(row(&preview, "maintenance-schedule")["changed"], true);
    assert_eq!(row(&preview, "maintenance-schedule")["valid"], true);
    assert_eq!(preview["lastApplied"], Value::Null);

    let take = |digest: Value| json!({ "sections": ["maintenance-schedule"], "digest": digest });
    let (st, res) = root(
        Method::POST,
        path.clone(),
        Some(take(json!("0".repeat(64)))),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "a preview older than the source is refused: {res}"
    );
    let (st, taken) = root(
        Method::POST,
        path.clone(),
        Some(take(preview["digest"].clone())),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{taken}");
    assert_eq!(
        saved_json(&fix, "server/maintenance-schedule.json"),
        json!({ "updater": "*/30 4 * * 1" })
    );
    let (_, again) = root(Method::GET, path.clone(), None).await;
    assert_eq!(row(&again, "maintenance-schedule")["changed"], false);
    assert_eq!(again["lastApplied"]["version"], taken["version"]);

    let (st, res) = root(
        Method::DELETE,
        path.clone(),
        Some(json!({ "version": taken["version"], "overwrite": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(
        fix.base_state
            .store
            .server_settings()
            .read_value_if_exists("maintenance-schedule.json")
            .unwrap(),
        before
    );

    // As the source, this server exports its settings only to a node it granted migration.
    let export = "/api/server/nodes/peer/config/export";
    let (st, res, _) = bearer_request(&whm, Method::GET, export, &link_token, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{res}");
    let (st, _) = root(
        Method::POST,
        format!("/api/server/nodes/{id}/migration-grant"),
        Some(json!({ "hours": 1 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, res, _) = bearer_request(&whm, Method::GET, export, &link_token, None).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["sections"].as_object().unwrap().len(), 4);
}

/// The migration token this server last handed a node over the pinned channel.
fn granted_token(fix: &TestFixture) -> String {
    let log = agent_log(fix);
    let line = log
        .lines()
        .rev()
        .find(|l| l.contains("/api/server/nodes/peer/migration-grant\"") && l.contains("\"token\""))
        .expect("a grant was sent");
    let sent: Value = serde_json::from_str(&line[line.find('{').unwrap()..]).unwrap();
    sent["payload"]["token"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_migration_grant_lets_one_linked_node_read_the_accounts_until_it_ends() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let root = whm_root(&fix).await;
    let link_token = linked_node_token(&fix, &whm, "edge.example.test").await;
    let (_, view) = root(Method::GET, "/api/server/nodes".into(), None).await;
    let id = view["config"]["nodes"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(view["config"]["nodes"][0]["migrationGrant"], Value::Null);
    let grant = format!("/api/server/nodes/{id}/migration-grant");

    // A window is 1 to 168 hours or standing; nothing else is a grant.
    for bad in [
        json!({}),
        json!({ "hours": 0 }),
        json!({ "hours": 169 }),
        json!({ "standing": false }),
    ] {
        let (st, res) = root(Method::POST, grant.clone(), Some(bad.clone())).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}: {res}");
    }
    // Only root, signed in, grants: a node credential cannot grant itself access.
    let (st, res, _) = bearer_request(
        &whm,
        Method::POST,
        &grant,
        &link_token,
        Some(json!({ "hours": 24 })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{res}");

    let (st, granted) = root(Method::POST, grant.clone(), Some(json!({ "hours": 24 }))).await;
    assert_eq!(st, StatusCode::OK, "{granted}");
    let shown = &granted["config"]["nodes"][0]["migrationGrant"];
    assert_eq!(shown["standing"], false);
    assert!(shown["expiresAt"].as_str().is_some(), "{shown}");
    assert!(
        !granted.to_string().contains("xp_"),
        "no token leaves the server: {granted}"
    );
    // The token reads the source transfer routes and nothing of the node routes.
    let token = granted_token(&fix);
    let (st, res, _) = bearer_request(
        &whm,
        Method::GET,
        "/api/transfers/source/inventory",
        &token,
        None,
    )
    .await;
    assert_ne!(st, StatusCode::UNAUTHORIZED, "{res}");
    assert_ne!(st, StatusCode::FORBIDDEN, "{res}");
    let (st, _, _) = bearer_request(&whm, Method::GET, "/api/server/nodes", &token, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Revoking it stops the token at once and tells the node.
    let (st, revoked) = root(Method::DELETE, grant.clone(), None).await;
    assert_eq!(st, StatusCode::OK, "{revoked}");
    assert_eq!(revoked["peerNotified"], true);
    assert_eq!(revoked["config"]["nodes"][0]["migrationGrant"], Value::Null);
    let (st, _, _) = bearer_request(
        &whm,
        Method::GET,
        "/api/transfers/source/inventory",
        &token,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, res) = root(Method::DELETE, grant.clone(), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{res}");
    let db = fix.base_state.db.clone().unwrap();
    let audit = serde_json::to_string(
        &xpanel_db::repos::audit::list_audit(&db, &Default::default()).unwrap(),
    )
    .unwrap();
    assert!(audit.contains("server.nodes.migration_granted"), "{audit}");
    assert!(audit.contains("server.nodes.migration_revoked"), "{audit}");
}

#[tokio::test]
async fn a_node_that_granted_migration_is_a_transfer_source_until_it_withdraws() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let root = whm_root(&fix).await;
    let link_token = linked_node_token(&fix, &whm, "edge.example.test").await;
    let (_, view) = root(Method::GET, "/api/server/nodes".into(), None).await;
    let id = view["config"]["nodes"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let from_node = json!({ "auth": { "kind": "node", "nodeId": id } });
    let (st, res) = root(
        Method::POST,
        "/api/transfers/sessions".into(),
        Some(from_node.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{res}");
    assert_eq!(res["details"]["reason"], "migration_grant_missing");

    let received = "/api/server/nodes/peer/migration-grant";
    let token = format!("xp_{}", "B".repeat(43));
    let (st, res, _) = bearer_request(
        &whm,
        Method::POST,
        received,
        &link_token,
        Some(json!({ "token": token, "expiresAt": "2001-01-01T00:00:00.000Z" })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "an expired grant is refused: {res}"
    );
    let later = "2999-01-01T00:00:00.000Z";
    let (st, res, _) = bearer_request(
        &whm,
        Method::POST,
        received,
        &link_token,
        Some(json!({ "token": token, "expiresAt": later })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let (_, creds) = root(Method::GET, "/api/transfers/credentials".into(), None).await;
    let cred = &creds["credentials"][0];
    assert_eq!(cred["kind"], "node-grant");
    assert_eq!(cred["nodeId"], json!(id));
    assert_eq!(cred["expiresAt"], later);
    assert!(
        !creds.to_string().contains(&token),
        "the token stays sealed: {creds}"
    );
    let (_, view) = root(Method::GET, "/api/server/nodes".into(), None).await;
    assert_eq!(
        view["config"]["nodes"][0]["migrationReceived"]["expiresAt"],
        later
    );

    // The session reaches the node at its pinned management address with that credential.
    let (st, session) = root(
        Method::POST,
        "/api/transfers/sessions".into(),
        Some(from_node.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{session}");
    assert_eq!(
        session["session"]["auth"]["url"],
        "https://edge.example.test:2087"
    );
    assert_eq!(session["session"]["auth"]["tokenId"], cred["id"]);
    let (st, res) = root(
        Method::POST,
        "/api/transfers/sessions".into(),
        Some(json!({ "auth": { "kind": "node", "nodeId": id, "url": "https://x.test" } })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{res}");

    // A renewed grant replaces the token under the same credential, so the session keeps it.
    let renewed = "2999-06-01T00:00:00.000Z";
    let (st, res, _) = bearer_request(
        &whm,
        Method::POST,
        received,
        &link_token,
        Some(json!({ "token": format!("xp_{}", "C".repeat(43)), "expiresAt": renewed })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let (_, creds) = root(Method::GET, "/api/transfers/credentials".into(), None).await;
    assert_eq!(creds["credentials"].as_array().unwrap().len(), 1, "{creds}");
    assert_eq!(
        creds["credentials"][0]["id"],
        session["session"]["auth"]["tokenId"]
    );
    assert_eq!(creds["credentials"][0]["expiresAt"], renewed);

    // The node withdraws: the credential goes, and a new session from it is refused.
    let (st, res, _) = bearer_request(
        &whm,
        Method::POST,
        "/api/server/nodes/peer/migration-grant/revoke",
        &link_token,
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["removed"], true);
    let (_, creds) = root(Method::GET, "/api/transfers/credentials".into(), None).await;
    assert_eq!(creds["credentials"], json!([]));
    let (st, _) = root(
        Method::POST,
        "/api/transfers/sessions".into(),
        Some(from_node),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED);
}

#[tokio::test]
async fn live_transfer_source_steps_freeze_cut_over_and_revert_for_the_linked_node_only() {
    use std::os::unix::fs::PermissionsExt;
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let root = whm_root(&fix).await;
    let link = linked_node_token(&fix, &whm, "dest.example.test").await;
    let store = test_store(&fix);
    let alice = store.get_account("alice").unwrap().unwrap();
    // alice's zone: one A record at her address, one elsewhere.
    let zone: xpanel_state::DnsZoneState = serde_json::from_value(json!({
        "id": Uuid::new_v4().to_string(), "accountId": alice.id, "name": "alice.example.test", "serial": 7,
        "records": [
            { "id": Uuid::new_v4().to_string(), "zone": "alice.example.test", "name": "@", "type": "A",
              "ttl": 14400, "content": alice.ipv4, "priority": null },
            { "id": Uuid::new_v4().to_string(), "zone": "alice.example.test", "name": "cdn", "type": "A",
              "ttl": 14400, "content": "198.51.100.9", "priority": null },
        ],
    }))
    .unwrap();
    store
        .upsert_zone(&zone, &MutationOptions::default())
        .unwrap();
    let zones_before = serde_json::to_value(store.list_zones(Some(&alice.id)).unwrap()).unwrap();
    let session = Uuid::new_v4().to_string();
    let step = |name: &str| format!("/api/server/nodes/peer/live/alice/{name}");
    let record = format!("server/live-transfers/{}.json", alice.id);
    let moved = xpanel_state::paths::account_setting(
        &alice.username,
        xpanel_state::paths::AccountSetting::EdgeMoved,
    );

    // A root session, a token without the nodes scope and a token of no linked node are refused.
    let (st, _) = root(
        Method::POST,
        step("freeze"),
        Some(json!({ "session": session })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let mut tokens = Vec::new();
    for (name, scopes) in [("other", json!(["backups:read"])), ("all", json!(["*"]))] {
        let (st, made) = root(
            Method::POST,
            "/api/server/panel/api-tokens".into(),
            Some(json!({ "name": name, "scopes": scopes, "expiresInDays": 1 })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "{made}");
        tokens.push(made["secret"].as_str().unwrap().to_owned());
    }
    for token in &tokens {
        let (st, body, _) = bearer_request(
            &whm,
            Method::POST,
            &step("freeze"),
            token,
            Some(json!({ "session": session })),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    }
    let call = |path: String, body: Value| {
        let (whm, link) = (whm.clone(), link.clone());
        async move { bearer_request(&whm, Method::POST, &path, &link, Some(body)).await }
    };
    // Strict bodies, a known account, and a cutover only after its freeze.
    let (st, _, _) = call(step("freeze"), json!({ "session": session, "x": 1 })).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, _) = call(
        step("cutover"),
        json!({ "session": session, "ipv4": "999.1.1.1" }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, _) = call(
        "/api/server/nodes/peer/live/zed/freeze".into(),
        json!({ "session": session }),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, body, _) = call(
        step("cutover"),
        json!({ "session": session, "ipv4": "192.0.2.10" }),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{body}");
    assert_eq!(body["details"]["reason"], json!("live_transfer_not_frozen"));
    assert!(saved_json(&fix, &record).is_null());

    // Freeze: the record first, the mark without an address, the suspension, queued mail sent on.
    let (st, body, _) = call(step("freeze"), json!({ "session": session })).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "frozen": true, "repeated": false }));
    assert_eq!(
        store.get_account("alice").unwrap().unwrap().status,
        xpanel_core::AccountStatus::Suspended
    );
    assert_eq!(saved_json(&fix, &record)["stage"], json!("frozen"));
    assert_eq!(
        fs::metadata(fix._sandbox.root.join(&record))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(saved_json(&fix, &moved)["ipv4"], Value::Null);
    assert_eq!(
        saved_json(&fix, &moved)["hostname"],
        json!("dest.example.test")
    );
    assert!(agent_log(&fix).contains(r#"POST /host/mail/queue/drain HTTP/1.1 {"domains":["#));
    let (_, body, _) = call(step("freeze"), json!({ "session": session })).await;
    assert_eq!(body["repeated"], json!(true));
    let (st, body, _) = call(
        step("freeze"),
        json!({ "session": Uuid::new_v4().to_string() }),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["details"]["reason"], json!("live_transfer_running"));

    // Cutover: the zones as they were are kept; A records at this server's address move.
    let (st, body, _) = call(
        step("cutover"),
        json!({ "session": session, "ipv4": "192.0.2.10" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["cutover"], json!(true));
    assert_eq!(body["repeated"], json!(false));
    assert_eq!(body["zones"], json!(zones_before.as_array().unwrap().len()));
    assert_eq!(saved_json(&fix, &record)["zones"], zones_before);
    assert_eq!(saved_json(&fix, &moved)["ipv4"], json!("192.0.2.10"));
    let zones_after = serde_json::to_value(store.list_zones(Some(&alice.id)).unwrap()).unwrap();
    let a_records = |zones: &Value, content: &str| -> Vec<Value> {
        zones
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|z| z["records"].as_array().unwrap().clone())
            .filter(|r| r["type"] == "A" && r["content"] == content)
            .collect()
    };
    let at_source = a_records(&zones_before, &alice.ipv4);
    assert!(!at_source.is_empty(), "{zones_before}");
    assert!(a_records(&zones_after, &alice.ipv4).is_empty());
    let at_destination = a_records(&zones_after, "192.0.2.10");
    assert_eq!(at_destination.len(), at_source.len());
    assert!(at_destination.iter().all(|r| r["ttl"] == 300));
    let (_, body, _) = call(
        step("cutover"),
        json!({ "session": session, "ipv4": "192.0.2.10" }),
    )
    .await;
    assert_eq!(body["repeated"], json!(true));

    // Revert: the zones as they were, the mark gone, the account serving again.
    let (st, body, _) = call(step("revert"), json!({ "session": session })).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["reverted"], json!(true));
    let restored = serde_json::to_value(store.list_zones(Some(&alice.id)).unwrap()).unwrap();
    assert_eq!(a_records(&restored, &alice.ipv4), at_source);
    assert_eq!(
        store.get_account("alice").unwrap().unwrap().status,
        xpanel_core::AccountStatus::Active
    );
    assert!(saved_json(&fix, &moved).is_null());
    assert!(saved_json(&fix, &record).is_null());
    let (_, body, _) = call(step("revert"), json!({ "session": session })).await;
    assert_eq!(body, json!({ "reverted": false }));

    // Mail still queued for the account fails the freeze; the account is left frozen for review.
    fs::write(fix._sandbox.root.join("mail-queue-stuck"), b"").unwrap();
    let other = Uuid::new_v4().to_string();
    let (st, body, _) = call(step("freeze"), json!({ "session": other })).await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{body}");
    assert_eq!(body["details"]["reason"], json!("live_mail_queued"));
    assert_eq!(body["details"]["stateChanged"], json!(true));
    assert_eq!(body["details"]["remaining"], json!(2));
    let (_, body, _) = call(step("revert"), json!({ "session": other })).await;
    assert_eq!(body["reverted"], json!(true));
}

#[tokio::test]
async fn live_transfer_run_freezes_syncs_cuts_over_and_reverts_with_a_confirmed_preview() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    seed_server_settings(&fix);
    let whm = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let root = whm_root(&fix).await;
    let token = format!("xp_{}", "Ab1-".repeat(10) + "Zz_");
    let (_, creds) = root(Method::GET, "/api/transfers/credentials".into(), None).await;
    let (_, creds) = root(
        Method::POST,
        "/api/transfers/credentials".into(),
        Some(json!({ "label": "old", "token": token, "expectedRevision": creds["revision"] })),
    )
    .await;
    let auth = json!({ "kind": "api-token", "url": "https://old.example.net:2087", "tokenId": creds["credentials"][0]["id"] });
    // Live needs the source linked as a node, over its pinned channel.
    let (st, body) = root(
        Method::POST,
        "/api/transfers/sessions".into(),
        Some(json!({ "auth": auth, "live": true })),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{body}");
    assert_eq!(body["details"]["reason"], json!("node_not_linked"));
    linked_node_token(&fix, &whm, "old.example.net").await;
    let (st, created) = root(
        Method::POST,
        "/api/transfers/sessions".into(),
        Some(json!({ "auth": auth, "live": true })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    assert_eq!(created["capabilities"]["live"], json!(true));
    assert_eq!(created["session"]["live"], json!(true));
    let item = format!(
        "/api/transfers/sessions/{}",
        created["session"]["id"].as_str().unwrap()
    );
    let (_, found) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": created["revision"], "action": "discover" })),
    )
    .await;
    let (_, selected) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": found["revision"], "action": "select", "accounts": ["carol"], "plans": [] })),
    )
    .await;
    let (_, resolved) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": selected["revision"], "action": "resolve", "conflictId": "plan-missing:carol", "resolution": { "action": "map-plan", "to": "StandardPlan" } })),
    )
    .await;
    let (st, reviewed) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": resolved["revision"], "action": "review" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{reviewed}");
    assert_eq!(reviewed["review"]["live"], json!(true));
    let (st, started) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "expectedRevision": reviewed["revision"], "action": "run", "digest": reviewed["digest"] })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{started}");
    let mut session = Value::Null;
    for _ in 0..400 {
        let (_, ws) = root(Method::GET, "/api/transfers/sessions".into(), None).await;
        session = ws["sessions"][0].clone();
        if session["session"]["state"] != "applying" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let s = &session["session"];
    assert_eq!(s["state"], json!("completed"), "{session}");
    assert_eq!(s["progress"]["carol"]["phase"], json!("done"), "{session}");
    let live = &s["results"]["carol"]["live"];
    assert_eq!(live["zones"], json!(1), "{session}");
    assert!(live["cutoverAt"].is_string());
    assert_eq!(live["revertedAt"], Value::Null);
    let store = test_store(&fix);
    let carol = store.get_account("carol").unwrap().expect("carol moved");

    // First copy, freeze, the final package of what changed, its incremental restore, the
    // host applied again, then the cutover to this server's address.
    let log = agent_log(&fix);
    let at = |needle: &str| {
        log.find(needle)
            .unwrap_or_else(|| panic!("{needle} missing: {log}"))
    };
    let first = at(r#""payload":{"live":true}"#);
    let freeze = at(r#""path":"/api/server/nodes/peer/live/carol/freeze""#);
    let delta = at(&format!(
        r#""payload":{{"base":"{TRANSFER_PACKAGE}","live":true}}"#
    ));
    let incremental = at(r#""incremental":true"#);
    let apply = incremental
        + log[incremental..]
            .find("POST /state/apply ")
            .expect("applied");
    let cutover = at(r#""path":"/api/server/nodes/peer/live/carol/cutover""#);
    assert!(
        first < freeze && freeze < delta && delta < incremental && apply < cutover,
        "{log}"
    );
    assert!(log[cutover..].contains(&format!(r#""ipv4":"{}""#, carol.ipv4)));

    // RBAC: a reseller cannot preview or revert.
    let (_, rc, rx, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, _) = authed_request(
        &whm,
        EntryPoint::Xwhm,
        Method::PATCH,
        &item,
        &rc.unwrap(),
        rx.as_deref(),
        Some(json!({ "action": "revert-preview", "account": "carol" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Revert needs the preview of what it drops, confirmed by its digest.
    let (st, body) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "action": "revert", "account": "carol" })),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{body}");
    assert_eq!(body["details"]["reason"], json!("revert_preview_required"));
    let (st, preview) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "action": "revert-preview", "account": "carol" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{preview}");
    let preview = &preview["preview"];
    assert_eq!(preview["account"], json!("carol"));
    // The host could not count the home's changes here: unknown, never zero.
    assert_eq!(preview["mail"], json!("unknown"));
    assert_eq!(preview["files"], json!("unknown"));
    assert_eq!(preview["databases"]["changes"], json!("unknown"));
    assert_eq!(preview["zones"]["changed"], json!(0));
    assert_eq!(preview["edgeNotCarriedBack"], json!([]));
    assert!(agent_log(&fix).contains(r#""kind":"home-changes""#));
    let (st, body) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "action": "revert", "account": "carol", "confirmation": "a".repeat(64) })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["details"]["reason"], json!("revert_preview_stale"));
    assert_eq!(body["details"]["preview"], *preview);
    let (st, reverted) = root(
        Method::PATCH,
        item.clone(),
        Some(json!({ "action": "revert", "account": "carol", "confirmation": preview["digest"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{reverted}");
    let live = &reverted["session"]["results"]["carol"]["live"];
    assert!(live["revertedAt"].is_string(), "{reverted}");
    assert_eq!(live["lost"], *preview);
    assert!(live.get("zoneSerials").is_none());
    assert!(agent_log(&fix).contains(r#""path":"/api/server/nodes/peer/live/carol/revert""#));
    let (st, body) = root(
        Method::PATCH,
        item,
        Some(json!({ "action": "revert-preview", "account": "carol" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "a cutover reverts once: {body}");
}

#[tokio::test]
async fn resolve_failed_generation_is_root_only_and_reaches_the_agent() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));
    let path = "/api/generations/7/resolve-failed";

    let (_, rc, rcsrf, _) = sign_in(&fix, EntryPoint::Xwhm, "resellera");
    let (st, body) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        path,
        &rc.unwrap(),
        Some(&rcsrf.unwrap()),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "reseller: {body}");

    let xpanel = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));
    let (_, uc, ucsrf, _) = sign_in(&fix, EntryPoint::Xpanel, "alice");
    let (st, body) = authed_request(
        &xpanel,
        EntryPoint::Xpanel,
        Method::POST,
        path,
        &uc.unwrap(),
        Some(&ucsrf.unwrap()),
        Some(json!({})),
    )
    .await;
    assert!(
        matches!(st, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "user: {st} {body}"
    );
    assert!(
        !agent_log(&fix).contains("resolve-failed"),
        "nothing reached the host"
    );

    let (_, cookie, csrf, _) = sign_in(&fix, EntryPoint::Xwhm, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    for bad in [
        json!({ "attestPreActions": "yes" }),
        json!({ "attestPreActions": true, "force": true }),
    ] {
        let (st, body) = authed_request(
            &router,
            EntryPoint::Xwhm,
            Method::POST,
            path,
            &cookie,
            Some(&csrf),
            Some(bad),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    }
    let (st, body) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        "/api/generations/07/resolve-failed",
        &cookie,
        Some(&csrf),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(!agent_log(&fix).contains("resolve-failed"));

    let (st, body) = authed_request(
        &router,
        EntryPoint::Xwhm,
        Method::POST,
        path,
        &cookie,
        Some(&csrf),
        Some(json!({ "attestPreActions": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(data(body)["checkedFiles"], json!(3));
    let log = agent_log(&fix);
    let line = log
        .lines()
        .find(|l| l.starts_with("POST /generations/7/resolve-failed "))
        .expect("the request reaches the agent");
    assert!(line.ends_with(r#"{"attestPreActions":true}"#), "{line}");
}

#[tokio::test]
async fn the_server_overview_shows_the_active_generation_and_live_drift() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let db = fix.base_state.db.as_ref().expect("db present").clone();
    for checksum in ["a".repeat(64), "b".repeat(64)] {
        let made =
            xpanel_db::repos::generations::create_generation(&db, &checksum, Some("root")).unwrap();
        xpanel_db::repos::generations::mark_tested(&db, made.id).unwrap();
        xpanel_db::repos::generations::activate_generation(&db, made.id).unwrap();
    }
    let root = whm_root(&fix).await;
    let (st, body) = root(Method::GET, "/api/server/overview".into(), None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["generationId"], json!(2), "{body}");
    assert_eq!(body["rollbackGenerationId"], json!(1), "{body}");
    assert!(body["generationActivatedAt"].is_string(), "{body}");
    assert_eq!(body["driftCount"], json!(1), "{body}");
    assert!(body["driftCheckedAt"].is_string(), "{body}");
}

#[tokio::test]
async fn the_setup_page_reads_saved_settings_and_live_quotas_only() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let root = whm_root(&fix).await;
    let (st, body) = root(Method::POST, "/api/setup/wizard/complete".into(), None).await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{body}");
    seed_server_settings(&fix);
    let (st, body) = root(Method::POST, "/api/setup/wizard/complete".into(), None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (st, body) = root(Method::POST, "/api/setup/wizard/complete".into(), None).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    let (st, body) = root(Method::GET, "/api/setup/wizard".into(), None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["setupComplete"], json!(true), "{body}");
    assert!(body["settings"]["hostname"].is_string(), "{body}");
    assert_eq!(body["quotaInitialized"], json!(true), "{body}");
    assert_eq!(body["quotaInitialization"]["filesystem"], json!("/home"));
    // Setup is saved through the server settings; the wizard takes no writes of its own.
    let (st, _) = root(
        Method::POST,
        "/api/setup/wizard".into(),
        Some(json!({ "quotaInitialized": true })),
    )
    .await;
    assert_eq!(st, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn account_and_reseller_lists_carry_measured_usage_from_the_host() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let alice = test_store(&fix).get_account("alice").unwrap().unwrap();
    let root = whm_root(&fix).await;
    let (st, body) = root(Method::GET, "/api/accounts?includeUsage=1".into(), None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let usage = &body["accountUsage"][&alice.id];
    assert_eq!(usage["disk"]["bytes"], json!(4096), "{body}");
    assert_eq!(usage["traffic"]["state"], json!("unavailable"));
    let (st, body) = root(Method::GET, "/api/resellers/usage".into(), None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let reseller = &body["resellers"][&fix.reseller_b_id];
    assert!(reseller["accounts"].is_u64(), "{body}");
    assert_eq!(reseller["disk"]["state"], json!("read"), "{body}");
    assert_eq!(reseller["traffic"]["unmeasured"], reseller["accounts"]);
}

#[tokio::test]
async fn cpanel_packages_are_listed_over_ssh_and_imported_as_plans() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let root = whm_root(&fix).await;
    let source = json!({
        "host": "cp.example.test",
        "port": 22,
        "hostKeyFingerprint": "SHA256:11/Y0rGkg3DxIaiSvr2vuLO+y2rprJXAIs7ZJ7qC3hc",
    });

    let (st, listed) = root(
        Method::POST,
        "/api/transfers/cpanel-imports/ssh/packages".into(),
        Some(source.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{listed}");
    let exists: Vec<(&str, bool)> = listed["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["name"].as_str().unwrap(),
                p["existsHere"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(exists, [("StandardPlan", true), ("silver", false)]);

    let with = |names: Value| {
        let mut b = source.clone();
        b["names"] = names;
        b
    };
    let path = "/api/transfers/cpanel-imports/ssh/packages/import";
    for (bad, want) in [
        (with(json!([])), StatusCode::BAD_REQUEST),
        (with(json!(["silver", "silver"])), StatusCode::BAD_REQUEST),
        (with(json!(["gone"])), StatusCode::NOT_FOUND),
    ] {
        let (st, body) = root(Method::POST, path.into(), Some(bad)).await;
        assert_eq!(st, want, "{body}");
    }
    let (st, done) = root(
        Method::POST,
        path.into(),
        Some(with(json!(["silver", "StandardPlan"]))),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{done}");
    assert_eq!(done["created"], json!(["silver"]));
    assert_eq!(done["existing"], json!(["StandardPlan"]));
    let made: Vec<_> = fix
        .base_state
        .store
        .list_plans(Some(None))
        .unwrap()
        .into_iter()
        .filter(|p| p.name == "silver")
        .collect();
    assert_eq!(made.len(), 1);
    assert_eq!(made[0].caps.databases, xpanel_core::Limit::Bounded(5));
    assert_eq!(made[0].resources.disk_mb, xpanel_core::Limit::Bounded(2048));

    // A second import finds the plan made the first time and changes nothing.
    let (st, again) = root(Method::POST, path.into(), Some(with(json!(["silver"])))).await;
    assert_eq!(st, StatusCode::OK, "{again}");
    assert_eq!(again["existing"], json!(["silver"]));
    assert_eq!(again["stateChanged"], json!(false));
}

#[tokio::test]
async fn server_assistant_is_opt_in_scoped_and_waits_for_a_single_decision() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let ep = EntryPoint::Xwhm;
    let router = build_router(fix.base_state.with_entry_point(ep));
    let path = "/api/server/assistant";
    let (_, reseller, _, _) = sign_in(&fix, ep, "resellera");
    let (st, _) = authed_request(
        &router,
        ep,
        Method::GET,
        path,
        &reseller.unwrap(),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (_, cookie, csrf, _) = sign_in(&fix, ep, "root");
    let (cookie, csrf) = (cookie.unwrap(), csrf.unwrap());
    let call = |method: Method, url: &'static str, body: Option<Value>| {
        let (r, c, t) = (&router, &cookie, &csrf);
        async move {
            let csrf = (method != Method::GET).then_some(t.as_str());
            authed_request(r, ep, method, url, c, csrf, body).await
        }
    };
    let (status, initial) = call(Method::GET, path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(initial["keyConfigured"], false);
    assert_eq!(initial["settings"]["enabled"], false);
    let setup = "/api/server/assistant/settings";
    let run_path = "/api/server/assistant/run";
    let decision = "/api/server/assistant/decision";
    let task = json!({"mode":"fix","task":"Check the search index"});
    let (status, _) = call(Method::POST, run_path, Some(task.clone())).await;
    assert!(status.is_client_error() || status == StatusCode::SERVICE_UNAVAILABLE);
    let mut settings = initial["settings"].clone();
    settings["enabled"] = json!(true);
    settings["scopes"] = json!(["*"]);
    let key = random_token_b64url(32);
    let configure = |settings: Value| json!({"expectedRevision":initial["revision"],"settings":settings,"key":key});
    let (status, _) = call(Method::POST, setup, Some(configure(settings.clone()))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    settings["scopes"] = json!(["server:read", "server:write"]);
    let (status, _) = call(Method::POST, setup, Some(configure(settings.clone()))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(Method::POST, setup, Some(configure(settings))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, started) = call(Method::POST, run_path, Some(task)).await;
    assert_eq!(status, StatusCode::OK);
    let view = tokio::time::timeout(std::time::Duration::from_secs(8), async {
        loop {
            let (st, d) = call(Method::GET, path, None).await;
            assert_eq!(st, StatusCode::OK);
            if d["history"][0]["run"]["status"] != "running" {
                break d;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    assert!(!view.to_string().contains(&key));
    assert!(view["settings"].get("keySealed").is_none());
    assert_eq!(view["history"][0]["id"], started["id"]);
    let run = &view["history"][0]["run"];
    assert_eq!(run["status"], "done");
    assert_eq!(run["proposals"][0]["state"], "pending");
    assert!(run.get("messages").is_none());
    assert_eq!(view["spend"]["tokens"], 300);
    let req = json!({"runId":started["id"],"proposalId":"P1","approve":false,"expectedRevision":view["revision"]});
    let (status, result) = call(Method::POST, decision, Some(req.clone())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["state"], "rejected");
    let (status, _) = call(Method::POST, decision, Some(req)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let db = fix.base_state.db.as_ref().unwrap();
    let principal = find_principal_by_username(db, "root").unwrap().unwrap();
    let issued =
        xpanel_db::repos::api_tokens::list_api_tokens_for_principal(db, &principal.id).unwrap();
    assert!(issued.iter().all(|t| t.revoked_at.is_some()));
    let audit = xpanel_db::repos::audit::list_audit(db, &Default::default()).unwrap();
    assert!(
        audit
            .iter()
            .any(|entry| entry.action == "server.assistant.decision")
    );
    assert!(!audit.iter().any(|entry| entry.action == "api.token_call"
        && entry.target == "POST /api/server/search-index/rebuild"));
    assert!(!serde_json::to_string(&audit).unwrap().contains(&key));
}
