//! `POST /api/account/staging/{domainId}/{copy|review|promote|discard}`: the action reaches the
//! host agent for the signed-in owner's own domain only, and the saved staging records change
//! only after a verified agent answer.

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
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
use xpanel_db::repos::principals::create_user_principal;
use xpanel_state::paths::AccountSetting;
use xpanel_state::{
    FpmSettings, IpOwnerKind, IpRole, MutationOptions, NewAccount, NewFeatureList, NewPlan,
    PhpSettings, ServerIpEntry, StateStore, StateStoreConfig,
};

const SERVER_SECRET: &str = "staging-actions-server-secret-32-bytes!!";
const INGRESS_SECRET: &str = "staging-actions-ingress-secret-32-bytes!";
const PASSWORD: &str = "CorrectHorseBatteryStaple1!";
const ORIGIN: &str = "https://panel.example.test:2083";
const REVIEWED: &str = "abababababababababababababababababababababababababababababababab";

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
    agent_log: Arc<Mutex<Vec<String>>>,
    alice_id: String,
    alice_domain: String,
}

/// Stands in for the host agent: logs every request and answers the staging routes the way the
/// agent does, bound to alice's account and domain. A discard answers for another account, so
/// the API must refuse to trust it.
fn spawn_agent(sock: PathBuf, log: Arc<Mutex<Vec<String>>>, ctx: Value) {
    let listener = tokio::net::UnixListener::bind(&sock).expect("bind stub agent");
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let log = log.clone();
            let ctx = ctx.clone();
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
                log.lock().unwrap().push(format!("{line} {body}"));
                let action = line
                    .split(' ')
                    .nth(1)
                    .unwrap_or_default()
                    .rsplit('/')
                    .next();
                let reply = match action {
                    Some("copy") => json!({
                        "context": ctx, "outcome": "copied", "verificationRequired": false,
                        "counts": { "files": 2, "copied": 2, "failed": 0, "notAttempted": 0 },
                    }),
                    Some("review") => json!({
                        "context": ctx,
                        "live": { "path": "public_html", "files": 2, "bytes": 10, "links": 0 },
                        "staging": { "path": "staging/alice.example.test", "exists": true, "files": 2, "bytes": 11, "links": 0 },
                        "rows": [{ "path": "index.html", "change": "change", "bytes": 6 }],
                        "revision": REVIEWED,
                    }),
                    Some("promote") => json!({
                        "context": ctx, "outcome": "promoted", "verificationRequired": false,
                        "results": [{ "path": "index.html", "change": "change", "result": "applied", "trashId": "t1", "verificationRequired": false }],
                        "counts": { "applied": 1, "failed": 0, "not-attempted": 0 },
                        "revision": REVIEWED,
                    }),
                    Some("discard") => {
                        let mut other = ctx.clone();
                        other["accountId"] = json!(Uuid::new_v4().to_string());
                        json!({ "context": other, "outcome": "discarded", "trashId": "t2", "verificationRequired": false })
                    }
                    _ => json!({ "ok": true }),
                }
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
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
    let agent_log = Arc::new(Mutex::new(Vec::new()));
    spawn_agent(
        root.join("agent.sock"),
        agent_log.clone(),
        json!({ "accountId": alice_id, "username": "alice", "domainId": alice_domain, "domain": "alice.example.test" }),
    );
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
        Some(db),
        store.clone(),
        agent,
        SERVER_SECRET.into(),
        Some(INGRESS_SECRET.into()),
    );
    Fixture {
        _sandbox: sandbox,
        router: build_router(state.with_entry_point(EntryPoint::Xpanel)),
        store,
        agent_log,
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

#[tokio::test]
async fn staging_actions_reach_the_agent_for_the_owner_and_update_the_records() {
    let fix = setup().await;
    let (cookie, csrf) = login(&fix.router, "alice").await;
    let post = |action: &str, body: Value| {
        request(
            Method::POST,
            &format!("/api/account/staging/{}/{action}", fix.alice_domain),
            Some(&cookie),
            Some(&csrf),
            Some(body),
        )
    };
    let saved = || -> Value {
        fix.store
            .read_account_setting(&fix.alice_id, AccountSetting::Staging)
            .unwrap()
            .unwrap_or(Value::Null)
    };

    let (status, list, _) = send(
        &fix.router,
        request(
            Method::GET,
            "/api/account/staging",
            Some(&cookie),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let list = data(list);
    assert_eq!(list["records"], json!([]));
    assert_eq!(list["capabilities"]["agent"], true);
    assert_eq!(list["domains"][0]["id"], fix.alice_domain.as_str());
    let first = list["revision"].as_str().unwrap().to_owned();

    // Copy: the agent is called for alice's domain and the record is saved as ready.
    let (status, copied, _) = send(
        &fix.router,
        post("copy", json!({ "expectedRecordsRevision": first })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{copied}");
    let copied = data(copied);
    assert_eq!(copied["outcome"], "copied");
    assert_eq!(
        fix.agent_log.lock().unwrap().as_slice(),
        [format!(
            "POST /accounts/alice/staging/{}/copy HTTP/1.1 {{}}",
            fix.alice_domain
        )]
    );
    assert_eq!(saved()[0]["state"], "ready");
    assert_eq!(saved()[0]["files"], 2);
    assert_eq!(saved()[0]["createdBy"], "alice");
    assert_eq!(copied["records"], saved());
    let second = copied["recordsRevision"].as_str().unwrap().to_owned();

    // A stale records revision is refused before the host is touched.
    let (status, stale, _) = send(
        &fix.router,
        post("copy", json!({ "expectedRecordsRevision": first })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    let (status, extra, _) = send(
        &fix.router,
        post(
            "discard",
            json!({ "expectedRecordsRevision": second, "path": "/etc" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{extra}");
    assert_eq!(fix.agent_log.lock().unwrap().len(), 1);

    // Review passes the verified diff through; promote sends only the reviewed revision.
    let (status, reviewed, _) = send(&fix.router, post("review", json!({}))).await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    assert_eq!(data(reviewed)["rows"][0]["change"], "change");
    let (status, promoted, _) = send(
        &fix.router,
        post(
            "promote",
            json!({ "expectedRecordsRevision": second, "expectedRevision": REVIEWED }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{promoted}");
    let promoted = data(promoted);
    assert_eq!(promoted["outcome"], "promoted");
    assert!(
        fix.agent_log.lock().unwrap()[2]
            .ends_with(&format!(r#"{{"expectedRevision":"{REVIEWED}"}}"#)),
        "{:?}",
        fix.agent_log.lock().unwrap()
    );
    assert!(saved()[0]["promotedAt"].is_string());

    // An answer bound to another account is not trusted: the record turns unknown.
    let third = promoted["recordsRevision"].as_str().unwrap().to_owned();
    let (status, unverified, _) = send(
        &fix.router,
        post("discard", json!({ "expectedRecordsRevision": third })),
    )
    .await;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED, "{unverified}");
    assert_eq!(saved()[0]["state"], "unknown");
}

#[tokio::test]
async fn another_principal_cannot_stage_the_owner_domain() {
    let fix = setup().await;
    let (cookie, csrf) = login(&fix.router, "bob").await;
    let (status, list, _) = send(
        &fix.router,
        request(
            Method::GET,
            "/api/account/staging",
            Some(&cookie),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let revision = data(list)["revision"].as_str().unwrap().to_owned();
    for action in ["copy", "review", "discard"] {
        let body = if action == "review" {
            json!({})
        } else {
            json!({ "expectedRecordsRevision": revision })
        };
        let (status, reply, _) = send(
            &fix.router,
            request(
                Method::POST,
                &format!("/api/account/staging/{}/{action}", fix.alice_domain),
                Some(&cookie),
                Some(&csrf),
                Some(body),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{action}: {reply}");
    }
    // Without the CSRF token the request never reaches the handler.
    let (status, _, _) = send(
        &fix.router,
        request(
            Method::POST,
            &format!("/api/account/staging/{}/review", fix.alice_domain),
            Some(&cookie),
            None,
            Some(json!({})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        fix.agent_log.lock().unwrap().is_empty(),
        "{:?}",
        fix.agent_log.lock().unwrap()
    );
    let saved: Value = fix
        .store
        .read_account_setting(&fix.alice_id, AccountSetting::Staging)
        .unwrap()
        .unwrap_or(Value::Null);
    assert!(saved.is_null());
}
