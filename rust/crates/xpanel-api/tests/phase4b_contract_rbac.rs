use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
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
use xpanel_state::{
    FpmSettings, IpOwnerKind, IpRole, MutationOptions, NewAccount, NewFeatureList, NewPlan,
    NewReseller, PhpSettings, ResellerOversell, ServerIpEntry, StateStore, StateStoreConfig,
};

const SERVER_SECRET: &str = "phase4b-contract-server-secret-32-bytes!";
const INGRESS_SECRET: &str = "phase4b-contract-ingress-secret-32-bytes";
const TEST_PASSWORD: &str = "CorrectHorseBatteryStaple1!";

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
        php_workers: Limit::Bounded(4),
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

    let pw_hash = hash_password_argon2id(TEST_PASSWORD)
        .await
        .expect("hash test password");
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
