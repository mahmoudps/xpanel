//! `/api/account/site-copies`: a copy gets databases of its own that the same users reach, the
//! agent is asked for the signed-in owner's own sites only, and what was made for a copy that did
//! not happen is gone again. `/api/account/wordpress/{site}/sign-in` and `/api/site-sign-in`: the way
//! into a WordPress works once, in the browser that asked, and only while its person is signed in.

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;
use uuid::Uuid;
use xpanel_api::auth::hash_password_argon2id;
use xpanel_api::config::MfaRuntimeMode;
use xpanel_api::{
    AgentClient, ApiConfig, AppState, ListenerBinding, XPANEL_BACKEND_PORT, build_router,
};
use xpanel_core::{EntryPoint, FpmMode, Limit, PhpHandler, PlanCaps, ResourceLimits, ShellAccess};
use xpanel_db::Db;
use xpanel_db::repos::jobs::{EnqueueDurableJobInput, JobStatus, enqueue_durable_job, finish_job};
use xpanel_db::repos::principals::create_user_principal;
use xpanel_state::paths::AccountSetting;
use xpanel_state::{
    DatabaseGrant, FpmSettings, IpOwnerKind, IpRole, MutationOptions, NewAccount, NewDatabaseUser,
    NewDomain, NewFeatureList, NewPlan, PhpSettings, ServerIpEntry, StateStore, StateStoreConfig,
};

const SERVER_SECRET: &str = "staging-actions-server-secret-32-bytes!!";
const INGRESS_SECRET: &str = "staging-actions-ingress-secret-32-bytes!";
const PASSWORD: &str = "CorrectHorseBatteryStaple1!";
const ORIGIN: &str = "https://panel.example.test:2083";
const JOB: &str = "6f1f5c3e-8f7a-4a43-9a52-2f7f0c7b6a11";

struct Sandbox(PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    _sandbox: Sandbox,
    router: Router,
    store: Arc<StateStore>,
    db: Arc<Db>,
    agent: Arc<Stub>,
    alice_id: String,
    alice_domain: String,
}

/// Stands in for the host agent: logs every request about sites and files, says what a site uses,
/// and starts a job or refuses to.
#[derive(Default)]
struct Stub {
    log: Mutex<Vec<String>>,
    refuse: Mutex<bool>,
}

fn spawn_agent(sock: PathBuf, stub: Arc<Stub>) {
    let listener = tokio::net::UnixListener::bind(&sock).expect("bind stub agent");
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let stub = stub.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 16384];
                loop {
                    let n = stream.read(&mut chunk).await.unwrap_or(0);
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    let Some(end) = text.find("\r\n\r\n") else {
                        if n == 0 {
                            return;
                        }
                        continue;
                    };
                    let length = text[..end]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + length || n == 0 {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&buf).into_owned();
                let line = text.lines().next().unwrap_or_default().to_owned();
                let body = text.split("\r\n\r\n").nth(1).unwrap_or_default().to_owned();
                let path = line.split(' ').nth(1).unwrap_or_default();
                let copies = path.contains("/site-copies");
                let sites = ["/files", "/session", "/purge", "/databases/drop"];
                if copies || sites.iter().any(|end| path.ends_with(end)) {
                    stub.log.lock().unwrap().push(format!("{line} {body}"));
                }
                let to = "https://alice.example.test/wp-admin/";
                let (status, reply) = if path.ends_with("/person") {
                    ("200 OK", json!({ "login": "owner", "to": to }))
                } else if path.ends_with("/session") {
                    let cookie = |name: &str, path: &str| json!({ "name": name, "value": "owner|1|x", "path": path, "secure": true });
                    let cookies = [
                        cookie("wordpress_sec_x", "/wp-admin"),
                        cookie("wordpress_logged_in_x", "/"),
                    ];
                    (
                        "200 OK",
                        json!({ "login": "owner", "to": to, "domain": "", "cookies": cookies }),
                    )
                } else if !copies {
                    ("200 OK", json!({ "ok": true, "id": "t1" }))
                } else if line.starts_with("GET ") {
                    (
                        "200 OK",
                        json!({
                            "domainId": path.rsplit('/').next(), "name": "alice.example.test",
                            "bytes": 5_u64 << 30, "remainingBytes": null, "dataFolders": [],
                            "databases": [{ "name": "alice_shop", "engine": "mariadb", "bytes": 9 }],
                        }),
                    )
                } else if *stub.refuse.lock().unwrap() {
                    (
                        "409 X",
                        json!({
                            "code": "CONFLICT", "detail": "another copy is running",
                            "details": { "stateChanged": false },
                        }),
                    )
                } else {
                    ("202 X", json!({ "job": { "id": JOB } }))
                };
                let reply = reply.to_string();
                let resp = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
}

fn plan_limits() -> ResourceLimits {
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

fn plan_caps() -> PlanCaps {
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

fn php() -> PhpSettings {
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
        disabled_functions: Vec::new(),
        slow_log_seconds: None,
    }
}

async fn setup() -> Fixture {
    let root = std::env::temp_dir().join(format!("xpanel-api-staging-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).expect("sandbox");
    let sandbox = Sandbox(root.clone());
    let store = Arc::new(StateStore::new(StateStoreConfig {
        root: root.clone(),
        state_gid: None,
    }));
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
        .expect("ip pool");
    store
        .save_server_settings(
            &serde_json::from_value(serde_json::json!({
                "hostname": "panel.example.test",
                "nameservers": ["ns1.example.test", "ns2.example.test"],
                "adminEmail": "admin@example.test",
                "engine": "apache", "apacheMpm": "itk", "panelPort": 2087, "sshPort": 22,
                "nginx": { "workerProcesses": "auto", "workerConnections": 1024, "workerRlimitNofile": 65535, "multiAccept": true, "keepaliveTimeoutSec": 65 },
                "apache": { "startServers": 2, "minSpareServers": 2, "maxSpareServers": 5, "maxRequestWorkers": 150, "maxConnectionsPerChild": 1000, "serverLimit": 150 },
                "backendPort": 8080, "backendTlsPort": 8443,
            }))
            .unwrap(),
            None,
            &opts,
        )
        .expect("server settings");
    let features = store
        .create_feature_list(
            &NewFeatureList {
                name: "Standard".into(),
                owner_id: None,
                disabled: vec![],
            },
            &opts,
        )
        .expect("feature list");
    let plan = store
        .create_plan(
            &NewPlan {
                name: "Standard".into(),
                owner_id: None,
                feature_list_id: features.id,
                resources: plan_limits(),
                caps: plan_caps(),
                dedicated_ip: false,
                shell: ShellAccess::Jailed,
                default_mailbox_quota_mb: Limit::Bounded(512),
                enforce_bandwidth: None,
                updated_at: None,
                updated_by: None,
            },
            &opts,
        )
        .expect("plan");
    let db = Arc::new(Db::open_test().expect("test DB"));
    let hash = hash_password_argon2id(PASSWORD).await.expect("hash");
    let mut ids = Vec::new();
    for (user, domain) in [("alice", "alice.example.test"), ("bob", "bob.example.test")] {
        let (acct, _) = store
            .create_account(
                &NewAccount {
                    username: user.into(),
                    primary_domain: domain.into(),
                    plan_id: plan.id.clone(),
                    owner_id: None,
                    contact_email: format!("{user}@example.test"),
                    ipv4: Some("203.0.113.10".into()),
                    ipv6: None,
                    extra_ips: None,
                    shell: ShellAccess::Jailed,
                    home_base: None,
                    php: php(),
                },
                &opts,
            )
            .expect("account");
        create_user_principal(&db, None, user, &hash, &acct.id, Some(false), false)
            .expect("principal");
        ids.push(acct.id);
    }
    let alice_id = ids[0].clone();
    let alice_domain = store.list_domains(Some(&alice_id)).unwrap()[0].id.clone();
    let stub = Arc::new(Stub::default());
    spawn_agent(root.join("agent.sock"), stub.clone());
    let agent = Arc::new(
        AgentClient::new(
            root.join("agent.sock"),
            "staging-agent-token-32-bytes-minimum!".into(),
        )
        .unwrap()
        .with_strict_ownership(false),
    );
    let cfg = ApiConfig {
        listeners: vec![ListenerBinding {
            entry_point: EntryPoint::Xpanel,
            addr: SocketAddr::from(([127, 0, 0, 1], XPANEL_BACKEND_PORT)),
            public_origin: Some(ORIGIN.into()),
        }],
        mfa_mode: MfaRuntimeMode::Disabled,
        require_secure_cookies: false,
        secure_cookies: true,
        require_origin_header: true,
        trusted_local_only: true,
        enable_cli_sockets: false,
        state_root: root,
        ..ApiConfig::default()
    };
    let state = AppState::from_parts(
        cfg,
        Some(EntryPoint::Xpanel),
        Some(db.clone()),
        store.clone(),
        agent,
        SERVER_SECRET.into(),
        Some(INGRESS_SECRET.into()),
    );
    Fixture {
        _sandbox: sandbox,
        router: build_router(state.with_entry_point(EntryPoint::Xpanel)),
        store,
        db,
        agent: stub,
        alice_id,
        alice_domain,
    }
}

fn request(
    method: Method,
    path: &str,
    cookie: Option<&str>,
    csrf: Option<&str>,
    body: Option<Value>,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, ORIGIN.strip_prefix("https://").unwrap())
        .header(header::ORIGIN, ORIGIN)
        .header("x-xpanel-ingress-secret", INGRESS_SECRET)
        .header("x-forwarded-proto", "https");
    if let Some(c) = cookie {
        builder = builder.header(header::COOKIE, c);
    }
    if let Some(t) = csrf {
        builder = builder.header("x-csrf-token", t);
    }
    match body {
        Some(v) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    }
}

async fn send(router: &Router, req: Request<Body>) -> (StatusCode, Value, Option<String>) {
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
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        cookie,
    )
}

/// Signs in and returns (cookie, csrf token).
async fn login(router: &Router, username: &str) -> (String, String) {
    let body = json!({ "username": username, "password": PASSWORD });
    let (status, reply, cookie) = send(
        router,
        request(Method::POST, "/api/auth/login", None, None, Some(body)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    (
        cookie.unwrap(),
        reply["csrfToken"].as_str().unwrap().to_owned(),
    )
}

fn data(v: Value) -> Value {
    v.get("data").cloned().unwrap_or(v)
}

impl Fixture {
    /// Alice's shop database and its user, and an empty site for a copy of her site.
    fn shop_and_empty_site(&self) -> String {
        let opts = MutationOptions::default();
        let shop = self
            .store
            .create_database(&self.alice_id, "alice_shop", &opts)
            .unwrap();
        let hash = format!("*{}", "A".repeat(40));
        for (name, privileges) in [("alice_shop", "ALL PRIVILEGES"), ("alice_read", "SELECT")] {
            let user = NewDatabaseUser {
                account_id: self.alice_id.clone(),
                name: name.into(),
                auth_string: hash.clone(),
                auth_plugin: Some("mysql_native_password".into()),
                initial_grant: Some(DatabaseGrant {
                    database_id: shop.id.clone(),
                    privileges: vec![privileges.into()],
                }),
            };
            self.store.create_database_user(&user, &opts).unwrap();
        }
        let site: NewDomain = serde_json::from_value(json!({
            "accountId": self.alice_id, "name": "new.alice.example.test", "kind": "subdomain",
            "docRoot": "/home/alice/new.alice.example.test", "siteType": "php",
            "parentId": self.alice_domain, "php": php(), "wildcard": false, "suspended": false,
            "pathQuotaMb": "unlimited",
        }))
        .unwrap();
        self.store.create_domain(&site, &opts).unwrap().id
    }

    fn databases(&self) -> Vec<(String, bool)> {
        let all = self.store.list_databases(Some(&self.alice_id)).unwrap();
        let mut all: Vec<_> = all
            .into_iter()
            .map(|d| (d.name, d.trashed_at.is_some()))
            .collect();
        all.sort();
        all
    }

    fn copies(&self) -> Value {
        self.store
            .read_account_setting(&self.alice_id, AccountSetting::Staging)
            .unwrap()
            .unwrap_or(json!([]))
    }

    /// The job the agent answers, which has ended before anyone looks.
    fn job_ended(&self, status: JobStatus) {
        let input = EnqueueDurableJobInput {
            id: Some(JOB.into()),
            kind: "application.site-copy".into(),
            account_id: Some(self.alice_id.clone()),
            actor: "alice".into(),
            ..Default::default()
        };
        enqueue_durable_job(&self.db, &input).unwrap();
        let failure = json!({ "message": "x", "detail": { "stateChanged": false } });
        let detail = BTreeMap::from([("failure".to_owned(), failure)]);
        let failed = status == JobStatus::Failed;
        let (error, detail) = (failed.then_some("x"), failed.then_some(&detail));
        finish_job(&self.db, JOB, status, error, None, detail).unwrap();
    }

    fn calls(&self) -> Vec<String> {
        std::mem::take(&mut *self.agent.log.lock().unwrap())
    }
}

/// Waits for what follows the end of a job.
async fn soon(what: &str, done: impl Fn() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("{what}");
}

const COPY: &str = "alice_newaliceexampletest";

#[tokio::test]
async fn a_staging_copy_is_made_refreshed_pushed_and_deleted() {
    let fix = setup().await;
    let target = fix.shop_and_empty_site();
    let source = fix.alice_domain.clone();
    fix.job_ended(JobStatus::Succeeded);
    let (cookie, csrf) = login(&fix.router, "alice").await;
    let call = async |method: Method, path: &str, body: Option<Value>| {
        let path = format!("/api/account/site-copies{path}");
        let request = request(method, &path, Some(&cookie), Some(&csrf), body);
        let (status, reply, _) = send(&fix.router, request).await;
        (status, data(reply))
    };

    let new = json!({ "sourceId": source, "targetId": target, "staging": true });
    let (status, reply) = call(Method::POST, "", Some(new.clone())).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
    assert_eq!(reply["job"]["id"], JOB);
    let calls = fix.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    let sent: Value = serde_json::from_str(calls[1].split_once("HTTP/1.1 ").unwrap().1).unwrap();
    assert_eq!(
        sent,
        json!({
            "sourceId": source, "targetId": target, "withDatabases": true,
            "databases": [{ "from": "alice_shop", "to": COPY }], "replace": false, "clean": false,
            "staging": true,
        })
    );
    assert_eq!(
        fix.databases(),
        [(COPY.into(), false), ("alice_shop".into(), false)]
    );
    // The users of the live database reach the copy with the same rights.
    let id = |name: &str| {
        let all = fix.store.list_databases(Some(&fix.alice_id)).unwrap();
        all.into_iter().find(|d| d.name == name).unwrap().id
    };
    for user in fix
        .store
        .list_stored_database_users(Some(&fix.alice_id))
        .unwrap()
    {
        let rights = |db: &str| {
            let of = |g: &&DatabaseGrant| g.database_id == id(db);
            user.grants.iter().find(of).map(|g| g.privileges.clone())
        };
        assert!(rights(COPY).is_some());
        assert_eq!(rights(COPY), rights("alice_shop"), "{}", user.name);
    }
    let (_, list) = call(Method::GET, "", None).await;
    assert_eq!(list["copies"][0]["jobStatus"], "succeeded", "{list}");
    let (status, again) = call(Method::POST, "", Some(new)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{again}");
    fix.calls();

    // A refresh uses the databases there are.
    let (status, reply) = call(Method::POST, &format!("/{target}/refresh"), Some(json!({}))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
    assert!(fix.calls()[1].contains(r#""clean":true"#));
    assert_eq!(fix.databases().len(), 2);

    // A push goes the other way, and takes the databases only when asked to.
    assert!(fix.copies()[0]["pushedAt"].is_null());
    let (status, reply) = call(Method::POST, &format!("/{target}/push"), Some(json!({}))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
    let calls = fix.calls();
    let sent: Value = serde_json::from_str(calls[0].split_once("HTTP/1.1 ").unwrap().1).unwrap();
    assert_eq!(
        sent,
        json!({
            "sourceId": target, "targetId": source, "withDatabases": false,
            "databases": [{ "from": COPY, "to": "alice_shop" }], "replace": true, "clean": false,
            "staging": false,
        })
    );
    soon("the push is recorded", || {
        fix.copies()[0]["pushedAt"].is_string()
    })
    .await;

    let (status, reply) = call(Method::DELETE, &format!("/{target}"), None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["keptFolders"], json!([]));
    assert!(fix.calls()[1].contains(r#""path":"new.alice.example.test""#));
    assert_eq!(
        fix.databases(),
        [(COPY.into(), true), ("alice_shop".into(), false)]
    );
    assert_eq!(fix.copies(), json!([]));
    assert!(fix.store.get_domain_by_id(&target).unwrap().is_none());
}

#[tokio::test]
async fn a_copy_that_did_not_happen_leaves_nothing() {
    let fix = setup().await;
    let target = fix.shop_and_empty_site();
    let before = fix.store.get_domain_by_id(&target).unwrap().unwrap();
    let (cookie, csrf) = login(&fix.router, "alice").await;
    let body = json!({ "sourceId": fix.alice_domain, "targetId": target, "staging": true });
    let start = || {
        let path = "/api/account/site-copies";
        request(
            Method::POST,
            path,
            Some(&cookie),
            Some(&csrf),
            Some(body.clone()),
        )
    };
    *fix.agent.refuse.lock().unwrap() = true;
    let (status, reply, _) = send(&fix.router, start()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(fix.databases(), [("alice_shop".into(), false)]);
    assert_eq!(fix.copies(), json!([]));
    let drops = || {
        let log = fix.calls();
        log.iter().filter(|l| l.contains("/databases/drop")).count()
    };
    assert_eq!(drops(), 1, "its database goes from the server too");

    *fix.agent.refuse.lock().unwrap() = false;
    fix.job_ended(JobStatus::Failed);
    let (status, reply, _) = send(&fix.router, start()).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
    soon("what was made for it is gone", || {
        fix.databases().len() == 1 && fix.copies() == json!([])
    })
    .await;
    assert_eq!(drops(), 1);
    // The site is served as it was before.
    let served = fix.store.get_domain_by_id(&target).unwrap().unwrap();
    assert_eq!(
        (served.site_type, served.php),
        (before.site_type, before.php)
    );
}

#[tokio::test]
async fn a_copy_that_ended_while_the_panel_was_off_is_finished_at_the_next_look() {
    let fix = setup().await;
    let target = fix.shop_and_empty_site();
    let (cookie, csrf) = login(&fix.router, "alice").await;
    let call = async |method: Method, body: Option<Value>| {
        let path = "/api/account/site-copies";
        let request = request(method, path, Some(&cookie), Some(&csrf), body);
        let (status, reply, _) = send(&fix.router, request).await;
        (status, data(reply))
    };
    // An independent copy whose job cannot be read yet, so nobody waits for its end.
    let new = json!({ "sourceId": fix.alice_domain, "targetId": target });
    let (status, reply) = call(Method::POST, Some(new)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
    assert_eq!(fix.databases().len(), 2);
    assert_eq!(fix.copies()[0]["pending"]["jobId"], JOB);

    fix.job_ended(JobStatus::Failed);
    let (_, list) = call(Method::GET, None).await;
    assert_eq!(list["copies"], json!([]));
    assert_eq!(fix.copies(), json!([]));
    assert_eq!(fix.databases(), [("alice_shop".into(), false)]);
}

#[tokio::test]
async fn another_account_cannot_copy_the_owner_site() {
    let fix = setup().await;
    let target = fix.shop_and_empty_site();
    let (cookie, csrf) = login(&fix.router, "bob").await;
    let new = json!({ "sourceId": fix.alice_domain, "targetId": target });
    for (method, path, body) in [
        (Method::POST, String::new(), Some(new)),
        (Method::POST, format!("/{target}/refresh"), Some(json!({}))),
        (Method::POST, format!("/{target}/push"), Some(json!({}))),
        (Method::DELETE, format!("/{target}"), None),
    ] {
        let path = format!("/api/account/site-copies{path}");
        let request = request(method, &path, Some(&cookie), Some(&csrf), body);
        let (status, reply, _) = send(&fix.router, request).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {reply}");
    }
    let changes = |calls: Vec<String>| calls.iter().filter(|c| c.starts_with("POST ")).count();
    assert_eq!(changes(fix.calls()), 0);
    assert_eq!(fix.databases(), [("alice_shop".into(), false)]);
    // Without the CSRF token the request never reaches the handler.
    let path = format!("/api/account/site-copies/{target}");
    let (status, _, _) = send(
        &fix.router,
        request(Method::DELETE, &path, Some(&cookie), None, None),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// A request as nginx passes it on from the site itself.
fn from_the_site(
    method: Method,
    browser: &str,
    ingress: bool,
    body: Option<Value>,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri("/api/site-sign-in")
        .header(header::HOST, "alice.example.test")
        .header(header::USER_AGENT, browser)
        .header("x-forwarded-proto", "https");
    if ingress {
        builder = builder.header("x-xpanel-ingress-secret", INGRESS_SECRET);
    }
    let body = body.map_or(Body::empty(), |b| Body::from(b.to_string()));
    builder.body(body).unwrap()
}

#[tokio::test]
async fn wordpress_opens_once_in_the_browser_that_asked_while_its_person_is_signed_in() {
    let fix = setup().await;
    let (cookie, csrf) = login(&fix.router, "alice").await;
    let site = fix.alice_domain.clone();
    let link = async |cookie: &str, csrf: &str| {
        let path = format!("/api/account/wordpress/{site}/sign-in");
        let body = Some(json!({ "path": "" }));
        let mut ask = request(Method::POST, &path, Some(cookie), Some(csrf), body);
        let browser = "Browser/1".parse().unwrap();
        ask.headers_mut().insert(header::USER_AGENT, browser);
        let (status, reply, _) = send(&fix.router, ask).await;
        (status, data(reply))
    };
    let secret = |reply: &Value| {
        let url = reply["url"].as_str().unwrap();
        let page = "https://alice.example.test/.well-known/xpanel-sign-in#en.";
        url.strip_prefix(page).expect(url).to_owned()
    };
    let enter = async |browser: &str, ingress: bool, secret: &str| {
        let body = Some(json!({ "secret": secret }));
        let request = from_the_site(Method::POST, browser, ingress, body);
        fix.router.clone().oneshot(request).await.unwrap()
    };

    // The page itself holds no secret and is only for a request nginx passed on.
    let shown = from_the_site(Method::GET, "Browser/1", true, None);
    let shown = fix.router.clone().oneshot(shown).await.unwrap();
    assert_eq!(shown.status(), StatusCode::OK);
    assert_eq!(shown.headers()[header::REFERRER_POLICY], "no-referrer");
    let direct = from_the_site(Method::GET, "Browser/1", false, None);
    let direct = fix.router.clone().oneshot(direct).await.unwrap();
    assert_ne!(direct.status(), StatusCode::OK);

    let (status, reply) = link(&cookie, &csrf).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let one = secret(&reply);
    let opened = enter("Browser/1", true, &one).await;
    assert_eq!(opened.status(), StatusCode::OK);
    let cookies = opened.headers().get_all(header::SET_COOKIE);
    assert_eq!(cookies.iter().count(), 2);
    let sent = fix.calls().pop().unwrap();
    assert!(sent.contains(r#""login":"owner""#) && sent.contains(r#""browser":"Browser/1""#));
    assert_eq!(
        enter("Browser/1", true, &one).await.status(),
        StatusCode::NOT_FOUND
    );

    // Another browser uses the link up and gets nothing.
    let (_, reply) = link(&cookie, &csrf).await;
    let two = secret(&reply);
    assert_eq!(
        enter("Browser/2", true, &two).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        enter("Browser/1", true, &two).await.status(),
        StatusCode::NOT_FOUND
    );

    // Neither does a link whose person signed out of the panel meanwhile.
    let (_, reply) = link(&cookie, &csrf).await;
    let three = secret(&reply);
    let out = request(
        Method::POST,
        "/api/auth/logout",
        Some(&cookie),
        Some(&csrf),
        Some(json!({})),
    );
    assert!(send(&fix.router, out).await.0.is_success());
    assert_eq!(
        enter("Browser/1", true, &three).await.status(),
        StatusCode::NOT_FOUND
    );
    assert!(fix.calls().is_empty(), "no session was asked for");

    // Bob does not reach a site of Alice.
    let (cookie, csrf) = login(&fix.router, "bob").await;
    let (status, reply) = link(&cookie, &csrf).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
}

#[tokio::test]
async fn pages_leave_the_cache_of_the_signed_in_account_only() {
    let fix = setup().await;
    let (cookie, csrf) = login(&fix.router, "alice").await;
    let purge = async |body: Value| {
        let path = "/api/account/edge-cache/purge";
        let request = request(Method::POST, path, Some(&cookie), Some(&csrf), Some(body));
        send(&fix.router, request).await.0
    };
    let pages = json!({ "host": "alice.example.test", "paths": ["/", "/shop/"] });
    assert_eq!(purge(pages).await, StatusCode::OK);
    let calls = fix.calls();
    assert!(
        calls[0].starts_with("POST /accounts/alice/page-cache/purge"),
        "{calls:?}"
    );
    let other = json!({ "host": "alice.example.test", "username": "bob" });
    assert_eq!(purge(other).await, StatusCode::BAD_REQUEST);
    assert!(fix.calls().is_empty());
}
