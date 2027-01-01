//! The access gate of a panel over its API and pages, and what a team member and a session opened
//! for someone else may reach.

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;
use xpanel_api::auth::hash_password_argon2id;
use xpanel_api::config::MfaRuntimeMode;
use xpanel_api::{
    AgentClient, ApiConfig, AppState, ListenerBinding, XPANEL_BACKEND_PORT, XWHM_BACKEND_PORT,
    build_router,
};
use xpanel_core::{EntryPoint, FpmMode, Limit, PhpHandler, PlanCaps, ResourceLimits, ShellAccess};
use xpanel_db::Db;
use xpanel_db::repos::principals::{create_root_principal, create_user_principal};
use xpanel_state::{
    FpmSettings, IpOwnerKind, IpRole, MutationOptions, NewAccount, NewFeatureList, NewPlan,
    NewServiceUser, PanelGateBasicAuth, PanelGateEntrance, PanelGatePolicy, PanelGateResponse,
    PhpSettings, ServerIpEntry, ServiceUserServices, StateStore, StateStoreConfig,
    UnauthResponseKind,
};

const SERVER_SECRET: &str = "edge-security-server-secret-32-bytes!!!!";
const INGRESS_SECRET: &str = "edge-security-ingress-secret-32-bytes!!!";
const PASSWORD: &str = "CorrectHorseBatteryStaple1!";
const ORIGIN_XPANEL: &str = "https://panel.example.test:2083";
const ORIGIN_XWHM: &str = "https://panel.example.test:2087";

struct Sandbox(PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    _sandbox: Sandbox,
    base: AppState,
    xpanel: Router,
    xwhm: Router,
    store: Arc<StateStore>,
    alice_id: String,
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
    let root = std::env::temp_dir().join(format!("xpanel-edge-sec-{}", Uuid::new_v4()));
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
            &serde_json::from_value(json!({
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
    create_root_principal(&db, None, "root", &hash, Some(false)).expect("root principal");
    let (alice, _) = store
        .create_account(
            &NewAccount {
                username: "alice".into(),
                primary_domain: "alice.example.test".into(),
                plan_id: plan.id,
                owner_id: None,
                contact_email: "alice@example.test".into(),
                ipv4: Some("203.0.113.10".into()),
                ipv6: None,
                extra_ips: None,
                shell: ShellAccess::Jailed,
                home_base: None,
                php: php(),
            },
            &opts,
        )
        .expect("alice account");
    create_user_principal(&db, None, "alice", &hash, &alice.id, Some(false), false)
        .expect("alice principal");

    store
        .create_service_user(
            &NewServiceUser {
                id: None,
                account_id: alice.id.clone(),
                login: "box@alice.example.test".into(),
                password_hash: hash.clone(),
                services: ServiceUserServices {
                    email: true,
                    ftp: false,
                    webdisk: false,
                },
                mailbox_quota_mb: Limit::Bounded(64),
                ftp_dir: String::new(),
                webdisk_read_only: None,
                ftp_login: None,
            },
            &opts,
        )
        .expect("mailbox");
    store
        .create_service_user(
            &NewServiceUser {
                id: None,
                account_id: alice.id.clone(),
                login: "ftp1@alice.example.test".into(),
                password_hash: hash,
                services: ServiceUserServices {
                    email: false,
                    ftp: true,
                    webdisk: false,
                },
                mailbox_quota_mb: Limit::Bounded(1),
                ftp_dir: "public_html".into(),
                webdisk_read_only: None,
                ftp_login: None,
            },
            &opts,
        )
        .expect("ftp user");

    let agent = Arc::new(
        AgentClient::new(
            root.join("unused-agent.sock"),
            "edge-security-agent-token-32-bytes-min!".into(),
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
        ],
        mfa_mode: MfaRuntimeMode::Disabled,
        require_secure_cookies: false,
        secure_cookies: true,
        require_origin_header: true,
        trusted_local_only: true,
        enable_cli_sockets: false,
        state_root: root,
        ..ApiConfig::default()
    };
    let base = AppState::from_parts(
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
        xpanel: build_router(base.with_entry_point(EntryPoint::Xpanel)),
        xwhm: build_router(base.with_entry_point(EntryPoint::Xwhm)),
        base,
        store,
        alice_id: alice.id,
    }
}

fn build_req(
    origin: &str,
    method: Method,
    path: &str,
    cookie: Option<&str>,
    csrf: Option<&str>,
    body: Option<Value>,
) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, origin.strip_prefix("https://").unwrap())
        .header(header::ORIGIN, origin)
        .header("x-xpanel-ingress-secret", INGRESS_SECRET)
        .header("x-forwarded-proto", "https");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    if let Some(t) = csrf {
        b = b.header("x-csrf-token", t);
    }
    match body {
        Some(v) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    }
}

async fn send(router: &Router, req: Request<Body>) -> (StatusCode, HeaderMap, Value) {
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), 256 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, headers, val)
}

fn cookie_pair(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get_all(header::SET_COOKIE).iter().find_map(|v| {
        let pair = v.to_str().ok()?.split(';').next()?.trim();
        pair.starts_with(&format!("{name}="))
            .then(|| pair.to_owned())
    })
}

async fn login(
    router: &Router,
    origin: &str,
    cookie_name: &str,
    username: &str,
) -> (String, String) {
    let (st, hdrs, body) = send(
        router,
        build_req(
            origin,
            Method::POST,
            "/api/auth/login",
            None,
            None,
            Some(json!({ "username": username, "password": PASSWORD })),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "login {username}: {body}");
    (
        cookie_pair(&hdrs, cookie_name).expect("session cookie"),
        body["csrfToken"].as_str().expect("csrfToken").to_owned(),
    )
}

#[tokio::test]
async fn the_panel_gate_closes_the_api_too_and_its_entrance_opens_it() {
    let fix = setup().await;

    // 1. Stopped listener blocks API, login, branding, and browser paths.
    fix.store
        .save_panel_gate(&PanelGatePolicy {
            entrance: None,
            response: PanelGateResponse::default(),
            basic_auth: None,
            stopped: vec![EntryPoint::Xpanel],
        })
        .expect("save stopped gate");
    for (method, path, body) in [
        (Method::GET, "/", None),
        (Method::GET, "/api/auth/context", None),
        (Method::GET, "/branding/logo", None),
        (
            Method::POST,
            "/api/auth/login",
            Some(json!({ "username": "alice", "password": PASSWORD })),
        ),
    ] {
        let (st, _, _) = send(
            &fix.xpanel,
            build_req(ORIGIN_XPANEL, method, path, None, None, body),
        )
        .await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "stopped gate {path}");
    }

    // 2. Entrance gate enforces configured UnauthResponseKind and issues gate cookie on GET /<entrance>.
    fix.store
        .save_panel_gate(&PanelGatePolicy {
            entrance: Some(PanelGateEntrance {
                path: "secret-entry-7".into(),
                listeners: vec![EntryPoint::Xpanel],
            }),
            response: PanelGateResponse {
                kind: UnauthResponseKind::Forbidden,
                url: None,
            },
            basic_auth: None,
            stopped: vec![],
        })
        .expect("save entrance gate");

    let (st_root, _, _) = send(
        &fix.xpanel,
        build_req(ORIGIN_XPANEL, Method::GET, "/", None, None, None),
    )
    .await;
    assert_eq!(st_root, StatusCode::FORBIDDEN);
    let (st_api, _, _) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::GET,
            "/api/auth/context",
            None,
            None,
            None,
        ),
    )
    .await;
    assert_eq!(st_api, StatusCode::FORBIDDEN);

    let (st_ent, ent_hdrs, _) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::GET,
            "/secret-entry-7",
            None,
            None,
            None,
        ),
    )
    .await;
    assert_eq!(st_ent, StatusCode::SEE_OTHER);
    assert_eq!(ent_hdrs[header::LOCATION], "/login");
    let gate_cookie =
        cookie_pair(&ent_hdrs, "__Host-xpanel_gate").expect("entrance gate cookie issued");

    let (st_api_ok, _, _) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::GET,
            "/api/auth/context",
            Some(&gate_cookie),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(st_api_ok, StatusCode::OK);

    // 3. UnauthResponseKind::Redirect and UnauthResponseKind::Blank are honored.
    fix.store
        .save_panel_gate(&PanelGatePolicy {
            entrance: Some(PanelGateEntrance {
                path: "secret-entry-7".into(),
                listeners: vec![EntryPoint::Xpanel],
            }),
            response: PanelGateResponse {
                kind: UnauthResponseKind::Redirect,
                url: Some("https://redirect.example.test/".into()),
            },
            basic_auth: None,
            stopped: vec![],
        })
        .expect("save redirect gate");
    let (st_redir, redir_hdrs, _) = send(
        &fix.xpanel,
        build_req(ORIGIN_XPANEL, Method::GET, "/", None, None, None),
    )
    .await;
    assert_eq!(st_redir, StatusCode::FOUND);
    assert_eq!(
        redir_hdrs[header::LOCATION],
        "https://redirect.example.test/"
    );

    fix.store
        .save_panel_gate(&PanelGatePolicy {
            entrance: Some(PanelGateEntrance {
                path: "secret-entry-7".into(),
                listeners: vec![EntryPoint::Xpanel],
            }),
            response: PanelGateResponse {
                kind: UnauthResponseKind::Blank,
                url: None,
            },
            basic_auth: None,
            stopped: vec![],
        })
        .expect("save blank gate");
    let (st_blank_page, _, _) = send(
        &fix.xpanel,
        build_req(ORIGIN_XPANEL, Method::GET, "/", None, None, None),
    )
    .await;
    assert_eq!(st_blank_page, StatusCode::OK);
    let (st_blank_api, _, _) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::GET,
            "/api/auth/context",
            None,
            None,
            None,
        ),
    )
    .await;
    assert_eq!(st_blank_api, StatusCode::NOT_FOUND);

    // 4. Basic auth gate challenges API & page, and issues gate cookie on GET / when valid.
    let gate_pw_hash = hash_password_argon2id("GatePass#1234!").await.unwrap();
    fix.store
        .save_panel_gate(&PanelGatePolicy {
            entrance: None,
            response: PanelGateResponse::default(),
            basic_auth: Some(PanelGateBasicAuth {
                username: "guard".into(),
                password_hash: gate_pw_hash,
                listeners: vec![EntryPoint::Xpanel],
            }),
            stopped: vec![],
        })
        .expect("save basic auth gate");
    let (st_ba_deny, ba_deny_hdrs, _) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::GET,
            "/api/auth/context",
            None,
            None,
            None,
        ),
    )
    .await;
    assert_eq!(st_ba_deny, StatusCode::UNAUTHORIZED);
    assert!(ba_deny_hdrs.contains_key(header::WWW_AUTHENTICATE));

    let basic_hdr = format!("Basic {}", B64.encode("guard:GatePass#1234!"));
    let mut ok_req = build_req(ORIGIN_XPANEL, Method::GET, "/login", None, None, None);
    ok_req
        .headers_mut()
        .insert(header::AUTHORIZATION, basic_hdr.parse().unwrap());
    let (st_ba_ok, ba_ok_hdrs, _) = send(&fix.xpanel, ok_req).await;
    assert_eq!(st_ba_ok, StatusCode::SEE_OTHER);
    assert_eq!(ba_ok_hdrs[header::LOCATION], "/login");
    let ba_cookie = cookie_pair(&ba_ok_hdrs, "__Host-xpanel_gate").expect("basic gate cookie");
    let (st_ba_api, _, _) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::GET,
            "/api/auth/context",
            Some(&ba_cookie),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(st_ba_api, StatusCode::OK);
}

fn gate(entrance: bool, basic: Option<&str>) -> PanelGatePolicy {
    PanelGatePolicy {
        entrance: entrance.then(|| PanelGateEntrance {
            path: "secret-entry-7".into(),
            listeners: vec![EntryPoint::Xpanel],
        }),
        response: PanelGateResponse {
            kind: UnauthResponseKind::Redirect,
            url: Some("https://redirect.example.test/".into()),
        },
        basic_auth: basic.map(|hash| PanelGateBasicAuth {
            username: "guard".into(),
            password_hash: hash.to_owned(),
            listeners: vec![EntryPoint::Xpanel],
        }),
        stopped: vec![],
    }
}

#[tokio::test]
async fn the_panel_gate_lets_programs_and_open_sessions_work_and_says_nothing_else() {
    let fix = setup().await;
    let (ck, csrf) = login(&fix.xpanel, ORIGIN_XPANEL, "__Host-xpanel_session", "alice").await;
    let req = |method: Method, path: &str, cookie: Option<&str>, auth: Option<&str>, body| {
        let mut r = build_req(ORIGIN_XPANEL, method, path, cookie, Some(&csrf), body);
        if let Some(auth) = auth {
            let value = auth.parse().unwrap();
            r.headers_mut().insert(header::AUTHORIZATION, value);
        }
        send(&fix.xpanel, r)
    };
    let (st, _, made) = req(
        Method::POST,
        "/api/auth/api-tokens",
        Some(&ck),
        None,
        Some(json!({ "name": "deploy", "scopes": ["*"], "expiresInDays": 1 })),
    )
    .await;
    assert!(st.is_success(), "{made}");
    let token = format!("Bearer {}", made["secret"].as_str().unwrap());
    let guard = hash_password_argon2id("GatePass#1234!").await.unwrap();
    fix.store
        .save_panel_gate(&gate(true, Some(&guard)))
        .unwrap();

    // A program's token opens both locks, also for a call that changes something; a wrong one none.
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
    let (st, _, said) = req(
        Method::POST,
        "/api/mcp",
        None,
        Some(&token),
        Some(ping.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{said}");
    let (st, _, _) = req(
        Method::POST,
        "/api/mcp",
        None,
        Some("Bearer xp_none"),
        Some(ping),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // The API never sends a browser elsewhere, and its refusal has no words.
    let (st, headers, said) = req(Method::GET, "/api/auth/context", None, None, None).await;
    assert_eq!((st, said), (StatusCode::NOT_FOUND, Value::Null));
    assert!(!headers.contains_key(header::LOCATION));

    // An open session passes the entrance and gets the pass that outlives it; the pass is enough.
    fix.store.save_panel_gate(&gate(true, None)).unwrap();
    let (st, headers, _) = req(Method::GET, "/api/auth/me", Some(&ck), None, None).await;
    assert_eq!(st, StatusCode::OK);
    let pass = cookie_pair(&headers, "__Host-xpanel_gate").expect("a pass for an open session");
    let (st, headers, _) = req(Method::GET, "/api/auth/context", Some(&pass), None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        !headers.contains_key(header::SET_COOKIE),
        "one pass is enough"
    );

    // The extra password is asked besides it, once.
    fix.store
        .save_panel_gate(&gate(true, Some(&guard)))
        .unwrap();
    let both = format!("{ck}; {pass}");
    let (st, _, _) = req(Method::GET, "/api/auth/me", Some(&both), None, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let basic = format!("Basic {}", B64.encode("guard:GatePass#1234!"));
    let (st, headers, _) = req(Method::GET, "/api/auth/me", Some(&both), Some(&basic), None).await;
    assert_eq!(st, StatusCode::OK);
    let pass = cookie_pair(&headers, "__Host-xpanel_gate").expect("a pass for the password");
    let (st, _, _) = req(Method::GET, "/api/auth/context", Some(&pass), None, None).await;
    assert_eq!(st, StatusCode::OK);

    // A path that no route serves says so in words, so an empty answer is the gate's alone.
    let (st, _, said) = req(Method::GET, "/api/no-such-route", Some(&pass), None, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(said["code"], "NOT_FOUND", "{said}");
}

#[tokio::test]
async fn failed_sign_ins_of_a_stranger_do_not_lock_the_owner_out_of_own_changes() {
    let fix = setup().await;
    let (ck, csrf) = login(&fix.xpanel, ORIGIN_XPANEL, "__Host-xpanel_session", "alice").await;
    for _ in 0..6 {
        let body = json!({ "username": "alice", "password": "wrong" });
        let guess = build_req(
            ORIGIN_XPANEL,
            Method::POST,
            "/api/auth/login",
            None,
            None,
            Some(body),
        );
        assert_ne!(send(&fix.xpanel, guess).await.0, StatusCode::OK);
    }
    let change = |current: &str| {
        let body = json!({ "currentPassword": current, "newPassword": "AnotherLongPassword!42" });
        let path = "/api/auth/change-password";
        build_req(
            ORIGIN_XPANEL,
            Method::POST,
            path,
            Some(&ck),
            Some(&csrf),
            Some(body),
        )
    };
    let (st, _, said) = send(&fix.xpanel, change("wrong")).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "{said}");
    let (st, _, said) = send(&fix.xpanel, change(PASSWORD)).await;
    assert!(st.is_success(), "{st} {said}");
}

#[tokio::test]
async fn a_team_member_and_an_opened_session_stay_within_their_rights() {
    let fix = setup().await;
    let (owner_ck, owner_csrf) =
        login(&fix.xpanel, ORIGIN_XPANEL, "__Host-xpanel_session", "alice").await;
    let (root_ck, root_csrf) = login(&fix.xwhm, ORIGIN_XWHM, "__Host-xwhm_session", "root").await;

    // 1. Create team members and verify password links use URL fragment (#token=), never ?token=.
    let (_, _, team_view) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::GET,
            "/api/account/team",
            Some(&owner_ck),
            None,
            None,
        ),
    )
    .await;
    let mut rev = team_view["revision"].as_str().unwrap().to_owned();
    for (uname, roles) in [
        ("webdev", json!(["web"])),
        ("mailops", json!(["email"])),
        ("teamadm", json!(["administrator"])),
    ] {
        let (st, _, created) = send(
            &fix.xpanel,
            build_req(
                ORIGIN_XPANEL,
                Method::POST,
                "/api/account/team",
                Some(&owner_ck),
                Some(&owner_csrf),
                Some(json!({ "username": uname, "roles": roles, "expectedRevision": rev })),
            ),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "create {uname}: {created}");
        let mid = created["member"]["id"].as_str().unwrap().to_owned();
        rev = created["revision"].as_str().unwrap().to_owned();
        let (st_pl, _, pl) = send(
            &fix.xpanel,
            build_req(
                ORIGIN_XPANEL,
                Method::POST,
                &format!("/api/account/team/{mid}/password-link"),
                Some(&owner_ck),
                Some(&owner_csrf),
                Some(json!({ "expectedRevision": rev })),
            ),
        )
        .await;
        assert_eq!(st_pl, StatusCode::OK, "link {uname}: {pl}");
        rev = pl["revision"].as_str().unwrap().to_owned();
        let link_path = pl["passwordLink"]["path"].as_str().unwrap();
        let raw_tok = link_path
            .strip_prefix("/login/team-password#token=")
            .unwrap_or_else(|| panic!("expected fragment token path, got {link_path}"));
        let (st_set, _, set_res) = send(
            &fix.xpanel,
            build_req(
                ORIGIN_XPANEL,
                Method::POST,
                "/api/auth/team/password",
                None,
                None,
                Some(json!({ "token": raw_tok, "password": PASSWORD })),
            ),
        )
        .await;
        assert_eq!(st_set, StatusCode::OK, "set pw {uname}: {set_res}");
    }

    let (web_ck, _) = login(
        &fix.xpanel,
        ORIGIN_XPANEL,
        "__Host-xpanel_session",
        "webdev@alice.example.test",
    )
    .await;
    let (mail_ck, _) = login(
        &fix.xpanel,
        ORIGIN_XPANEL,
        "__Host-xpanel_session",
        "mailops@alice.example.test",
    )
    .await;
    let (adm_ck, adm_csrf) = login(
        &fix.xpanel,
        ORIGIN_XPANEL,
        "__Host-xpanel_session",
        "teamadm@alice.example.test",
    )
    .await;

    // 2. Web role cannot access SSL private keys or certificates.
    for ssl_path in [
        "/api/accounts/alice/ssl",
        "/api/accounts/alice/ssl/keys/k1",
        "/api/accounts/alice/certificates",
    ] {
        let (st, _, _) = send(
            &fix.xpanel,
            build_req(
                ORIGIN_XPANEL,
                Method::GET,
                ssl_path,
                Some(&web_ck),
                None,
                None,
            ),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "web role must not access {ssl_path}"
        );
    }

    // 3. Service users list is scoped to the team member's roles.
    let (st_wsu, _, wsu) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::GET,
            "/api/service-users",
            Some(&web_ck),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(st_wsu, StatusCode::OK);
    let web_logins: Vec<&str> = wsu["serviceUsers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|u| u["login"].as_str())
        .collect();
    assert_eq!(web_logins, vec!["ftp1@alice.example.test"]);

    let (st_msu, _, msu) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::GET,
            "/api/service-users",
            Some(&mail_ck),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(st_msu, StatusCode::OK);
    let mail_logins: Vec<&str> = msu["serviceUsers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|u| u["login"].as_str())
        .collect();
    assert_eq!(mail_logins, vec!["box@alice.example.test"]);

    // 4. Team Administrator cannot query, create, or revoke the owner's account terminal.
    for (method, csrf) in [
        (Method::GET, None),
        (Method::DELETE, Some(adm_csrf.as_str())),
        (Method::POST, Some(adm_csrf.as_str())),
    ] {
        let body = if method == Method::POST {
            Some(json!({}))
        } else {
            None
        };
        let (st, _, _) = send(
            &fix.xpanel,
            build_req(
                ORIGIN_XPANEL,
                method.clone(),
                "/api/account/terminal",
                Some(&adm_ck),
                csrf,
                body,
            ),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "team admin terminal {method}");
    }

    // Nor try the owner's password on the contact address.
    let guess = json!({ "contactEmail": "new@example.test", "currentPassword": PASSWORD, "expectedRevision": "0".repeat(64) });
    let path = "/api/account/preferences";
    let change = build_req(
        ORIGIN_XPANEL,
        Method::PATCH,
        path,
        Some(&adm_ck),
        Some(&adm_csrf),
        Some(guess),
    );
    let (st, _, said) = send(&fix.xpanel, change).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{said}");

    // 5. Impersonated xPanel session cannot list or revoke the account owner's sessions.
    let (st_hxp, _, hxp) = send(
        &fix.xwhm,
        build_req(
            ORIGIN_XWHM,
            Method::POST,
            "/api/handoff/xpanel",
            Some(&root_ck),
            Some(&root_csrf),
            Some(json!({ "accountId": fix.alice_id })),
        ),
    )
    .await;
    assert_eq!(st_hxp, StatusCode::CREATED, "handoff xpanel: {hxp}");
    let red_xp_req = Request::builder()
        .method(Method::POST)
        .uri("/login/handoff")
        .header(
            header::HOST,
            ORIGIN_XPANEL.strip_prefix("https://").unwrap(),
        )
        .header(header::ORIGIN, ORIGIN_XWHM)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header("x-xpanel-ingress-secret", INGRESS_SECRET)
        .header("x-forwarded-proto", "https")
        .body(Body::from(format!(
            "token={}",
            hxp["token"].as_str().unwrap()
        )))
        .unwrap();
    let (st_rxp, rxp_hdrs, _) = send(&fix.xpanel, red_xp_req).await;
    assert_eq!(st_rxp, StatusCode::SEE_OTHER);
    let imp_ck = cookie_pair(&rxp_hdrs, "__Host-xpanel_session").expect("impersonation cookie");
    let (st_imp_me, _, imp_me) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::GET,
            "/api/auth/me",
            Some(&imp_ck),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(st_imp_me, StatusCode::OK);
    let imp_csrf = imp_me["csrfToken"].as_str().unwrap().to_owned();

    let (st_sl, _, _) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::GET,
            "/api/auth/sessions",
            Some(&imp_ck),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(st_sl, StatusCode::FORBIDDEN);
    let (st_sro, _, _) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::POST,
            "/api/auth/sessions/revoke-others",
            Some(&imp_ck),
            Some(&imp_csrf),
            Some(json!({})),
        ),
    )
    .await;
    assert_eq!(st_sro, StatusCode::FORBIDDEN);
    let (st_sone, _, _) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::DELETE,
            &format!("/api/auth/sessions/{}", Uuid::new_v4()),
            Some(&imp_ck),
            Some(&imp_csrf),
            None,
        ),
    )
    .await;
    assert_eq!(st_sone, StatusCode::FORBIDDEN);

    // Owner's real session remains unaffected.
    let (st_owner_alive, _, _) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::GET,
            "/api/auth/me",
            Some(&owner_ck),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(st_owner_alive, StatusCode::OK);
}

#[tokio::test]
async fn owner_can_revoke_one_session_and_api_refuses_embedded_image_loads() {
    let fix = setup().await;
    let (ck1, csrf1) = login(&fix.xpanel, ORIGIN_XPANEL, "__Host-xpanel_session", "alice").await;
    let (ck2, _) = login(&fix.xpanel, ORIGIN_XPANEL, "__Host-xpanel_session", "alice").await;

    let (st_list, list_hdrs, listed) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::GET,
            "/api/auth/sessions",
            Some(&ck1),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(st_list, StatusCode::OK, "{listed}");
    assert_eq!(
        list_hdrs[header::CONTENT_SECURITY_POLICY],
        "default-src 'none'; frame-ancestors 'none'"
    );
    let sessions = listed["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 2, "{listed}");
    let other_id = sessions
        .iter()
        .find(|s| s["current"] != json!(true))
        .and_then(|s| s["id"].as_str())
        .expect("second session id");

    let (st_del, _, del_body) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::DELETE,
            &format!("/api/auth/sessions/{other_id}"),
            Some(&ck1),
            Some(&csrf1),
            None,
        ),
    )
    .await;
    assert_eq!(st_del, StatusCode::OK, "revoke one session: {del_body}");

    let (st_ck2, _, _) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::GET,
            "/api/auth/me",
            Some(&ck2),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(st_ck2, StatusCode::UNAUTHORIZED);
    let (st_ck1, _, _) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::GET,
            "/api/auth/me",
            Some(&ck1),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(st_ck1, StatusCode::OK);

    // Sec-Fetch-Dest: image on non-image API endpoints is refused with 403.
    let mut img_req = build_req(
        ORIGIN_XPANEL,
        Method::GET,
        "/api/auth/me",
        Some(&ck1),
        None,
        None,
    );
    img_req
        .headers_mut()
        .insert("sec-fetch-dest", "image".parse().unwrap());
    let (st_img, _, _) = send(&fix.xpanel, img_req).await;
    assert_eq!(st_img, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn live_terminal_registrations_revoke_on_logout_and_shell_disable() {
    use xpanel_api::terminal_ws::TerminalOwner;

    let fix = setup().await;
    let (alice_ck, alice_csrf) =
        login(&fix.xpanel, ORIGIN_XPANEL, "__Host-xpanel_session", "alice").await;
    let (root_ck, root_csrf) = login(&fix.xwhm, ORIGIN_XWHM, "__Host-xwhm_session", "root").await;

    let (_, _, listed) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::GET,
            "/api/auth/sessions",
            Some(&alice_ck),
            None,
            None,
        ),
    )
    .await;
    let sid = listed["sessions"][0]["id"].as_str().unwrap().to_owned();
    let (_, _, me) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::GET,
            "/api/auth/me",
            Some(&alice_ck),
            None,
            None,
        ),
    )
    .await;
    let pid = me["principal"]["id"].as_str().unwrap().to_owned();

    // 1. Logout immediately signals revocation on the active terminal channel.
    let (tok1, mut rx1) = fix
        .base
        .terminal_registry
        .claim(TerminalOwner {
            principal_id: pid.clone(),
            panel_session_id: sid,
            account_id: Some(fix.alice_id.clone()),
        })
        .expect("claim terminal 1");
    let (st_out, _, _) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::POST,
            "/api/auth/logout",
            Some(&alice_ck),
            Some(&alice_csrf),
            Some(json!({})),
        ),
    )
    .await;
    assert_eq!(st_out, StatusCode::OK);
    assert_eq!(rx1.try_recv().ok().as_deref(), Some("revoked"));
    fix.base.terminal_registry.release(&pid, tok1);

    // 2. Disabling account shell access via xWHM immediately signals revocation too.
    let (alice_ck2, _) = login(&fix.xpanel, ORIGIN_XPANEL, "__Host-xpanel_session", "alice").await;
    let (_, _, listed2) = send(
        &fix.xpanel,
        build_req(
            ORIGIN_XPANEL,
            Method::GET,
            "/api/auth/sessions",
            Some(&alice_ck2),
            None,
            None,
        ),
    )
    .await;
    let sid2 = listed2["sessions"][0]["id"].as_str().unwrap().to_owned();
    let (tok2, mut rx2) = fix
        .base
        .terminal_registry
        .claim(TerminalOwner {
            principal_id: pid.clone(),
            panel_session_id: sid2,
            account_id: Some(fix.alice_id.clone()),
        })
        .expect("claim terminal 2");
    let (_, _, acct_view) = send(
        &fix.xwhm,
        build_req(
            ORIGIN_XWHM,
            Method::GET,
            &format!("/api/accounts/{}", fix.alice_id),
            Some(&root_ck),
            None,
            None,
        ),
    )
    .await;
    let rev = acct_view["revision"]
        .as_str()
        .or_else(|| acct_view["account"]["revision"].as_str())
        .map(str::to_owned);
    let mut patch_body = json!({ "shell": "none" });
    if let Some(r) = rev {
        patch_body["expectedRevision"] = json!(r);
    }
    let (st_patch, _, patched) = send(
        &fix.xwhm,
        build_req(
            ORIGIN_XWHM,
            Method::PATCH,
            &format!("/api/accounts/{}", fix.alice_id),
            Some(&root_ck),
            Some(&root_csrf),
            Some(patch_body),
        ),
    )
    .await;
    assert_eq!(
        st_patch,
        StatusCode::SERVICE_UNAVAILABLE,
        "patch shell none without live agent: {patched}"
    );
    assert_eq!(patched["stateChanged"], json!(true), "{patched}");
    assert_eq!(rx2.try_recv().ok().as_deref(), Some("revoked"));
    fix.base.terminal_registry.release(&pid, tok2);
}
