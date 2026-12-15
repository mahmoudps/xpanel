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
use xpanel_api::auth::{hash_password_argon2id, seal_totp_secret};
use xpanel_api::config::MfaRuntimeMode;
use xpanel_api::ws::{LiveEvent, LiveEventScope, SequencedLiveEvent};
use xpanel_api::{
    AgentClient, ApiConfig, AppState, ListenerBinding, XMAIL_BACKEND_PORT, XPANEL_BACKEND_PORT,
    XWHM_BACKEND_PORT, build_router,
};
use xpanel_core::{EntryPoint, FpmMode, Limit, PhpHandler, PlanCaps, ResourceLimits, ShellAccess};
use xpanel_db::Db;
use xpanel_db::repos::principals::{
    complete_totp_enrollment, create_reseller_principal, create_root_principal,
    create_user_principal, start_totp_enrollment,
};
use xpanel_db::repos::sessions::{NewSession, create_session};
use xpanel_db::repos::team::save_team_password_link;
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

async fn setup_fixture(mfa_mode: MfaRuntimeMode) -> TestFixture {
    let sandbox = TempStateRoot::new();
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
        .unwrap(),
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
        .get_or_init(|| async {
            hash_password_argon2id(TEST_PASSWORD)
                .await
                .expect("hash test password")
        })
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
    let (alice_status, alice_cookie, alice_csrf, _) =
        login_portal(&xpanel_router, EntryPoint::Xpanel, "alice", TEST_PASSWORD).await;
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
        Some(json!({ "currentPassword": TEST_PASSWORD })),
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
    let (alice_status, alice_cookie, alice_csrf, _) =
        login_portal(&xpanel_router, EntryPoint::Xpanel, "alice", TEST_PASSWORD).await;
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
    let (res_status, res_cookie, res_csrf, _) =
        login_portal(&xwhm_router, EntryPoint::Xwhm, "resellera", TEST_PASSWORD).await;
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

    let (st, cookie_opt, csrf_opt, _) =
        login_portal(&xwhm_router, EntryPoint::Xwhm, "root", TEST_PASSWORD).await;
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
    let (_, ra_cookie_opt, ra_csrf_opt, _) =
        login_portal(&xwhm_router, EntryPoint::Xwhm, "resellera", TEST_PASSWORD).await;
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
    let (al_st, al_cookie_opt, al_csrf_opt, _) =
        login_portal(&xpanel_router, EntryPoint::Xpanel, "alice", TEST_PASSWORD).await;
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
    let (_, root_cookie_opt, root_csrf_opt, _) =
        login_portal(&xwhm_router, EntryPoint::Xwhm, "root", TEST_PASSWORD).await;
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

    let (al_st, al_cookie_opt, al_csrf_opt, _) =
        login_portal(&xpanel_router, EntryPoint::Xpanel, "alice", TEST_PASSWORD).await;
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
            "contactEmail": "rq1@example.test"
        })),
    )
    .await;
    assert_eq!(c1_st, StatusCode::CREATED, "rqacct1 create: {c1_body}");
    let acct1_id = c1_body["account"]["id"].as_str().unwrap().to_owned();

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
            "contactEmail": "rq2@example.test"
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
            "contactEmail": "rq3@example.test"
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

    let (al_st, al_cookie_opt, al_csrf_opt, _) =
        login_portal(&xpanel_router, EntryPoint::Xpanel, "alice", TEST_PASSWORD).await;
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

    let (al_st, al_cookie_opt, al_csrf_opt, _) =
        login_portal(&xpanel_router, EntryPoint::Xpanel, "alice", TEST_PASSWORD).await;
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
        Some(json!({ "currentPassword": TEST_PASSWORD })),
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

    let (_, al_cookie_opt, al_csrf_opt, _) =
        login_portal(&xpanel_router, EntryPoint::Xpanel, "alice", TEST_PASSWORD).await;
    let al_cookie = al_cookie_opt.unwrap();
    let al_csrf = al_csrf_opt.unwrap();

    // htaccess post -> restore -> migrate-php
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
    assert_eq!(ht_post, StatusCode::OK);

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
        StatusCode::OK,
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
        StatusCode::OK,
        "htaccess migrate-php: {ht_mig_body}"
    );

    // Root bulk shell & owner actions
    let (_, root_cookie_opt, root_csrf_opt, _) =
        login_portal(&xwhm_router, EntryPoint::Xwhm, "root", TEST_PASSWORD).await;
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

#[tokio::test]
async fn reseller_create_login_suspend_update_and_delete_sync_principals() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xwhm_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xwhm));

    let (_, root_cookie_opt, root_csrf_opt, _) =
        login_portal(&xwhm_router, EntryPoint::Xwhm, "root", TEST_PASSWORD).await;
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

    let (_, al_cookie_opt, al_csrf_opt, _) =
        login_portal(&xpanel_router, EntryPoint::Xpanel, "alice", TEST_PASSWORD).await;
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

    let (al_st, al_cookie_opt, al_csrf_opt, _) =
        login_portal(&xpanel_router, EntryPoint::Xpanel, "alice", TEST_PASSWORD).await;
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

    let (al_st, al_cookie_opt, al_csrf_opt, _) =
        login_portal(&xpanel_router, EntryPoint::Xpanel, "alice", TEST_PASSWORD).await;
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

    let (al_st, al_cookie_opt, al_csrf_opt, _) =
        login_portal(&xpanel_router, EntryPoint::Xpanel, "alice", TEST_PASSWORD).await;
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

    let (al_st, al_cookie_opt, al_csrf_opt, _) =
        login_portal(&xpanel_router, EntryPoint::Xpanel, "alice", TEST_PASSWORD).await;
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

    let (gr_st, gr_body) = authed_request(
        &xpanel_router,
        EntryPoint::Xpanel,
        Method::POST,
        &format!("/api/databases/users/{du_id}/grants"),
        &al_cookie,
        Some(&al_csrf),
        Some(json!({
            "databaseId": db_id,
            "grants": [{ "databaseId": db_id, "privileges": ["SELECT", "INSERT"] }]
        })),
    )
    .await;
    assert_eq!(gr_st, StatusCode::OK, "grant db privileges: {gr_body}");
}

#[tokio::test]
async fn personal_preferences_put_returns_full_view_with_choices_and_revision() {
    let fix = setup_fixture(MfaRuntimeMode::Disabled).await;
    let xpanel_router = build_router(fix.base_state.with_entry_point(EntryPoint::Xpanel));

    let (al_st, al_cookie_opt, al_csrf_opt, _) =
        login_portal(&xpanel_router, EntryPoint::Xpanel, "alice", TEST_PASSWORD).await;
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

    let reqs = recorded_requests.lock().await;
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
    assert!(
        tkt_body["token"].as_str().is_some_and(|s| !s.is_empty())
            && tkt_body["ticket"]["token"]
                .as_str()
                .is_some_and(|s| !s.is_empty()),
        "expected terminal ticket in response: {tkt_body}"
    );

    server_task.abort();
}
