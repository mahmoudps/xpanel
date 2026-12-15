//! xPanel / xWHM / xMail HTTP, WebSocket, and CLI UNIX-socket API server.

pub mod agent_client;
pub mod auth;
pub mod cli_socket;
pub mod config;
pub mod csrf;
pub mod handoff;
pub mod ingress_gate;
pub mod routes;
pub mod session;
pub mod terminal_ws;
pub(crate) mod workspace_views;
pub mod ws;

use std::collections::{BTreeMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Request, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;
use xpanel_core::{
    Account, AccountStatus, ApacheMpm, Engine, EntryPoint, ErrorCode, FpmMode, Limit, PhpHandler,
    PlanCaps, Principal, ResourceLimits, ShellAccess, SiteType, TeamPrincipal, TeamRole,
    XpanelError,
};
use xpanel_db::repos::{
    api_tokens::{
        ApiTokenRecord, NewApiToken, create_api_token, find_active_api_token_by_hash,
        list_api_tokens_for_principal, record_api_token_use, rename_api_token, revoke_api_token,
    },
    audit::{AuditQuery, AuditWriteOptions, append_audit, list_audit, verify_audit_log_status},
    generations::{latest_active_generation, list_generations, previous_generation},
    jobs::{EnqueueDurableJobInput, JobStatus, create_job, get_job, list_jobs},
    mailbox_sessions::get_mailbox_session,
    metrics::{MetricsScope, list_metrics_history_page},
    principals::{
        CreatePrincipalInput, PrincipalKind, consume_totp_step, create_reseller_principal,
        find_principal_by_account_id, find_principal_by_username, get_principal,
        revoke_account_sessions_and_tokens, set_password_hash, set_principal_disabled,
    },
    reindex::{SearchEntityKind, reindex_from_state, search_index},
    sessions::{
        find_active_session_by_token_hash, list_sessions_for_principal,
        revoke_all_sessions_for_principal, revoke_other_sessions_for_principal, revoke_session,
        touch_session,
    },
    team::{
        TeamCredential, clear_team_password_link, delete_team_credential, find_active_team_session,
        list_team_credentials, revoke_team_member_sessions, save_team_password_link,
        touch_team_session,
    },
};
use xpanel_db::{Db, NewAuditEntry};
use xpanel_state::lifecycle_admission::{LifecycleAdmissionController, LifecyclePublicStatus};
use xpanel_state::validate::panel_config_revision;
use xpanel_state::{
    AccountLimits, AccountLogSettings, AccountPatch, BackupDestination, BackupSchedule,
    BackupSnapshotRecord, BrandingAssetKind, ClusterNodeRecord, DatabaseGrant, DefaultSitePolicy,
    DnsRecord, DnsRecordType, DnsTemplate, DnsTemplateRecord, DnsZoneState, DomainForwarder,
    DomainPatch, EmailFilter, EmailFilterRule, EmailForwarder, ExternalAuthEntryPoints,
    ExternalAuthFile, ExternalAuthProvider, FeatureList, FeatureListPatch, FirewallAction,
    FirewallProtocol, FirewallRule, FirewallRuleKind, FpmSettings, InstalledAppRecord, IpOwnerKind,
    IpRole, Ipv6Range, MailIpConfig, MailingList, MutationOptions, NewAccount, NewCertificate,
    NewDatabaseUser, NewDomain, NewDomainCustomConfig, NewFeatureList, NewPlan, NewReseller,
    NewServiceUser, PanelBrandingFields, PanelGatePolicy, PanelSettingsFields, PhpSettings, Plan,
    PlanPatch, ResellerAclList, ResellerOversell, ResellerPatch, SecCompilerAccessPolicy,
    SecDnsClusterConfig, SecFloodPolicy, SecPanelAccessPolicy, SecWafPolicy, SecWafSites,
    ServerFtpSettings, ServerIpEntry, ServerSettings, ServerSshSettings, ServiceUserPatch,
    ServiceUserServices, SetupWizardState, SignInPolicy, StateStore, StateStoreConfig,
    StoredFirewallState, StoredServiceUser, TeamMember, TeamMemberStatus, TransferSession,
    now_iso_utc,
};

pub use agent_client::AgentClient;
use auth::{
    AuthRuntimeCache, handle_auth_op as dispatch_auth_op, hash_password_argon2id,
    preference_state_path, unseal_totp_secret, verify_password_argon2id, verify_totp_step,
};
pub use config::{
    ApiConfig, ListenerBinding, MfaRuntimeMode, XMAIL_BACKEND_PORT, XPANEL_BACKEND_PORT,
    XWHM_BACKEND_PORT,
};
use config::{
    entry_point_admits_principal, entry_point_allows_api_route, entry_point_name,
    is_mailbox_principal_username, load_secret_from_opt_or_file,
};
use csrf::{
    extract_client_ip as extract_client_ip_raw, has_valid_ingress_secret, is_mutating_method,
    is_trusted_proxy_source, is_verified_https as is_verified_https_raw,
    validate_origin_and_sec_fetch_site,
};
use handoff::{is_temporary_login, temporary_login_active, verify_live_impersonation_authority};
use ingress_gate::{GateRuntimeCache, handle_hook_op as dispatch_hook_op};
use routes::{ApiError, AuditScope, CallerContext, ImpersonatorInfo, MailboxContext, WsKind};
use session::{
    AuthCheckOptions, CookieIpMode, RequestMeta, SESSION_ABSOLUTE_TIMEOUT_MS,
    SESSION_IDLE_TIMEOUT_MS, SessionLimits, assert_team_request_allowed, build_mailbox_context,
    extract_session_token_from_headers_with_secure, force_password_change_blocks_route,
    impersonation_forbids_route, is_client_ip_allowed, is_mailbox_route_allowed,
    mfa_gate_blocks_route, parse_iso_ms, principal_from_parts, session_address_admitted,
    session_expired, session_token_hash, team_roles_allow_tool, unseal_mailbox_password,
    validate_csrf_if_needed,
};
use terminal_ws::{
    TerminalGrant, TerminalKind, TerminalRegistry, TerminalTickets,
    handle_terminal_ws_upgrade_from_routes,
};
use ws::{LiveEventHub, handle_ws_upgrade_from_routes};

tokio::task_local! {
    pub static LISTENER_ENTRY_POINT: EntryPoint;
}

const MAX_API_BODY_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct CatalogRegistry;

impl CatalogRegistry {
    pub fn load() -> Self {
        Self
    }

    pub fn catalog_list(&self) -> Vec<Value> {
        let parsed: Value = serde_json::from_str(xpanel_core::catalog::embedded_manifest_json())
            .unwrap_or_else(|_| json!({ "tools": [] }));
        parsed
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone)]
struct OriginSet {
    public_origin: Option<String>,
    target_origin: Option<String>,
    issuer_origin: Option<String>,
    allowed_origins: Vec<String>,
}

impl OriginSet {
    fn from_config(config: &ApiConfig, entry_point: Option<EntryPoint>) -> Self {
        let (public_origin, target_origin, issuer_origin, allowed_origins) =
            compute_origin_fields(config, entry_point);
        Self {
            public_origin,
            target_origin,
            issuer_origin,
            allowed_origins,
        }
    }
}

#[derive(Debug, Clone)]
struct OriginRegistry {
    xpanel: OriginSet,
    xwhm: OriginSet,
    xmail: OriginSet,
    fallback: OriginSet,
}

impl OriginRegistry {
    fn from_config(config: &ApiConfig, fallback_ep: Option<EntryPoint>) -> Self {
        Self {
            xpanel: OriginSet::from_config(config, Some(EntryPoint::Xpanel)),
            xwhm: OriginSet::from_config(config, Some(EntryPoint::Xwhm)),
            xmail: OriginSet::from_config(config, Some(EntryPoint::Xmail)),
            fallback: OriginSet::from_config(config, fallback_ep),
        }
    }

    fn get(&self, ep: Option<EntryPoint>) -> &OriginSet {
        match ep {
            Some(EntryPoint::Xpanel) => &self.xpanel,
            Some(EntryPoint::Xwhm) => &self.xwhm,
            Some(EntryPoint::Xmail) => &self.xmail,
            None => &self.fallback,
        }
    }
}

fn compute_origin_fields(
    config: &ApiConfig,
    entry_point: Option<EntryPoint>,
) -> (Option<String>, Option<String>, Option<String>, Vec<String>) {
    let public_origin = entry_point
        .and_then(|ep| config.listener_for(ep))
        .and_then(|b| b.public_origin.clone());
    let (target_origin, issuer_origin) = match entry_point {
        Some(EntryPoint::Xwhm) => (
            config
                .listener_for(EntryPoint::Xpanel)
                .and_then(|b| b.public_origin.clone()),
            None,
        ),
        Some(EntryPoint::Xpanel) => (
            config
                .listener_for(EntryPoint::Xmail)
                .and_then(|b| b.public_origin.clone()),
            config
                .listener_for(EntryPoint::Xwhm)
                .and_then(|b| b.public_origin.clone()),
        ),
        Some(EntryPoint::Xmail) => (
            None,
            config
                .listener_for(EntryPoint::Xpanel)
                .and_then(|b| b.public_origin.clone()),
        ),
        None => (None, None),
    };
    let mut allowed_origins = Vec::new();
    if let Some(ref po) = public_origin {
        allowed_origins.push(po.clone());
    } else {
        for b in &config.listeners {
            if let Some(ref o) = b.public_origin {
                allowed_origins.push(o.clone());
            }
        }
    }
    (public_origin, target_origin, issuer_origin, allowed_origins)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthContextResponse {
    pub surface: EntryPoint,
    pub entry_point: EntryPoint,
    pub mfa_mode: String,
    pub offline_mode: bool,
    pub handoff_failed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IngressGateOutcome {
    Allow,
    BasicAuthChallenge,
    ProxyToBackend,
}

#[derive(Clone)]
pub struct AppState {
    pub config: ApiConfig,
    pub entry_point: Option<EntryPoint>,
    pub db: Option<Arc<Db>>,
    pub store: Arc<StateStore>,
    pub agent: Arc<AgentClient>,
    pub hub: Arc<LiveEventHub>,
    pub admission: Arc<LifecycleAdmissionController>,
    pub terminal_tickets: Arc<TerminalTickets>,
    pub terminal_registry: Arc<TerminalRegistry>,
    pub auth_cache: Arc<AuthRuntimeCache>,
    pub gate_cache: Arc<GateRuntimeCache>,
    pub catalog: Arc<CatalogRegistry>,
    server_secret_val: Arc<String>,
    ingress_secret_val: Arc<Option<String>>,
    origins: Arc<OriginRegistry>,
    trusted_proxies_set: Arc<HashSet<String>>,
}

impl AppState {
    pub fn from_parts(
        config: ApiConfig,
        entry_point: Option<EntryPoint>,
        db: Option<Arc<Db>>,
        store: Arc<StateStore>,
        agent: Arc<AgentClient>,
        server_secret: String,
        ingress_secret: Option<String>,
    ) -> Self {
        let origins = Arc::new(OriginRegistry::from_config(&config, entry_point));
        let trusted_proxies_set: HashSet<String> = config
            .trusted_proxy_addresses
            .iter()
            .filter_map(|s| s.trim().parse::<IpAddr>().ok())
            .map(csrf::normalize_ip)
            .collect();
        Self {
            config,
            entry_point,
            db,
            store,
            agent,
            hub: Arc::new(LiveEventHub::new(ws::WS_MAX_HISTORY_LEN)),
            admission: Arc::new(LifecycleAdmissionController::new()),
            terminal_tickets: Arc::new(TerminalTickets::default()),
            terminal_registry: Arc::new(TerminalRegistry::default()),
            auth_cache: Arc::new(AuthRuntimeCache::default()),
            gate_cache: Arc::new(GateRuntimeCache::default()),
            catalog: Arc::new(CatalogRegistry::load()),
            server_secret_val: Arc::new(server_secret),
            ingress_secret_val: Arc::new(ingress_secret),
            origins,
            trusted_proxies_set: Arc::new(trusted_proxies_set),
        }
    }

    pub fn with_entry_point(&self, entry_point: EntryPoint) -> Self {
        Self {
            config: self.config.clone(),
            entry_point: Some(entry_point),
            db: self.db.clone(),
            store: self.store.clone(),
            agent: self.agent.clone(),
            hub: self.hub.clone(),
            admission: self.admission.clone(),
            terminal_tickets: self.terminal_tickets.clone(),
            terminal_registry: self.terminal_registry.clone(),
            auth_cache: self.auth_cache.clone(),
            gate_cache: self.gate_cache.clone(),
            catalog: self.catalog.clone(),
            server_secret_val: self.server_secret_val.clone(),
            ingress_secret_val: self.ingress_secret_val.clone(),
            origins: self.origins.clone(),
            trusted_proxies_set: self.trusted_proxies_set.clone(),
        }
    }

    pub fn with_admission(mut self, admission: Arc<LifecycleAdmissionController>) -> Self {
        self.admission = admission;
        self
    }

    pub fn lifecycle_public_status(&self) -> LifecyclePublicStatus {
        self.admission.public_status()
    }

    pub fn server_secret(&self) -> &str {
        self.server_secret_val.as_str()
    }

    pub fn ingress_secret(&self) -> Option<&str> {
        self.ingress_secret_val.as_deref()
    }

    fn active_origins(&self) -> &OriginSet {
        self.origins.get(self.entry_point())
    }

    pub fn target_origin(&self) -> Option<&str> {
        self.active_origins().target_origin.as_deref()
    }

    pub fn issuer_origin(&self) -> Option<&str> {
        self.active_origins().issuer_origin.as_deref()
    }

    pub fn require_ingress_secret(&self) -> bool {
        self.config.require_ingress_secret || self.ingress_secret_val.is_some()
    }

    pub fn trusted_local_only(&self) -> bool {
        self.config.trusted_local_only
    }

    pub fn allowed_origins_slice(&self) -> &[String] {
        self.active_origins().allowed_origins.as_slice()
    }

    pub fn require_db(&self) -> std::result::Result<Arc<Db>, ApiError> {
        self.db.clone().ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::ServiceUnavailable,
                "operational database is unavailable",
            )
        })
    }

    // ---- Methods expected directly by `routes/mod.rs` & handlers -----------

    pub fn entry_point(&self) -> Option<EntryPoint> {
        LISTENER_ENTRY_POINT
            .try_with(|ep| *ep)
            .ok()
            .or(self.entry_point)
    }

    pub fn public_origin(&self) -> Option<&str> {
        self.active_origins().public_origin.as_deref()
    }

    pub fn mfa_mode(&self) -> &str {
        self.config.mfa_mode.as_str()
    }

    pub fn qualification_mode(&self) -> bool {
        self.config.qualification_mode
    }

    pub fn is_valid_ingress_secret(&self, headers: &HeaderMap) -> bool {
        has_valid_ingress_secret(headers, self.ingress_secret_val.as_deref())
    }

    pub fn is_verified_https(&self, headers: &HeaderMap) -> bool {
        self.is_verified_https_for_request(headers, None, false, false)
    }

    pub fn is_verified_https_with_meta(
        &self,
        headers: &HeaderMap,
        is_tls: bool,
        is_cli_peer: bool,
    ) -> bool {
        self.is_verified_https_for_request(headers, None, is_tls, is_cli_peer)
    }

    pub fn is_verified_https_for_request(
        &self,
        headers: &HeaderMap,
        remote_addr: Option<IpAddr>,
        is_tls: bool,
        is_cli_peer: bool,
    ) -> bool {
        let trusted = self.is_valid_ingress_secret(headers) || self.config.trusted_local_only;
        is_verified_https_raw(
            headers,
            self.ingress_secret(),
            trusted,
            remote_addr,
            &self.trusted_proxies_set,
            is_tls,
            is_cli_peer,
        )
        .unwrap_or(false)
    }

    pub fn use_secure_cookies(&self, headers: &HeaderMap, is_tls: bool, is_cli_peer: bool) -> bool {
        self.config.secure_cookies
            || self.config.require_secure_cookies
            || self.is_verified_https_with_meta(headers, is_tls, is_cli_peer)
    }

    pub fn extract_client_ip(&self, headers: &HeaderMap) -> Option<String> {
        self.extract_client_ip_with_meta(headers, None)
    }

    pub fn extract_client_ip_with_meta(
        &self,
        headers: &HeaderMap,
        remote_addr: Option<IpAddr>,
    ) -> Option<String> {
        let trusted = self.is_valid_ingress_secret(headers)
            || is_trusted_proxy_source(
                headers,
                self.ingress_secret(),
                self.config.trusted_local_only,
                remote_addr,
                &self.trusted_proxies_set,
            )
            .unwrap_or(false);
        extract_client_ip_raw(
            headers,
            self.ingress_secret(),
            trusted,
            remote_addr,
            &self.trusted_proxies_set,
        )
        .ok()
        .flatten()
    }

    pub fn session_limits_sync(&self) -> SessionLimits {
        let Ok(Some(raw)) = self
            .store
            .extended()
            .read_value_if_exists("panel/sign-in-policy.json")
        else {
            return SessionLimits::default();
        };
        let policy = raw.get("policy").unwrap_or(&raw);
        let session_obj = policy.get("session");
        let idle_min = session_obj
            .and_then(|s| s.get("idleMin"))
            .or_else(|| policy.get("idleTimeoutMinutes"))
            .and_then(Value::as_i64)
            .unwrap_or(30)
            .clamp(1, 30);
        let abs_hours = session_obj
            .and_then(|s| s.get("absoluteHours"))
            .or_else(|| policy.get("sessionTimeoutHours"))
            .and_then(Value::as_i64)
            .unwrap_or(24)
            .clamp(1, 24);
        let ip_mode =
            CookieIpMode::from_str_opt(policy.get("cookieIpValidation").and_then(Value::as_str));
        SessionLimits {
            idle_ms: (idle_min * 60_000).min(SESSION_IDLE_TIMEOUT_MS),
            absolute_ms: (abs_hours * 3_600_000).min(SESSION_ABSOLUTE_TIMEOUT_MS),
            ip_mode,
        }
    }

    pub async fn authenticate_request(
        &self,
        headers: &HeaderMap,
        meta: Option<&RequestMeta>,
    ) -> std::result::Result<CallerContext, ApiError> {
        let method = meta
            .and_then(|m| m.method.as_deref())
            .and_then(|s| Method::from_bytes(s.as_bytes()).ok())
            .unwrap_or(Method::GET);
        let path = meta.and_then(|m| m.path.as_deref()).unwrap_or("/api/");
        self.authenticate_with_meta(headers, &method, path, meta)
            .await
    }

    pub async fn authenticate_with_meta(
        &self,
        headers: &HeaderMap,
        method: &Method,
        path: &str,
        meta: Option<&RequestMeta>,
    ) -> std::result::Result<CallerContext, ApiError> {
        let resolved_meta = match meta {
            Some(m) => m.clone(),
            None => RequestMeta {
                remote_addr: self.extract_client_ip(headers).and_then(|s| s.parse().ok()),
                trusted_ingress: self.is_valid_ingress_secret(headers),
                is_tls: self.is_verified_https(headers),
                cli_peer: None,
                method: Some(method.as_str().to_owned()),
                path: Some(path.to_owned()),
            },
        };
        let uri: Uri = path
            .parse()
            .unwrap_or_else(|_| "/api/".parse().expect("static valid URI"));
        self.authenticate_headers(
            headers,
            method,
            &uri,
            &resolved_meta,
            AuthCheckOptions {
                touch_session: true,
                allow_unverified_mfa: false,
                allow_invalid_csrf: false,
            },
        )
        .await
    }

    pub async fn authenticate_allow_unverified_with_meta(
        &self,
        headers: &HeaderMap,
        method: &Method,
        path: &str,
        meta: Option<&RequestMeta>,
    ) -> std::result::Result<CallerContext, ApiError> {
        let resolved_meta = match meta {
            Some(m) => m.clone(),
            None => RequestMeta {
                remote_addr: self.extract_client_ip(headers).and_then(|s| s.parse().ok()),
                trusted_ingress: self.is_valid_ingress_secret(headers),
                is_tls: self.is_verified_https(headers),
                cli_peer: None,
                method: Some(method.as_str().to_owned()),
                path: Some(path.to_owned()),
            },
        };
        let uri: Uri = path
            .parse()
            .unwrap_or_else(|_| "/api/".parse().expect("static valid URI"));
        self.authenticate_headers(
            headers,
            method,
            &uri,
            &resolved_meta,
            AuthCheckOptions {
                touch_session: true,
                allow_unverified_mfa: true,
                allow_invalid_csrf: false,
            },
        )
        .await
    }

    pub async fn authenticate(
        &self,
        headers: &HeaderMap,
        method: &Method,
        path: &str,
    ) -> std::result::Result<CallerContext, ApiError> {
        self.authenticate_with_meta(headers, method, path, None)
            .await
    }

    pub async fn authenticate_allow_unverified(
        &self,
        headers: &HeaderMap,
        method: &Method,
        path: &str,
    ) -> std::result::Result<CallerContext, ApiError> {
        self.authenticate_allow_unverified_with_meta(headers, method, path, None)
            .await
    }

    pub async fn authenticate_headers(
        &self,
        headers: &HeaderMap,
        method: &Method,
        uri: &Uri,
        meta: &RequestMeta,
        opts: AuthCheckOptions,
    ) -> std::result::Result<CallerContext, ApiError> {
        let path = uri.path();
        let entry_point = self.entry_point();
        if let Some(ep) = entry_point
            && !entry_point_allows_api_route(ep, path, method.as_str())
        {
            return Err(ApiError::unchanged(
                ErrorCode::NotFound,
                "route is unavailable on this entry point",
            ));
        }

        // 1. CLI UNIX socket caller (`SO_PEERCRED`).
        if let Some(ref peer) = meta.cli_peer {
            return self.authenticate_cli_peer(peer).await;
        }

        // Enforce Origin / Sec-Fetch-Site on mutating browser cookie requests.
        if self.config.require_origin_header
            && is_mutating_method(method)
            && headers.contains_key(header::COOKIE)
            && validate_origin_and_sec_fetch_site(
                headers,
                uri,
                self.allowed_origins_slice(),
                self.config.require_origin_header,
                true,
                self.use_secure_cookies(headers, meta.is_tls, false),
            )
            .is_err()
        {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "request origin is not permitted",
            ));
        }

        let db = self.require_db()?;
        let client_ip = self.extract_client_ip_with_meta(headers, meta.remote_addr);

        // 2. Bearer API token authentication (isolated from cookies & xMail).
        if let Some(auth_hdr) = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
        {
            let is_basic = auth_hdr.to_ascii_lowercase().starts_with("basic ");
            if !is_basic {
                if entry_point == Some(EntryPoint::Xmail) {
                    return Err(ApiError::unchanged(
                        ErrorCode::Unauthenticated,
                        "API tokens are unavailable on xMail",
                    ));
                }
                if headers.contains_key(header::COOKIE)
                    || !path.starts_with("/api/")
                    || path.starts_with("/api/auth/")
                    || path.starts_with("/api/handoff/")
                    || path.starts_with("/api/security/")
                {
                    return Err(ApiError::unchanged(
                        ErrorCode::Unauthenticated,
                        "bearer credentials cannot be combined with cookies or auth routes",
                    ));
                }
                let raw_tok = auth_hdr
                    .strip_prefix("Bearer ")
                    .or_else(|| auth_hdr.strip_prefix("bearer "))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ApiError::unchanged(
                            ErrorCode::Unauthenticated,
                            "invalid authorization header",
                        )
                    })?;
                let tok_hash = session::sha256_hex(raw_tok);
                let db_c = db.clone();
                let tok = tokio::task::spawn_blocking(move || {
                    find_active_api_token_by_hash(&db_c, &tok_hash, None)
                })
                .await
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "token lookup failed")
                })?
                .map_err(ApiError::from_xpanel)?
                .ok_or_else(|| {
                    ApiError::unchanged(ErrorCode::Unauthenticated, "invalid or expired API token")
                })?;

                if !is_client_ip_allowed(&tok.allowed_ips, client_ip.as_deref()) {
                    return Err(ApiError::unchanged(
                        ErrorCode::Forbidden,
                        "API token is not allowed from this client address",
                    ));
                }

                let db_c2 = db.clone();
                let pid = tok.principal_id.clone();
                let rec = tokio::task::spawn_blocking(move || get_principal(&db_c2, &pid))
                    .await
                    .map_err(|_| {
                        ApiError::unchanged(ErrorCode::ServiceUnavailable, "principal read failed")
                    })?
                    .map_err(ApiError::from_xpanel)?
                    .filter(|p| !p.disabled)
                    .ok_or_else(|| {
                        ApiError::unchanged(ErrorCode::Unauthenticated, "principal unavailable")
                    })?;

                if let Some(ep) = entry_point
                    && !entry_point_admits_principal(ep, rec.kind.as_str(), &rec.username)
                {
                    return Err(ApiError::unchanged(
                        ErrorCode::Forbidden,
                        "principal not permitted on this entry point",
                    ));
                }
                let db_c3 = db.clone();
                let tid = tok.id.clone();
                let ip_c = client_ip.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    record_api_token_use(&db_c3, &tid, ip_c.as_deref())
                })
                .await;

                return Ok(CallerContext {
                    principal: principal_from_parts(
                        rec.kind.as_str(),
                        &rec.id,
                        &rec.username,
                        rec.account_id.as_deref(),
                    )?,
                    team: None,
                    session_id: None,
                    api_token_id: Some(tok.id),
                    scopes: tok.scopes,
                    mfa_verified: true,
                    force_password_change: rec.force_password_change,
                    totp_enabled: rec.totp_enabled,
                    is_mailbox: false,
                    mailbox: None,
                    impersonator: None,
                    cli_peer: false,
                });
            }
        }

        // 3. Session cookie authentication (Principal session, Mailbox session, or Team session).
        let secure_cookies = self.use_secure_cookies(headers, meta.is_tls, meta.cli_peer.is_some());
        let session_token =
            extract_session_token_from_headers_with_secure(headers, entry_point, secure_cookies)
                .ok_or_else(|| {
                    ApiError::unchanged(ErrorCode::Unauthenticated, "authentication required")
                })?;
        let token_hash = session_token_hash(&session_token, entry_point);
        let limits = self.session_limits_sync();

        let db_c = db.clone();
        let th_c = token_hash.clone();
        let maybe_sess = tokio::task::spawn_blocking(move || {
            find_active_session_by_token_hash(&db_c, &th_c, None)
        })
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "session lookup failed"))?
        .map_err(ApiError::from_xpanel)?;

        if let Some(sess) = maybe_sess {
            let now = session::now_ms();
            let created_ms = parse_iso_ms(&sess.created_at).unwrap_or(0);
            let last_seen_ms = parse_iso_ms(&sess.last_seen_at).unwrap_or(0);
            if session_expired(created_ms, last_seen_ms, now, Some(&limits)) {
                return Err(ApiError::unchanged(
                    ErrorCode::Unauthenticated,
                    "session expired",
                ));
            }
            if !session_address_admitted(limits.ip_mode, sess.ip.as_deref(), client_ip.as_deref()) {
                return Err(ApiError::unchanged(
                    ErrorCode::Unauthenticated,
                    "session address changed",
                ));
            }

            let db_p = db.clone();
            let pid_p = sess.principal_id.clone();
            let rec = tokio::task::spawn_blocking(move || get_principal(&db_p, &pid_p))
                .await
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "principal read failed")
                })?
                .map_err(ApiError::from_xpanel)?
                .filter(|p| !p.disabled)
                .ok_or_else(|| {
                    ApiError::unchanged(ErrorCode::Unauthenticated, "principal unavailable")
                })?;

            if let Some(ep) = entry_point
                && !entry_point_admits_principal(ep, rec.kind.as_str(), &rec.username)
            {
                return Err(ApiError::unchanged(
                    ErrorCode::Forbidden,
                    "principal not permitted on this entry point",
                ));
            }

            let impersonator = if let Some(ref imp_pid) = sess.impersonator_principal_id {
                let imp_login = sess.impersonator_login.clone().unwrap_or_default();
                let holds =
                    verify_live_impersonation_authority(self, &db, imp_pid, &imp_login, &rec).await;
                if !holds {
                    let db_r = db.clone();
                    let sid_r = sess.id.clone();
                    let _ =
                        tokio::task::spawn_blocking(move || revoke_session(&db_r, &sid_r)).await;
                    return Err(ApiError::unchanged(
                        ErrorCode::Unauthenticated,
                        "impersonation authority revoked",
                    ));
                }
                if is_temporary_login(Some(&imp_login)) {
                    let _ = temporary_login_active(self, &imp_login).await;
                    let method_str = method.as_str();
                    let blocked = method_str != "GET"
                        && method_str != "HEAD"
                        && method_str != "OPTIONS"
                        && path != "/api/auth/logout";
                    let sensitive = path.starts_with("/api/server/panel-access")
                        || path.starts_with("/api/server/sec/panel-access")
                        || path.contains("/download")
                        || path.contains("/export")
                        || path.contains("/raw")
                        || path.contains("/dump")
                        || path.contains("/credentials")
                        || path.contains("/ssh-key")
                        || path.contains("/root-password")
                        || path.contains("/ssl/keys/");
                    if blocked || sensitive {
                        return Err(ApiError::unchanged(
                            ErrorCode::Forbidden,
                            "a temporary session cannot perform this operation",
                        ));
                    }
                }
                Some(ImpersonatorInfo {
                    login: imp_login,
                    target: Some(rec.username.clone()),
                })
            } else {
                None
            };

            let db_mb = db.clone();
            let sid_mb = sess.id.clone();
            let mbx_rec = tokio::task::spawn_blocking(move || get_mailbox_session(&db_mb, &sid_mb))
                .await
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "mailbox lookup failed")
                })?
                .map_err(ApiError::from_xpanel)?;

            let is_mailbox = mbx_rec.is_some() || is_mailbox_principal_username(&rec.username);
            let mailbox = mbx_rec.map(|m| m.mailbox);

            if opts.touch_session {
                let db_t = db.clone();
                let sid_t = sess.id.clone();
                let _ =
                    tokio::task::spawn_blocking(move || touch_session(&db_t, &sid_t, None)).await;
            }

            validate_csrf_if_needed(
                method,
                Some(&session_token),
                headers,
                self.server_secret(),
                entry_point,
                opts,
            )?;

            let mfa_satisfied = self.mfa_mode() == "disabled"
                || !rec.totp_enabled
                || (rec.totp_secret_enc.is_some() && sess.mfa_verified);

            let caller = CallerContext {
                principal: principal_from_parts(
                    rec.kind.as_str(),
                    &rec.id,
                    &rec.username,
                    rec.account_id.as_deref(),
                )?,
                team: None,
                session_id: Some(sess.id),
                api_token_id: None,
                scopes: if mfa_satisfied {
                    vec!["*".to_owned()]
                } else {
                    vec!["mfa:verify".to_owned()]
                },
                mfa_verified: mfa_satisfied,
                force_password_change: rec.force_password_change,
                totp_enabled: rec.totp_enabled,
                is_mailbox,
                mailbox,
                impersonator,
                cli_peer: false,
            };

            if !opts.allow_unverified_mfa && mfa_gate_blocks_route(&caller, method, path) {
                return Err(ApiError::unchanged(
                    ErrorCode::Forbidden,
                    "two-factor authentication verification required",
                ));
            }
            if force_password_change_blocks_route(&caller, method, path) {
                return Err(ApiError::unchanged(
                    ErrorCode::Forbidden,
                    "password change is required before continuing",
                ));
            }
            if caller.is_mailbox
                && path.starts_with("/api/")
                && !is_mailbox_route_allowed(path, method.as_str())
            {
                return Err(ApiError::unchanged(
                    ErrorCode::Forbidden,
                    "mailbox principals are confined to webmail and mailbox filter operations",
                ));
            }
            if impersonation_forbids_route(&caller, method, path) {
                return Err(ApiError::unchanged(
                    ErrorCode::Forbidden,
                    "impersonated sessions cannot perform this account security action",
                ));
            }
            return Ok(caller);
        }

        // 4. Fallback: Team session on xPanel.
        if entry_point.is_some() && entry_point != Some(EntryPoint::Xpanel) {
            return Err(ApiError::unchanged(
                ErrorCode::Unauthenticated,
                "authentication required",
            ));
        }
        let db_ts = db.clone();
        let th_ts = token_hash.clone();
        let team_sess =
            tokio::task::spawn_blocking(move || find_active_team_session(&db_ts, &th_ts, None))
                .await
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "team session lookup failed")
                })?
                .map_err(ApiError::from_xpanel)?
                .ok_or_else(|| {
                    ApiError::unchanged(ErrorCode::Unauthenticated, "authentication required")
                })?;

        let now = session::now_ms();
        let created_ms = parse_iso_ms(&team_sess.created_at).unwrap_or(0);
        let last_seen_ms = parse_iso_ms(&team_sess.last_seen_at).unwrap_or(0);
        if session_expired(created_ms, last_seen_ms, now, Some(&limits))
            || !session_address_admitted(
                limits.ip_mode,
                team_sess.ip.as_deref(),
                client_ip.as_deref(),
            )
        {
            return Err(ApiError::unchanged(
                ErrorCode::Unauthenticated,
                "team session expired or address mismatch",
            ));
        }

        let store_c = self.store.clone();
        let aid = team_sess.account_id.clone();
        let mid = team_sess.member_id.clone();
        let team_file = tokio::task::spawn_blocking(move || store_c.get_account_team(&aid))
            .await
            .map_err(|_| {
                ApiError::unchanged(ErrorCode::ServiceUnavailable, "team store read failed")
            })?
            .map_err(ApiError::from_xpanel)?;

        let member = team_file
            .members
            .into_iter()
            .find(|m| m.id == mid && m.status == TeamMemberStatus::Active)
            .ok_or_else(|| {
                ApiError::unchanged(ErrorCode::Unauthenticated, "team member no longer active")
            })?;

        let db_op = db.clone();
        let owner_pid = team_sess.owner_principal_id.clone();
        let owner = tokio::task::spawn_blocking(move || get_principal(&db_op, &owner_pid))
            .await
            .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "owner lookup failed"))?
            .map_err(ApiError::from_xpanel)?
            .filter(|p| !p.disabled && !p.force_password_change && p.kind == PrincipalKind::User)
            .ok_or_else(|| {
                ApiError::unchanged(ErrorCode::Unauthenticated, "account owner unavailable")
            })?;

        let team = TeamPrincipal {
            kind: "team".to_owned(),
            id: team_sess.member_id.clone(),
            username: member.username.clone(),
            login: team_sess.login.clone(),
            account_id: team_sess.account_id.clone(),
            roles: member.roles,
        };
        if path.starts_with("/api/") {
            assert_team_request_allowed(&team, path, method.as_str())?;
        }
        validate_csrf_if_needed(
            method,
            Some(&session_token),
            headers,
            self.server_secret(),
            entry_point,
            opts,
        )?;
        if opts.touch_session {
            let db_t = db.clone();
            let tsid = team_sess.id.clone();
            let _ =
                tokio::task::spawn_blocking(move || touch_team_session(&db_t, &tsid, None)).await;
        }

        Ok(CallerContext {
            principal: principal_from_parts(
                owner.kind.as_str(),
                &owner.id,
                &owner.username,
                owner.account_id.as_deref(),
            )?,
            team: Some(team),
            session_id: Some(team_sess.id),
            api_token_id: None,
            scopes: vec!["*".to_owned()],
            mfa_verified: true,
            force_password_change: false,
            totp_enabled: false,
            is_mailbox: false,
            mailbox: None,
            impersonator: None,
            cli_peer: false,
        })
    }

    async fn authenticate_cli_peer(
        &self,
        peer: &cli_socket::CliPeer,
    ) -> std::result::Result<CallerContext, ApiError> {
        let ep = self.entry_point().ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::Forbidden,
                "the command-line API is unavailable on this entry point",
            )
        })?;
        if !matches!(ep, EntryPoint::Xpanel | EntryPoint::Xwhm) {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "the command-line API is unavailable on this entry point",
            ));
        }

        let db = self.require_db()?;
        let as_root = peer.uid == 0;
        let rec = match ep {
            EntryPoint::Xpanel => {
                let store = self.store.clone();
                let accounts =
                    tokio::task::spawn_blocking(move || store.list_stored_accounts(None))
                        .await
                        .map_err(|_| {
                            ApiError::unchanged(ErrorCode::ServiceUnavailable, "store read failed")
                        })?
                        .map_err(ApiError::from_xpanel)?;

                let account = if as_root {
                    let Some(ref act_as) = peer.act_as else {
                        return Err(ApiError::unchanged(
                            ErrorCode::Forbidden,
                            "root must name the account with --user",
                        ));
                    };
                    if act_as.kind != cli_socket::CliActAsKind::User {
                        return Err(ApiError::unchanged(
                            ErrorCode::Forbidden,
                            "root must name the account with --user",
                        ));
                    }
                    accounts
                        .into_iter()
                        .find(|a| a.username == act_as.name)
                        .ok_or_else(|| {
                            ApiError::unchanged(ErrorCode::NotFound, "account not found")
                        })?
                } else {
                    let matched = accounts
                        .into_iter()
                        .find(|a| a.uid == peer.uid)
                        .ok_or_else(|| {
                            ApiError::unchanged(
                                ErrorCode::Unauthenticated,
                                "this system user is not a hosting account",
                            )
                        })?;
                    if let Some(ref act_as) = peer.act_as
                        && (act_as.kind != cli_socket::CliActAsKind::User
                            || act_as.name != matched.username)
                    {
                        return Err(ApiError::unchanged(
                            ErrorCode::Forbidden,
                            "--user and --reseller are available only to root",
                        ));
                    }
                    matched
                };

                let db_u = db.clone();
                let uname = account.username.clone();
                let user_rec =
                    tokio::task::spawn_blocking(move || find_principal_by_username(&db_u, &uname))
                        .await
                        .map_err(|_| {
                            ApiError::unchanged(
                                ErrorCode::ServiceUnavailable,
                                "principal lookup failed",
                            )
                        })?
                        .map_err(ApiError::from_xpanel)?
                        .filter(|p| !p.disabled && p.kind == PrincipalKind::User)
                        .ok_or_else(|| {
                            ApiError::unchanged(
                                ErrorCode::Unauthenticated,
                                "the requested identity is unavailable",
                            )
                        })?;

                if user_rec.account_id.as_deref() != Some(account.id.as_str()) {
                    return Err(ApiError::unchanged(
                        ErrorCode::Unauthenticated,
                        "the requested identity is unavailable",
                    ));
                }

                let check_ctx = CallerContext {
                    principal: principal_from_parts(
                        user_rec.kind.as_str(),
                        &user_rec.id,
                        &user_rec.username,
                        user_rec.account_id.as_deref(),
                    )?,
                    team: None,
                    session_id: None,
                    api_token_id: None,
                    scopes: vec!["*".to_owned()],
                    mfa_verified: true,
                    force_password_change: false,
                    totp_enabled: user_rec.totp_enabled,
                    is_mailbox: false,
                    mailbox: None,
                    impersonator: None,
                    cli_peer: true,
                };
                let core_account = Account::from(&account);
                self.assert_account_features(&check_ctx, &core_account, &["command-line-api"])
                    .await?;
                user_rec
            }
            EntryPoint::Xwhm => {
                if !as_root {
                    return Err(ApiError::unchanged(
                        ErrorCode::Forbidden,
                        "xwhmapi is available only to root",
                    ));
                }
                if let Some(ref act_as) = peer.act_as {
                    if act_as.kind != cli_socket::CliActAsKind::Reseller {
                        return Err(ApiError::unchanged(
                            ErrorCode::Forbidden,
                            "xwhmapi acts as root or as a reseller named with --reseller",
                        ));
                    }
                    let db_r = db.clone();
                    let rname = act_as.name.clone();
                    tokio::task::spawn_blocking(move || find_principal_by_username(&db_r, &rname))
                        .await
                        .map_err(|_| {
                            ApiError::unchanged(
                                ErrorCode::ServiceUnavailable,
                                "principal read failed",
                            )
                        })?
                        .map_err(ApiError::from_xpanel)?
                        .filter(|p| !p.disabled && p.kind == PrincipalKind::Reseller)
                        .ok_or_else(|| {
                            ApiError::unchanged(
                                ErrorCode::Unauthenticated,
                                "the requested identity is unavailable",
                            )
                        })?
                } else {
                    let db_r = db.clone();
                    tokio::task::spawn_blocking(move || find_principal_by_username(&db_r, "root"))
                        .await
                        .map_err(|_| {
                            ApiError::unchanged(
                                ErrorCode::ServiceUnavailable,
                                "principal read failed",
                            )
                        })?
                        .map_err(ApiError::from_xpanel)?
                        .filter(|p| !p.disabled && p.kind == PrincipalKind::Root)
                        .ok_or_else(|| {
                            ApiError::unchanged(
                                ErrorCode::Unauthenticated,
                                "the requested identity is unavailable",
                            )
                        })?
                }
            }
            EntryPoint::Xmail => unreachable!(),
        };

        if !entry_point_admits_principal(ep, rec.kind.as_str(), &rec.username) {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "this identity cannot use this command",
            ));
        }

        let impersonator = if as_root && rec.kind != PrincipalKind::Root {
            let db_root = db.clone();
            let root_rec =
                tokio::task::spawn_blocking(move || find_principal_by_username(&db_root, "root"))
                    .await
                    .map_err(|_| {
                        ApiError::unchanged(ErrorCode::ServiceUnavailable, "principal read failed")
                    })?
                    .map_err(ApiError::from_xpanel)?
                    .filter(|p| !p.disabled && p.kind == PrincipalKind::Root)
                    .ok_or_else(|| {
                        ApiError::unchanged(
                            ErrorCode::Unauthenticated,
                            "the requested identity is unavailable",
                        )
                    })?;
            let _root_id = root_rec.id;
            let cmd = config::cli_command_for(ep).unwrap_or("xuapi");
            Some(ImpersonatorInfo {
                login: format!("root via {cmd}"),
                target: Some(rec.username.clone()),
            })
        } else {
            None
        };

        Ok(CallerContext {
            principal: principal_from_parts(
                rec.kind.as_str(),
                &rec.id,
                &rec.username,
                rec.account_id.as_deref(),
            )?,
            team: None,
            session_id: None,
            api_token_id: None,
            scopes: vec!["*".to_owned()],
            mfa_verified: true,
            force_password_change: false,
            totp_enabled: rec.totp_enabled,
            is_mailbox: false,
            mailbox: None,
            impersonator,
            cli_peer: true,
        })
    }

    pub async fn read_account_by_id(
        &self,
        account_id: &str,
    ) -> std::result::Result<Option<Account>, ApiError> {
        let store = self.store.clone();
        let aid = account_id.to_owned();
        let maybe = tokio::task::spawn_blocking(move || store.get_account_by_id(&aid))
            .await
            .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "account read failed"))?
            .map_err(ApiError::from_xpanel)?;
        Ok(maybe.as_ref().map(Account::from))
    }

    pub async fn list_reseller_active_account_ids(
        &self,
        reseller_id: &str,
    ) -> std::result::Result<Vec<String>, ApiError> {
        let store = self.store.clone();
        let rid = reseller_id.to_owned();
        tokio::task::spawn_blocking(move || {
            let all = store.list_stored_accounts(None)?;
            Ok::<_, XpanelError>(
                all.into_iter()
                    .filter(|a| {
                        a.owner_id.as_deref() == Some(rid.as_str())
                            && a.status == AccountStatus::Active
                    })
                    .map(|a| a.id)
                    .collect(),
            )
        })
        .await
        .map_err(|_| {
            ApiError::unchanged(ErrorCode::ServiceUnavailable, "reseller accounts failed")
        })?
        .map_err(ApiError::from_xpanel)
    }

    pub async fn find_service_user_by_login(
        &self,
        login: &str,
    ) -> std::result::Result<Option<StoredServiceUser>, ApiError> {
        let store = self.store.clone();
        let l = login.to_owned();
        tokio::task::spawn_blocking(move || store.get_service_user_by_login(&l))
            .await
            .map_err(|_| {
                ApiError::unchanged(ErrorCode::ServiceUnavailable, "service user lookup failed")
            })?
            .map_err(ApiError::from_xpanel)
    }

    pub async fn find_team_member_by_login(
        &self,
        member_user: &str,
        domain: &str,
    ) -> std::result::Result<Option<(String, String, String)>, ApiError> {
        let store = self.store.clone();
        let mu = member_user.to_ascii_lowercase();
        let dom = domain.to_ascii_lowercase();
        tokio::task::spawn_blocking(move || {
            let accounts = store.list_stored_accounts(None)?;
            let Some(acct) = accounts
                .into_iter()
                .find(|a| a.primary_domain.eq_ignore_ascii_case(&dom))
            else {
                return Ok::<_, XpanelError>(None);
            };
            let tf = store.get_account_team(&acct.id)?;
            let Some(member) = tf.members.into_iter().find(|m| {
                m.status == TeamMemberStatus::Active && m.username.eq_ignore_ascii_case(&mu)
            }) else {
                return Ok(None);
            };
            Ok(Some((acct.id, member.id, acct.username)))
        })
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "team lookup failed"))?
        .map_err(ApiError::from_xpanel)
    }

    pub async fn assert_root(
        &self,
        caller: &CallerContext,
        _action: &str,
    ) -> std::result::Result<(), ApiError> {
        if !caller.is_root() || caller.team.is_some() || caller.is_mailbox {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "root role is required for this operation",
            ));
        }
        Ok(())
    }

    pub async fn assert_can_access_account(
        &self,
        caller: &CallerContext,
        account_ref: &str,
        action: &str,
        allow_user_self: bool,
    ) -> std::result::Result<Account, ApiError> {
        if caller.is_mailbox {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "mailbox principals cannot access hosting account administration",
            ));
        }
        let store = self.store.clone();
        let aref = account_ref.to_owned();
        let stored = tokio::task::spawn_blocking(move || {
            if routes::is_canonical_uuid(&aref) {
                store.get_account_by_id(&aref)
            } else {
                store.get_account(&aref)
            }
        })
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "account lookup failed"))?
        .map_err(ApiError::from_xpanel)?
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "account not found"))?;
        let acct = Account::from(&stored);

        match &caller.principal {
            Principal::Root { .. } => {}
            Principal::Reseller { id, .. } => {
                if acct.owner_id.as_deref() != Some(id.as_str()) {
                    return Err(ApiError::unchanged(
                        ErrorCode::Forbidden,
                        "account does not belong to this reseller",
                    ));
                }
            }
            Principal::User { account_id, .. } => {
                if account_id != &acct.id {
                    return Err(ApiError::unchanged(
                        ErrorCode::Forbidden,
                        "account access denied",
                    ));
                }
                if !allow_user_self {
                    return Err(ApiError::unchanged(
                        ErrorCode::Forbidden,
                        "hosting administrator permission is required",
                    ));
                }
            }
        }
        if !caller.is_root()
            && !action.starts_with("account.")
            && acct.status != AccountStatus::Active
        {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "hosting account is suspended or terminating",
            ));
        }
        Ok(acct)
    }

    pub async fn assert_account_features(
        &self,
        caller: &CallerContext,
        account: &Account,
        tool_ids: &[&str],
    ) -> std::result::Result<(), ApiError> {
        if tool_ids.is_empty() || caller.is_root() {
            return Ok(());
        }
        let store = self.store.clone();
        let plan_id = account.plan_id.clone();
        let fl_disabled = tokio::task::spawn_blocking(move || {
            let plan = store.get_plan(&plan_id)?;
            let Some(p) = plan else {
                return Ok::<_, XpanelError>(None);
            };
            let fl = store.get_feature_list(&p.feature_list_id)?;
            Ok(fl.map(|f| f.disabled))
        })
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "feature check failed"))?
        .map_err(ApiError::from_xpanel)?
        .ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::Forbidden,
                "account feature policy is unavailable",
            )
        })?;

        for id in tool_ids {
            if fl_disabled.iter().any(|d| d == id) {
                return Err(ApiError::unchanged(
                    ErrorCode::Forbidden,
                    "this feature is disabled by the account plan",
                ));
            }
        }
        Ok(())
    }

    pub async fn authorize_mailbox(
        &self,
        caller: &CallerContext,
        tool_ids: &[&str],
    ) -> std::result::Result<MailboxContext, ApiError> {
        if !caller.is_mailbox {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "mailbox principal binding is required",
            ));
        }
        let mbx_login = caller.mailbox.as_deref().ok_or_else(|| {
            ApiError::unchanged(ErrorCode::Forbidden, "mailbox binding is unavailable")
        })?;
        let su = self
            .find_service_user_by_login(mbx_login)
            .await?
            .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "mailbox not found"))?;
        if !su.services.email {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "mailbox service user email capability is disabled",
            ));
        }
        let acct = self
            .read_account_by_id(&su.account_id)
            .await?
            .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "mailbox not found"))?;
        let mut required: Vec<&str> = vec!["email-accounts"];
        required.extend_from_slice(tool_ids);
        self.assert_account_features(caller, &acct, &required)
            .await?;
        build_mailbox_context(su.login.to_ascii_lowercase(), su.id, acct)
    }

    pub async fn read_state_json(
        &self,
        rel_path: &str,
    ) -> std::result::Result<Option<Value>, ApiError> {
        let store = self.store.clone();
        let rel = rel_path.to_owned();
        tokio::task::spawn_blocking(move || store.read_json_value(&rel))
            .await
            .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "state read failed"))?
            .map_err(ApiError::from_xpanel)
    }

    pub async fn write_state_json(
        &self,
        rel_path: &str,
        value: &Value,
    ) -> std::result::Result<(), ApiError> {
        let store = self.store.clone();
        let rel = rel_path.to_owned();
        let val = value.clone();
        tokio::task::spawn_blocking(move || {
            store.write_json(&rel, &val, 0o640, &MutationOptions::default())?;
            Ok::<(), XpanelError>(())
        })
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "state write failed"))?
        .map_err(ApiError::from_xpanel)
    }

    pub async fn store_read(
        &self,
        op: &str,
        params: Value,
    ) -> std::result::Result<Value, ApiError> {
        if op == "catalog.visible" {
            return self.handle_catalog_visible(params).await;
        }
        if op == "lifecycle.status" || op == "server.upgrade.public_status" {
            let adm = self.admission.clone();
            let status = tokio::task::spawn_blocking(move || adm.public_status())
                .await
                .map_err(|_| {
                    ApiError::unchanged(
                        ErrorCode::ServiceUnavailable,
                        "lifecycle status read failed",
                    )
                })?;
            return Ok(serde_json::to_value(status).unwrap_or(Value::Null));
        }
        if op == "server.sec.dispatch" {
            let path = params.get("path").and_then(Value::as_str).unwrap_or("");
            if path == "sign-in/lockouts" {
                let db = self.db.clone();
                let entries = if let Some(db) = db {
                    tokio::task::spawn_blocking(move || {
                        xpanel_db::repos::lockouts::list_lockouts(&db, None)
                    })
                    .await
                    .map_err(|_| {
                        ApiError::unchanged(ErrorCode::ServiceUnavailable, "lockout read failed")
                    })?
                    .map_err(ApiError::from_xpanel)?
                } else {
                    Vec::new()
                };
                return Ok(json!({
                    "at": now_iso_utc(),
                    "truncated": false,
                    "lockouts": entries,
                }));
            }
            if path == "external-auth" {
                let store = self.store.clone();
                let db = self.db.clone();
                return tokio::task::spawn_blocking(move || {
                    let auth = store.get_external_auth()?;
                    let identities = match db {
                        Some(db) => xpanel_db::repos::identity_factors::list_external_identities(
                            &db,
                            &xpanel_db::repos::identity_factors::ExternalIdentityFilter::All,
                        )?,
                        None => Vec::new(),
                    };
                    Ok(build_external_auth_response(&auth, &identities))
                })
                .await
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "external auth read failed")
                })?
                .map_err(ApiError::from_xpanel);
            }
        }
        let store = self.store.clone();
        let op_owned = op.to_owned();
        let aid_for_team = if op == "team.list" {
            params
                .get("accountId")
                .and_then(Value::as_str)
                .map(str::to_owned)
        } else {
            None
        };
        let out =
            tokio::task::spawn_blocking(move || dispatch_store_read(&store, &op_owned, &params))
                .await
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "store read worker failed")
                })?
                .map_err(ApiError::from_xpanel)?;
        if let Some(aid) = aid_for_team {
            return Ok(self.enrich_team_response(&aid, out).await);
        }
        Ok(out)
    }

    async fn enrich_team_response(&self, account_id: &str, mut res: Value) -> Value {
        let store = self.store.clone();
        let db = self.db.clone();
        let catalog_items = self.catalog.catalog_list();
        let aid = account_id.to_owned();
        tokio::task::spawn_blocking(move || {
            let db_available = db.is_some();
            let creds: std::collections::HashMap<String, TeamCredential> = db
                .as_ref()
                .and_then(|d| list_team_credentials(d, &aid).ok())
                .unwrap_or_default()
                .into_iter()
                .map(|c| (c.member_id.clone(), c))
                .collect();
            let now = crate::session::now_ms();
            let enrich_member = |m: &mut Value| {
                let Some(obj) = m.as_object_mut() else {
                    return;
                };
                let mid = obj
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let status = obj
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("active");
                let expired = obj
                    .get("expiresAt")
                    .and_then(Value::as_str)
                    .and_then(crate::session::parse_iso_ms)
                    .is_some_and(|ms| ms <= now);
                let phase = if status == "suspended" {
                    "suspended"
                } else if expired {
                    "expired"
                } else {
                    "active"
                };
                let roles: Vec<TeamRole> = obj
                    .get("roles")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                let tool_count = catalog_items
                    .iter()
                    .filter(|t| {
                        let id = t.get("id").and_then(Value::as_str).unwrap_or("");
                        let grp = t.get("groupId").and_then(Value::as_str);
                        let surface = t.get("surface").and_then(Value::as_str).unwrap_or("");
                        let root_only = t.get("rootOnly").and_then(Value::as_bool).unwrap_or(false);
                        surface == "xpanel" && !root_only && team_roles_allow_tool(&roles, id, grp)
                    })
                    .count();
                let sign_in = match creds.get(&mid) {
                    Some(c) => {
                        let valid_link = c.link_expires_at.as_deref().filter(|exp| {
                            crate::session::parse_iso_ms(exp).is_some_and(|ms| ms > now)
                        });
                        json!({
                            "password": if c.password_hash.is_some() { "set" } else { "not-set" },
                            "linkExpiresAt": valid_link,
                            "lastLoginAt": c.last_login_at,
                        })
                    }
                    None => json!({
                        "password": "not-set",
                        "linkExpiresAt": Value::Null,
                        "lastLoginAt": Value::Null,
                    }),
                };
                obj.insert("phase".to_owned(), Value::String(phase.to_owned()));
                obj.insert("toolCount".to_owned(), json!(tool_count));
                obj.insert("signIn".to_owned(), sign_in);
            };
            if let Some(member) = res.get_mut("member") {
                enrich_member(member);
            }
            let member_count =
                if let Some(arr) = res.get_mut("members").and_then(Value::as_array_mut) {
                    for m in arr.iter_mut() {
                        enrich_member(m);
                    }
                    arr.len()
                } else {
                    0
                };
            let acct_info = store.get_account_by_id(&aid).ok().flatten();
            if let Some(obj) = res.as_object_mut() {
                if !obj.contains_key("state") {
                    obj.insert(
                        "state".to_owned(),
                        Value::String(
                            if member_count == 0 {
                                "default"
                            } else {
                                "configured"
                            }
                            .to_owned(),
                        ),
                    );
                }
                if let Some(acc) = acct_info
                    && !obj.contains_key("account")
                {
                    obj.insert(
                        "account".to_owned(),
                        json!({
                            "id": acc.id,
                            "username": acc.username,
                            "primaryDomain": acc.primary_domain,
                        }),
                    );
                }
                obj.insert("signIn".to_owned(), json!({ "available": db_available }));
                obj.insert(
                    "limits".to_owned(),
                    json!({
                        "roleHolders": 7,
                        "members": 7,
                        "roleHoldersUsed": member_count,
                    }),
                );
            }
            res
        })
        .await
        .unwrap_or_else(|_| json!({}))
    }

    async fn handle_catalog_visible(&self, params: Value) -> std::result::Result<Value, ApiError> {
        let Some(caller_val) = params.get("caller") else {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "caller context is required",
            ));
        };
        let Ok(caller) = serde_json::from_value::<CallerContext>(caller_val.clone()) else {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "caller context is required",
            ));
        };
        if caller.is_mailbox {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "mailbox principals cannot read panel catalog",
            ));
        }
        let mut items = self.catalog.catalog_list();

        if let Some(ref team) = caller.team {
            items.retain(|t| {
                let id = t.get("id").and_then(Value::as_str).unwrap_or("");
                let grp = t.get("groupId").and_then(Value::as_str);
                let surface = t.get("surface").and_then(Value::as_str).unwrap_or("");
                let root_only = t.get("rootOnly").and_then(Value::as_bool).unwrap_or(false);
                surface == "xpanel" && !root_only && team_roles_allow_tool(&team.roles, id, grp)
            });
        } else if let Some(ep) = self.entry_point() {
            let want_surface = entry_point_name(ep);
            items.retain(|t| t.get("surface").and_then(Value::as_str) == Some(want_surface));
        }

        if let Some(aid) = caller.account_id().map(str::to_owned) {
            let store = self.store.clone();
            let disabled_set: HashSet<String> = tokio::task::spawn_blocking(move || {
                let mut disabled = HashSet::new();
                if let Ok(Some(acc)) = store.get_account_by_id(&aid)
                    && let Ok(Some(plan)) = store.get_plan(&acc.plan_id)
                    && let Ok(Some(fl)) = store.get_feature_list(&plan.feature_list_id)
                {
                    disabled.extend(fl.disabled);
                }
                disabled
            })
            .await
            .unwrap_or_default();
            if !disabled_set.is_empty() {
                items.retain(|t| {
                    let id = t.get("id").and_then(Value::as_str).unwrap_or("");
                    !disabled_set.contains(id)
                });
            }
        } else if caller.is_reseller() {
            items.retain(|t| !t.get("rootOnly").and_then(Value::as_bool).unwrap_or(false));
        }

        Ok(json!({ "tools": items }))
    }

    pub async fn store_mutate(
        &self,
        caller: &CallerContext,
        op: &str,
        params: Value,
    ) -> std::result::Result<Value, ApiError> {
        if op == "server.mail_maintenance.jobs.create" {
            let body = params.get("body").unwrap_or(&params);
            let operation = req_str_param(body, "operation", "operation is required")
                .map_err(ApiError::from_xpanel)?;
            if !matches!(operation, "quota-recalc" | "resync" | "index") {
                return Err(ApiError::unchanged(
                    ErrorCode::Validation,
                    "operation must be quota-recalc, resync, or index",
                ));
            }
            let raw_mailboxes =
                body.get("mailboxes")
                    .and_then(Value::as_array)
                    .ok_or_else(|| {
                        ApiError::unchanged(
                            ErrorCode::Validation,
                            "1..=32 distinct mailbox logins are required",
                        )
                    })?;
            if raw_mailboxes.is_empty() || raw_mailboxes.len() > 32 {
                return Err(ApiError::unchanged(
                    ErrorCode::Validation,
                    "1..=32 distinct mailbox logins are required",
                ));
            }
            let mut mailboxes = Vec::with_capacity(raw_mailboxes.len());
            let mut seen = HashSet::new();
            for item in raw_mailboxes {
                let mbx = item
                    .as_str()
                    .map(str::trim)
                    .filter(|s| {
                        !s.is_empty()
                            && s.len() <= 254
                            && s.contains('@')
                            && !s.chars().any(char::is_control)
                    })
                    .ok_or_else(|| {
                        ApiError::unchanged(ErrorCode::Validation, "invalid mailbox login")
                    })?;
                if !seen.insert(mbx.to_ascii_lowercase()) {
                    return Err(ApiError::unchanged(
                        ErrorCode::Validation,
                        "duplicate mailbox logins are not permitted",
                    ));
                }
                mailboxes.push(mbx.to_owned());
            }

            let db = self.require_db()?;
            let kind = format!("mail.maintenance.{operation}");
            let mut detail_map = BTreeMap::new();
            detail_map.insert("operation".to_owned(), Value::String(operation.to_owned()));
            detail_map.insert(
                "mailboxes".to_owned(),
                Value::Array(mailboxes.iter().cloned().map(Value::String).collect()),
            );
            let input = EnqueueDurableJobInput {
                id: None,
                kind,
                account_id: None,
                actor: caller.username().to_owned(),
                summary: Some(format!(
                    "Mail maintenance {operation} ({} mailbox(es))",
                    mailboxes.len()
                )),
                detail: detail_map,
                log_path: None,
                idempotency_key: None,
                request_fingerprint: None,
                target_revision: None,
                max_attempts: Some(1),
            };
            let created = tokio::task::spawn_blocking(move || create_job(&db, &input))
                .await
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "job worker failed")
                })?
                .map_err(ApiError::from_xpanel)?;

            let _ = self
                .emit_audit(
                    NewAuditEntry {
                        actor: caller.username().to_owned(),
                        action: format!("server.mail_maintenance.{}", operation.replace('-', "_")),
                        target: if mailboxes.len() == 1 {
                            format!("mailbox:{}", mailboxes[0])
                        } else {
                            format!("mailboxes:{}", mailboxes.len())
                        },
                        detail: BTreeMap::from([
                            ("jobId".to_owned(), Value::String(created.id.clone())),
                            ("mailboxes".to_owned(), Value::from(mailboxes.len() as u64)),
                        ]),
                        outcome: xpanel_core::AuditOutcome::Ok,
                        principal_id: Some(caller.principal_id().to_owned()),
                        ip: None,
                    },
                    None,
                )
                .await;

            return Ok(json!({
                "job": {
                    "id": created.id,
                    "kind": created.kind,
                    "status": created.status,
                }
            }));
        }
        if op == "server.sec.dispatch" {
            let path = params.get("path").and_then(Value::as_str).unwrap_or("");
            if path == "sign-in/unlock" {
                let body = body_of(&params);
                let username = opt_str_param(body, "username");
                let ip = opt_str_param(body, "ip");
                if username.is_none() && ip.is_none() {
                    return Err(ApiError::unchanged(
                        ErrorCode::Validation,
                        "username or ip is required to unlock",
                    ));
                }
                if let Some(db) = self.db.clone() {
                    let u = username.clone();
                    let a = ip.clone();
                    tokio::task::spawn_blocking(move || {
                        xpanel_db::repos::lockouts::clear_lockout(&db, u.as_deref(), a.as_deref())
                    })
                    .await
                    .map_err(|_| {
                        ApiError::unchanged(ErrorCode::ServiceUnavailable, "unlock worker failed")
                    })?
                    .map_err(ApiError::from_xpanel)?;
                }
                return Ok(json!({ "ok": true, "username": username, "ip": ip }));
            }
            if path == "external-auth" {
                let store = self.store.clone();
                let db = self.db.clone();
                let params_owned = params.clone();
                return tokio::task::spawn_blocking(move || {
                    let cur = store.get_external_auth()?;
                    let cur_rev = panel_config_revision(
                        "external-auth",
                        &serde_json::to_value(&cur).unwrap_or(Value::Null),
                    );
                    check_cas_hex(
                        &params_owned,
                        &cur_rev,
                        "external authentication settings changed; reload before saving",
                    )?;
                    let body = body_of(&params_owned);
                    let raw_providers = body
                        .get("providers")
                        .and_then(Value::as_array)
                        .ok_or_else(|| {
                            XpanelError::new(ErrorCode::Validation, "providers array is required")
                        })?;
                    let now = now_iso_utc();
                    let mut next_providers = Vec::with_capacity(raw_providers.len());
                    for item in raw_providers {
                        let id = req_str_param(item, "id", "provider id is required")?.to_owned();
                        let label =
                            req_str_param(item, "label", "provider label is required")?.to_owned();
                        let issuer = req_str_param(item, "issuer", "provider issuer is required")?
                            .to_owned();
                        let client_id =
                            req_str_param(item, "clientId", "provider clientId is required")?
                                .to_owned();
                        let existing = cur.providers.iter().find(|p| p.id == id);
                        let client_secret = item
                            .get("clientSecret")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .filter(|s| !s.is_empty())
                            .or_else(|| existing.map(|e| e.client_secret.clone()))
                            .unwrap_or_default();
                        let entry_points = item
                            .get("entryPoints")
                            .cloned()
                            .and_then(|v| serde_json::from_value::<ExternalAuthEntryPoints>(v).ok())
                            .unwrap_or(ExternalAuthEntryPoints {
                                xpanel: true,
                                xwhm: false,
                            });
                        next_providers.push(ExternalAuthProvider {
                            id,
                            label,
                            issuer,
                            client_id,
                            client_secret,
                            entry_points,
                            created_at: existing
                                .map(|e| e.created_at.clone())
                                .unwrap_or_else(|| now.clone()),
                            updated_at: now.clone(),
                        });
                    }
                    let saved = store.save_external_auth(&ExternalAuthFile {
                        version: 1,
                        providers: next_providers,
                    })?;
                    let identities = match db {
                        Some(db) => xpanel_db::repos::identity_factors::list_external_identities(
                            &db,
                            &xpanel_db::repos::identity_factors::ExternalIdentityFilter::All,
                        )?,
                        None => Vec::new(),
                    };
                    Ok(build_external_auth_response(&saved, &identities))
                })
                .await
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "external auth save failed")
                })?
                .map_err(ApiError::from_xpanel);
            }
            if let Some(link_id) = path.strip_prefix("external-auth/links/") {
                let store = self.store.clone();
                let db = self.db.clone();
                let link_id_owned = link_id.to_owned();
                return tokio::task::spawn_blocking(move || {
                    if let Some(ref db) = db {
                        let _ = xpanel_db::repos::identity_factors::unlink_external_identity(
                            db,
                            &link_id_owned,
                            None,
                        )?;
                    }
                    let auth = store.get_external_auth()?;
                    let identities = match db {
                        Some(db) => xpanel_db::repos::identity_factors::list_external_identities(
                            &db,
                            &xpanel_db::repos::identity_factors::ExternalIdentityFilter::All,
                        )?,
                        None => Vec::new(),
                    };
                    Ok(build_external_auth_response(&auth, &identities))
                })
                .await
                .map_err(|_| {
                    ApiError::unchanged(
                        ErrorCode::ServiceUnavailable,
                        "external identity unlink failed",
                    )
                })?
                .map_err(ApiError::from_xpanel);
            }
        }

        let prepared = self
            .prepare_store_mutation_with_auth(caller, op, params)
            .await?;
        let team_aid = if op.starts_with("team.") {
            prepared
                .get("accountId")
                .and_then(Value::as_str)
                .map(str::to_owned)
        } else {
            None
        };
        let store = self.store.clone();
        let op_owned = op.to_owned();
        let caller_c = caller.clone();
        let mut res = tokio::task::spawn_blocking(move || {
            dispatch_store_mutate(&store, &caller_c, &op_owned, &prepared)
        })
        .await
        .map_err(|_| {
            ApiError::unchanged(ErrorCode::ServiceUnavailable, "store mutate worker failed")
        })?
        .map_err(ApiError::from_xpanel)?;

        self.finalize_store_mutation_in_db(caller, op, &res).await?;
        if let Some(obj) = res.as_object_mut() {
            obj.remove("_initialPasswordHash");
            obj.remove("_servicePasswordHash");
            obj.remove("_linkHash");
            obj.remove("_linkExpiresAt");
            obj.remove("_accountId");
        }
        if let Some(aid) = team_aid {
            res = self.enrich_team_response(&aid, res).await;
        }

        let mut detail = BTreeMap::new();
        if let Some(id) = res
            .get("account")
            .and_then(|v| v.get("id"))
            .and_then(Value::as_str)
            .or_else(|| res.get("id").and_then(Value::as_str))
        {
            detail.insert("entityId".to_owned(), Value::String(id.to_owned()));
        }
        if let Some(ref team) = caller.team {
            detail.insert("team".to_owned(), Value::String(team.username.clone()));
        }

        let _ = self
            .emit_audit(
                NewAuditEntry {
                    actor: caller.username().to_owned(),
                    action: op.to_owned(),
                    target: format!("state:{op}"),
                    detail,
                    outcome: xpanel_core::AuditOutcome::Ok,
                    principal_id: Some(caller.principal_id().to_owned()),
                    ip: None,
                },
                None,
            )
            .await;
        Ok(res)
    }

    async fn prepare_store_mutation_with_auth(
        &self,
        caller: &CallerContext,
        op: &str,
        mut params: Value,
    ) -> std::result::Result<Value, ApiError> {
        let body = params
            .get("body")
            .cloned()
            .unwrap_or_else(|| params.clone());
        match op {
            "account.preferences.update" => {
                let current_pw = body
                    .get("currentPassword")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ApiError::unchanged(
                            ErrorCode::Validation,
                            "currentPassword is required to update account preferences",
                        )
                    })?;
                let db = self.require_db()?;
                let pid = caller.principal_id().to_owned();
                let rec = tokio::task::spawn_blocking(move || get_principal(&db, &pid))
                    .await
                    .map_err(|_| {
                        ApiError::unchanged(
                            ErrorCode::ServiceUnavailable,
                            "principal lookup failed",
                        )
                    })?
                    .map_err(ApiError::from_xpanel)?
                    .ok_or_else(|| {
                        ApiError::unchanged(ErrorCode::Unauthenticated, "principal unavailable")
                    })?;
                if !verify_password_argon2id(current_pw, &rec.password_hash).await? {
                    return Err(ApiError::unchanged(
                        ErrorCode::Unauthenticated,
                        "the current password is incorrect",
                    ));
                }
            }
            "accounts.admin.password_change" | "server.root_password.put" => {
                let new_pw = body
                    .get("newPassword")
                    .or_else(|| body.get("password"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ApiError::unchanged(ErrorCode::Validation, "new password is required")
                    })?;
                if op == "accounts.admin.password_change"
                    && let Some(current_pw) = body.get("currentPassword").and_then(Value::as_str)
                {
                    let db = self.require_db()?;
                    let pid = caller.principal_id().to_owned();
                    let rec = tokio::task::spawn_blocking(move || get_principal(&db, &pid))
                        .await
                        .map_err(|_| {
                            ApiError::unchanged(
                                ErrorCode::ServiceUnavailable,
                                "principal lookup failed",
                            )
                        })?
                        .map_err(ApiError::from_xpanel)?
                        .ok_or_else(|| {
                            ApiError::unchanged(ErrorCode::Unauthenticated, "principal unavailable")
                        })?;
                    if !verify_password_argon2id(current_pw, &rec.password_hash).await? {
                        return Err(ApiError::unchanged(
                            ErrorCode::Unauthenticated,
                            "the current password is incorrect",
                        ));
                    }
                }
                let hashed = hash_password_argon2id(new_pw).await?;
                let db = self.require_db()?;
                let pid = caller.principal_id().to_owned();
                let hashed_c = hashed.clone();
                tokio::task::spawn_blocking(move || {
                    set_password_hash(&db, &pid, &hashed_c, false, true, None)
                })
                .await
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "password update failed")
                })?
                .map_err(ApiError::from_xpanel)?;
                if let Some(obj) = params.as_object_mut() {
                    obj.insert("_passwordUpdated".to_owned(), Value::Bool(true));
                }
            }
            "accounts.password" => {
                let target_id =
                    params
                        .get("accountId")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            ApiError::unchanged(ErrorCode::Validation, "accountId is required")
                        })?;
                let new_pw = body
                    .get("password")
                    .or_else(|| body.get("newPassword"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ApiError::unchanged(ErrorCode::Validation, "new password is required")
                    })?;
                let hashed = hash_password_argon2id(new_pw).await?;
                let db = self.require_db()?;
                let aid = target_id.to_owned();
                tokio::task::spawn_blocking(move || {
                    if let Some(p) = find_principal_by_account_id(&db, &aid)? {
                        set_password_hash(&db, &p.id, &hashed, false, true, None)?;
                    }
                    Ok::<_, XpanelError>(())
                })
                .await
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "password update failed")
                })?
                .map_err(ApiError::from_xpanel)?;
                if let Some(obj) = params.as_object_mut() {
                    obj.insert("_passwordUpdated".to_owned(), Value::Bool(true));
                }
            }
            "accounts.create" | "resellers.create" | "resellers.update" => {
                if let Some(pw) = body
                    .get("password")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let hashed = hash_password_argon2id(pw).await?;
                    if let Some(obj) = params.as_object_mut() {
                        obj.insert("_initialPasswordHash".to_owned(), Value::String(hashed));
                    }
                }
            }
            "service_users.create" | "service_users.update" => {
                if let Some(pw) = body
                    .get("password")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let hashed = format!("{{ARGON2ID}}{}", hash_password_argon2id(pw).await?);
                    if let Some(obj) = params.as_object_mut() {
                        obj.insert("_servicePasswordHash".to_owned(), Value::String(hashed));
                    }
                }
            }
            "team.password-link" => {
                let _ = self.require_db()?;
                let raw_token = crate::auth::random_token_b64url(32);
                let link_hash = crate::session::sha256_hex(&raw_token);
                let expires_at =
                    crate::session::format_ms_iso(crate::session::now_ms() + 24 * 60 * 60 * 1000);
                if let Some(obj) = params.as_object_mut() {
                    obj.insert("_linkToken".to_owned(), Value::String(raw_token));
                    obj.insert("_linkHash".to_owned(), Value::String(link_hash));
                    obj.insert("_linkExpiresAt".to_owned(), Value::String(expires_at));
                }
            }
            _ => {}
        }
        Ok(params)
    }

    async fn finalize_store_mutation_in_db(
        &self,
        caller: &CallerContext,
        op: &str,
        res: &Value,
    ) -> std::result::Result<(), ApiError> {
        let Some(db) = self.db.clone() else {
            return Ok(());
        };
        match op {
            "accounts.create" => {
                if let (Some(acc_id), Some(username), Some(pw_hash)) = (
                    res.get("account")
                        .and_then(|v| v.get("id"))
                        .and_then(Value::as_str),
                    res.get("account")
                        .and_then(|v| v.get("username"))
                        .and_then(Value::as_str),
                    res.get("_initialPasswordHash").and_then(Value::as_str),
                ) {
                    let uname = username.to_owned();
                    let aid = acc_id.to_owned();
                    let ph = pw_hash.to_owned();
                    let _ = tokio::task::spawn_blocking(move || {
                        if find_principal_by_username(&db, &uname)?.is_none() {
                            xpanel_db::repos::principals::create_principal(
                                &db,
                                &CreatePrincipalInput {
                                    id: None,
                                    kind: PrincipalKind::User,
                                    username: uname,
                                    password_hash: ph,
                                    force_password_change: Some(false),
                                    account_id: Some(aid),
                                    disabled: false,
                                },
                            )?;
                        }
                        Ok::<_, XpanelError>(())
                    })
                    .await;
                }
            }
            "accounts.delete" => {
                if let Some(aid) = res
                    .get("accountId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                {
                    let _ = tokio::task::spawn_blocking(move || {
                        if let Some(p) = find_principal_by_account_id(&db, &aid)? {
                            let _ = set_principal_disabled(&db, &p.id, true);
                        }
                        let _ = revoke_account_sessions_and_tokens(&db, &aid);
                        Ok::<_, XpanelError>(())
                    })
                    .await;
                }
            }
            "accounts.suspend" => {
                if let Some(aid) = res
                    .get("account")
                    .and_then(|v| v.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                {
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = revoke_account_sessions_and_tokens(&db, &aid);
                    })
                    .await;
                }
            }
            "resellers.create" => {
                if let (Some(rid), Some(username), Some(pw_hash)) = (
                    res.get("reseller")
                        .and_then(|v| v.get("id"))
                        .and_then(Value::as_str),
                    res.get("reseller")
                        .and_then(|v| v.get("username"))
                        .and_then(Value::as_str),
                    res.get("_initialPasswordHash").and_then(Value::as_str),
                ) {
                    let rid_owned = rid.to_owned();
                    let uname = username.to_owned();
                    let ph = pw_hash.to_owned();
                    let disabled = res
                        .get("reseller")
                        .and_then(|v| v.get("suspended"))
                        .and_then(Value::as_bool)
                        == Some(true);
                    let _ = tokio::task::spawn_blocking(move || {
                        if find_principal_by_username(&db, &uname)?.is_none() {
                            create_reseller_principal(
                                &db,
                                Some(rid_owned),
                                &uname,
                                &ph,
                                Some(false),
                                disabled,
                            )?;
                        }
                        Ok::<_, XpanelError>(())
                    })
                    .await;
                }
            }
            "resellers.update" => {
                if let (Some(rid), Some(username)) = (
                    res.get("reseller")
                        .and_then(|v| v.get("id"))
                        .and_then(Value::as_str),
                    res.get("reseller")
                        .and_then(|v| v.get("username"))
                        .and_then(Value::as_str),
                ) {
                    let rid_owned = rid.to_owned();
                    let uname = username.to_owned();
                    let pw_hash = res
                        .get("_initialPasswordHash")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let suspended = res
                        .get("reseller")
                        .and_then(|v| v.get("suspended"))
                        .and_then(Value::as_bool);
                    let _ = tokio::task::spawn_blocking(move || {
                        let existing_pid = if get_principal(&db, &rid_owned)?.is_some() {
                            Some(rid_owned.clone())
                        } else {
                            find_principal_by_username(&db, &uname)?.map(|p| p.id)
                        };
                        match (existing_pid, pw_hash) {
                            (Some(pid), Some(ph)) => {
                                let _ = set_password_hash(&db, &pid, &ph, false, true, None);
                                if let Some(susp) = suspended {
                                    let _ = set_principal_disabled(&db, &pid, susp);
                                    if susp {
                                        let _ = revoke_all_sessions_for_principal(&db, &pid);
                                    }
                                }
                            }
                            (Some(pid), None) => {
                                if let Some(susp) = suspended {
                                    let _ = set_principal_disabled(&db, &pid, susp);
                                    if susp {
                                        let _ = revoke_all_sessions_for_principal(&db, &pid);
                                    }
                                }
                            }
                            (None, Some(ph)) => {
                                let _ = create_reseller_principal(
                                    &db,
                                    Some(rid_owned),
                                    &uname,
                                    &ph,
                                    Some(false),
                                    suspended == Some(true),
                                );
                            }
                            (None, None) => {}
                        }
                        Ok::<_, XpanelError>(())
                    })
                    .await;
                }
            }
            "resellers.suspend" | "resellers.unsuspend" => {
                if let Some(rid) = res
                    .get("reseller")
                    .and_then(|v| v.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                {
                    let disable = op == "resellers.suspend";
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = set_principal_disabled(&db, &rid, disable);
                        if disable {
                            let _ = revoke_all_sessions_for_principal(&db, &rid);
                        }
                    })
                    .await;
                }
            }
            "resellers.delete" => {
                if let Some(rid) = res
                    .get("deletedId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                {
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = set_principal_disabled(&db, &rid, true);
                        let _ = revoke_all_sessions_for_principal(&db, &rid);
                        if let Ok(tokens) = list_api_tokens_for_principal(&db, &rid) {
                            for tok in tokens {
                                let _ = revoke_api_token(&db, &tok.id, Some(&rid));
                            }
                        }
                    })
                    .await;
                }
            }
            "team.password-link" => {
                if let (Some(mid), Some(aid), Some(lhash), Some(exp)) = (
                    res.get("member")
                        .and_then(|v| v.get("id"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    res.get("_accountId")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    res.get("_linkHash")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    res.get("_linkExpiresAt")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                ) {
                    tokio::task::spawn_blocking(move || {
                        save_team_password_link(&db, &mid, &aid, &lhash, &exp, None)
                    })
                    .await
                    .map_err(|_| {
                        ApiError::unchanged(
                            ErrorCode::ServiceUnavailable,
                            "team password link save failed",
                        )
                    })?
                    .map_err(ApiError::from_xpanel)?;
                }
            }
            "team.suspend" => {
                if let Some(mid) = res
                    .get("member")
                    .and_then(|v| v.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                {
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = revoke_team_member_sessions(&db, &mid, None);
                        let _ = clear_team_password_link(&db, &mid, None);
                    })
                    .await;
                }
            }
            "team.delete" => {
                if let Some(mid) = res
                    .get("deletedId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                {
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = revoke_team_member_sessions(&db, &mid, None);
                        let _ = delete_team_credential(&db, &mid);
                    })
                    .await;
                }
            }
            "team.revoke-sessions" => {
                if let Some(mid) = res
                    .get("member")
                    .and_then(|v| v.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                {
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = revoke_team_member_sessions(&db, &mid, None);
                    })
                    .await;
                }
            }
            _ => {
                let _ = caller;
            }
        }
        Ok(())
    }

    pub async fn db_op(
        &self,
        caller: Option<&CallerContext>,
        op: &str,
        mut params: Value,
    ) -> std::result::Result<Value, ApiError> {
        if op == "events.recent" {
            let Some(c) = caller else {
                return Err(ApiError::unchanged(
                    ErrorCode::Unauthenticated,
                    "authentication required",
                ));
            };
            if c.is_mailbox || is_mailbox_principal_username(c.username()) {
                return Err(ApiError::unchanged(
                    ErrorCode::Forbidden,
                    "mailbox principals cannot access panel events",
                ));
            }
            if c.is_reseller() {
                let store = self.store.clone();
                let rid = c.principal_id().to_owned();
                let (owned_ids, owned_usernames) = tokio::task::spawn_blocking(move || {
                    let all = store.list_stored_accounts(None)?;
                    let mut ids = Vec::new();
                    let mut names = Vec::new();
                    for a in all {
                        if a.owner_id.as_deref() == Some(rid.as_str()) {
                            ids.push(a.id);
                            names.push(a.username);
                        }
                    }
                    Ok::<_, XpanelError>((ids, names))
                })
                .await
                .map_err(|_| {
                    ApiError::unchanged(
                        ErrorCode::ServiceUnavailable,
                        "reseller scope lookup failed",
                    )
                })?
                .map_err(ApiError::from_xpanel)?;
                if let Some(obj) = params.as_object_mut() {
                    obj.insert("_ownedAccountIds".to_owned(), json!(owned_ids));
                    obj.insert("_ownedUsernames".to_owned(), json!(owned_usernames));
                }
            } else if c.is_user()
                && let Some(aid) = c.account_id()
                && let Ok(Some(acc)) = self.read_account_by_id(aid).await
                && let Some(obj) = params.as_object_mut()
            {
                obj.insert("_accountUsername".to_owned(), json!(acc.username));
            }
        }
        match op {
            "terminal.server_status" => {
                let pid = caller.map(CallerContext::principal_id);
                let execution = self.read_terminal_execution_json(pid).await;
                let totp_enrolled = caller.is_some_and(|c| c.totp_enabled)
                    && self.config.mfa_mode.as_str() != "disabled";
                let open = pid.is_some_and(|id| self.terminal_registry.has(id));
                let active = self.terminal_registry.active_count_approx();
                return Ok(json!({
                    "available": execution.get("state").and_then(Value::as_str) == Some("available"),
                    "activeSessions": active,
                    "capability": {
                        "reauthentication": "required",
                        "secondFactor": if totp_enrolled { "required" } else { "not_enrolled" },
                        "audit": "enabled",
                    },
                    "execution": execution,
                    "session": { "open": open },
                }));
            }
            "terminal.account_status" => {
                let Some(c) = caller else {
                    return Err(ApiError::unchanged(
                        ErrorCode::Unauthenticated,
                        "authentication required",
                    ));
                };
                let account_val = params.get("account").cloned().unwrap_or(Value::Null);
                let acct: Account = serde_json::from_value(account_val).map_err(|_| {
                    ApiError::unchanged(ErrorCode::Validation, "account context is required")
                })?;
                let store = self.store.clone();
                let plan_id = acct.plan_id.clone();
                let plan_shell = tokio::task::spawn_blocking(move || {
                    Ok::<_, XpanelError>(
                        store
                            .get_plan(&plan_id)?
                            .map(|p| p.shell)
                            .unwrap_or(ShellAccess::None),
                    )
                })
                .await
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "plan lookup failed")
                })?
                .map_err(ApiError::from_xpanel)?;
                let shell = if plan_shell == ShellAccess::Jailed
                    && acct.shell == ShellAccess::Jailed
                    && acct.status == AccountStatus::Active
                {
                    "jailed"
                } else {
                    "disabled"
                };
                let execution = self
                    .read_terminal_execution_json(Some(c.principal_id()))
                    .await;
                return Ok(json!({
                    "account": {
                        "username": acct.username,
                        "uid": acct.uid,
                        "home": acct.home,
                        "slice": format!("xpanel-{}.slice", acct.uid),
                    },
                    "shell": shell,
                    "audit": "enabled",
                    "execution": execution,
                    "session": { "open": self.terminal_registry.has(c.principal_id()) },
                }));
            }
            "terminal.account_ticket" => {
                let Some(c) = caller else {
                    return Err(ApiError::unchanged(
                        ErrorCode::Unauthenticated,
                        "authentication required",
                    ));
                };
                if c.session_id.is_none()
                    || c.api_token_id.is_some()
                    || c.team.is_some()
                    || c.impersonator.is_some()
                {
                    return Err(ApiError::unchanged(
                        ErrorCode::Forbidden,
                        "the account terminal requires the owner's signed-in interactive session",
                    ));
                }
                let account_val = params.get("account").cloned().unwrap_or(Value::Null);
                let acct: Account = serde_json::from_value(account_val).map_err(|_| {
                    ApiError::unchanged(ErrorCode::Validation, "account context is required")
                })?;
                let store = self.store.clone();
                let plan_id = acct.plan_id.clone();
                let plan_shell = tokio::task::spawn_blocking(move || {
                    Ok::<_, XpanelError>(
                        store
                            .get_plan(&plan_id)?
                            .map(|p| p.shell)
                            .unwrap_or(ShellAccess::None),
                    )
                })
                .await
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "plan lookup failed")
                })?
                .map_err(ApiError::from_xpanel)?;
                if plan_shell != ShellAccess::Jailed
                    || acct.shell != ShellAccess::Jailed
                    || acct.status != AccountStatus::Active
                {
                    return Err(ApiError::unchanged(
                        ErrorCode::Forbidden,
                        "shell access is disabled for this account",
                    ));
                }
                let execution = self
                    .read_terminal_execution_json(Some(c.principal_id()))
                    .await;
                if execution.get("state").and_then(Value::as_str) != Some("available") {
                    let mut detail = BTreeMap::new();
                    detail.insert("stateChanged".to_owned(), Value::Bool(false));
                    if let Some(reason) = execution.get("reason").cloned() {
                        detail.insert("reason".to_owned(), reason);
                    }
                    return Err(ApiError::with_detail(
                        ErrorCode::PreconditionFailed,
                        "terminal sessions are unavailable on this server",
                        detail,
                    ));
                }
                if self.terminal_registry.has(c.principal_id()) {
                    return Err(ApiError::unchanged(
                        ErrorCode::Conflict,
                        "a terminal session is already open; close it first",
                    ));
                }
                let origin = params
                    .get("origin")
                    .and_then(Value::as_str)
                    .or_else(|| self.public_origin())
                    .unwrap_or("")
                    .to_owned();
                let (token, expires_at) = self.terminal_tickets.issue(TerminalGrant {
                    kind: TerminalKind::Account,
                    principal_id: c.principal_id().to_owned(),
                    actor: c.username().to_owned(),
                    panel_session_id: c.session_id.clone().unwrap_or_default(),
                    origin,
                    account_id: Some(acct.id.clone()),
                    account_username: Some(acct.username.clone()),
                    container: None,
                });
                return Ok(json!({
                    "ticket": { "token": token, "expiresAt": expires_at },
                    "token": token,
                    "expiresAt": expires_at,
                    "execution": execution,
                }));
            }
            "terminal.account_revoke" => {
                let Some(c) = caller else {
                    return Err(ApiError::unchanged(
                        ErrorCode::Unauthenticated,
                        "authentication required",
                    ));
                };
                let closed = self.terminal_registry.close(c.principal_id());
                return Ok(json!({ "closed": closed }));
            }
            "terminal.server_ticket" => {
                let Some(c) = caller else {
                    return Err(ApiError::unchanged(
                        ErrorCode::Unauthenticated,
                        "authentication required",
                    ));
                };
                if !c.is_root()
                    || c.session_id.is_none()
                    || c.api_token_id.is_some()
                    || c.team.is_some()
                    || c.impersonator.is_some()
                {
                    return Err(ApiError::unchanged(
                        ErrorCode::Forbidden,
                        "the server terminal requires the signed-in interactive root session",
                    ));
                }
                let body = body_of(&params);
                let password = body
                    .get("password")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ApiError::unchanged(
                            ErrorCode::Validation,
                            "the current password is required to open a server terminal",
                        )
                    })?;
                let totp_code = body.get("totpCode").and_then(Value::as_str);

                let execution = self
                    .read_terminal_execution_json(Some(c.principal_id()))
                    .await;
                if execution.get("state").and_then(Value::as_str) != Some("available") {
                    let mut detail = BTreeMap::new();
                    detail.insert("stateChanged".to_owned(), Value::Bool(false));
                    if let Some(reason) = execution.get("reason").cloned() {
                        detail.insert("reason".to_owned(), reason);
                    }
                    return Err(ApiError::with_detail(
                        ErrorCode::PreconditionFailed,
                        "terminal sessions are unavailable on this server",
                        detail,
                    ));
                }
                if self.terminal_registry.has(c.principal_id()) {
                    return Err(ApiError::unchanged(
                        ErrorCode::Conflict,
                        "a terminal session is already open; close it first",
                    ));
                }
                let db = self.require_db()?;
                let pid = c.principal_id().to_owned();
                let rec = tokio::task::spawn_blocking({
                    let db = db.clone();
                    let pid_c = pid.clone();
                    move || get_principal(&db, &pid_c)
                })
                .await
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "principal lookup failed")
                })?
                .map_err(ApiError::from_xpanel)?
                .filter(|p| !p.disabled)
                .ok_or_else(|| {
                    ApiError::unchanged(ErrorCode::Unauthenticated, "principal unavailable")
                })?;

                if !verify_password_argon2id(password, &rec.password_hash).await? {
                    return Err(ApiError::unchanged(
                        ErrorCode::Unauthenticated,
                        "the current password is incorrect",
                    ));
                }
                let mfa_enrolled = self.config.mfa_mode.as_str() != "disabled"
                    && rec.totp_enabled
                    && rec.totp_secret_enc.is_some();
                if mfa_enrolled {
                    let Some(code) = totp_code else {
                        let mut detail = BTreeMap::new();
                        detail.insert("stateChanged".to_owned(), Value::Bool(false));
                        detail.insert(
                            "secondFactor".to_owned(),
                            Value::String("required".to_owned()),
                        );
                        return Err(ApiError::with_detail(
                            ErrorCode::Unauthenticated,
                            "the two-factor code is required",
                            detail,
                        ));
                    };
                    let sealed = rec.totp_secret_enc.as_ref().expect("checked");
                    let secret = unseal_totp_secret(sealed, self.server_secret())?;
                    let now_sec = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let Some(step) = verify_totp_step(&secret, code, now_sec) else {
                        let mut detail = BTreeMap::new();
                        detail.insert("stateChanged".to_owned(), Value::Bool(false));
                        detail.insert(
                            "secondFactor".to_owned(),
                            Value::String("invalid".to_owned()),
                        );
                        return Err(ApiError::with_detail(
                            ErrorCode::Unauthenticated,
                            "the two-factor code is incorrect",
                            detail,
                        ));
                    };
                    let consumed = tokio::task::spawn_blocking({
                        let db = db.clone();
                        let pid_c = pid.clone();
                        let sealed_c = sealed.clone();
                        move || consume_totp_step(&db, &pid_c, step, &sealed_c)
                    })
                    .await
                    .map_err(|_| {
                        ApiError::unchanged(ErrorCode::ServiceUnavailable, "TOTP verify failed")
                    })?
                    .map_err(ApiError::from_xpanel)?;
                    if !consumed {
                        return Err(ApiError::unchanged(
                            ErrorCode::Unauthenticated,
                            "the two-factor code is incorrect or already used",
                        ));
                    }
                }

                let mut container_grant: Option<terminal_ws::TerminalContainer> = None;
                let mut target_account_id: Option<String> = None;
                let mut target_account_username: Option<String> = None;
                if let Some(cval) = body.get("container").filter(|v| !v.is_null()) {
                    let cobj = cval.as_object().ok_or_else(|| {
                        ApiError::unchanged(
                            ErrorCode::Validation,
                            "a container terminal needs an account, a container and a shell",
                        )
                    })?;
                    let acct_name = cobj.get("account").and_then(Value::as_str).unwrap_or("");
                    let cid = cobj.get("id").and_then(Value::as_str).unwrap_or("");
                    let shell = cobj.get("shell").and_then(Value::as_str).unwrap_or("");
                    let as_root = cobj.get("asRoot").and_then(Value::as_bool).unwrap_or(false);
                    if cid.len() != 64
                        || !cid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                        || (shell != "sh" && shell != "bash")
                        || acct_name.is_empty()
                    {
                        return Err(ApiError::unchanged(
                            ErrorCode::Validation,
                            "a container terminal needs an account, a container and a shell",
                        ));
                    }
                    let store = self.store.clone();
                    let aname = acct_name.to_owned();
                    let acc = tokio::task::spawn_blocking(move || store.get_account(&aname))
                        .await
                        .map_err(|_| {
                            ApiError::unchanged(
                                ErrorCode::ServiceUnavailable,
                                "account lookup failed",
                            )
                        })?
                        .map_err(ApiError::from_xpanel)?
                        .filter(|a| a.status == AccountStatus::Active)
                        .ok_or_else(|| {
                            ApiError::unchanged(
                                ErrorCode::NotFound,
                                "the account has no active container store",
                            )
                        })?;
                    target_account_id = Some(acc.id);
                    target_account_username = Some(acc.username);
                    container_grant = Some(terminal_ws::TerminalContainer {
                        id: cid.to_owned(),
                        shell: shell.to_owned(),
                        as_root,
                    });
                }

                let origin = params
                    .get("origin")
                    .and_then(Value::as_str)
                    .or_else(|| self.public_origin())
                    .unwrap_or("")
                    .to_owned();
                let kind = if container_grant.is_some() {
                    TerminalKind::Container
                } else {
                    TerminalKind::Root
                };
                let (token, expires_at) = self.terminal_tickets.issue(TerminalGrant {
                    kind,
                    principal_id: c.principal_id().to_owned(),
                    actor: c.username().to_owned(),
                    panel_session_id: c.session_id.clone().unwrap_or_default(),
                    origin,
                    account_id: target_account_id,
                    account_username: target_account_username,
                    container: container_grant,
                });
                return Ok(json!({
                    "ticket": { "token": token, "expiresAt": expires_at },
                    "token": token,
                    "expiresAt": expires_at,
                    "execution": execution,
                }));
            }
            "terminal.server_revoke" => {
                let Some(c) = caller else {
                    return Err(ApiError::unchanged(
                        ErrorCode::Unauthenticated,
                        "authentication required",
                    ));
                };
                let closed = self.terminal_registry.close(c.principal_id());
                return Ok(json!({ "closed": closed }));
            }
            "search.rebuild" => {
                let db = self.require_db()?;
                let store = self.store.clone();
                return tokio::task::spawn_blocking(move || {
                    let snapshot = store.read_snapshot()?;
                    let result = reindex_from_state(&db, &snapshot)?;
                    Ok(json!({ "ok": true, "reindexed": result }))
                })
                .await
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "search rebuild failed")
                })?
                .map_err(ApiError::from_xpanel);
            }
            _ => {}
        }

        let db = self.require_db()?;
        let op_owned = op.to_owned();
        let caller_c = caller.cloned();
        let res = tokio::task::spawn_blocking(move || {
            dispatch_db_op(&db, caller_c.as_ref(), &op_owned, &params)
        })
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "database worker failed"))?
        .map_err(ApiError::from_xpanel)?;

        if matches!(
            op,
            "owner_api_tokens.create"
                | "owner_api_tokens.update"
                | "owner_api_tokens.revoke"
                | "panel_api_tokens.create"
                | "panel_api_tokens.revoke"
        ) && let Some(c) = caller
        {
            let action = match op {
                "owner_api_tokens.create" => "auth.account_api_token.created",
                "owner_api_tokens.update" => "auth.account_api_token.renamed",
                "owner_api_tokens.revoke" => "auth.account_api_token.revoked",
                "panel_api_tokens.create" => "auth.api_token.created",
                "panel_api_tokens.revoke" => "auth.api_token.revoked",
                _ => op,
            };
            let target = res
                .get("token")
                .and_then(|v| v.get("id"))
                .and_then(Value::as_str)
                .map(|id| format!("api-token:{id}"))
                .unwrap_or_else(|| format!("principal:{}", c.principal_id()));
            let _ = self
                .emit_audit(
                    NewAuditEntry {
                        actor: c.username().to_owned(),
                        action: action.to_owned(),
                        target,
                        detail: BTreeMap::new(),
                        outcome: xpanel_core::AuditOutcome::Ok,
                        principal_id: Some(c.principal_id().to_owned()),
                        ip: None,
                    },
                    None,
                )
                .await;
        }
        Ok(res)
    }

    async fn read_terminal_execution_json(&self, principal_id: Option<&str>) -> Value {
        match self
            .agent
            .call_json(Method::GET, "/terminal", principal_id, None)
            .await
        {
            Ok(val) => {
                let exec = val.get("execution").unwrap_or(&val);
                if exec.get("state").is_some() {
                    exec.clone()
                } else if exec.get("available").and_then(Value::as_bool) == Some(true) {
                    json!({
                        "state": "available",
                        "idleTimeoutSeconds": exec.get("idleTimeoutSeconds").and_then(Value::as_u64).unwrap_or(900),
                        "absoluteTimeoutSeconds": exec.get("absoluteTimeoutSeconds").and_then(Value::as_u64).unwrap_or(3600),
                        "maxInputBytes": exec.get("maxInputBytes").and_then(Value::as_u64).unwrap_or(4096),
                    })
                } else {
                    json!({
                        "state": "unavailable",
                        "reason": exec.get("reason").and_then(Value::as_str).unwrap_or("terminal helper unavailable"),
                    })
                }
            }
            Err(err) => json!({
                "state": "unavailable",
                "reason": err.message,
            }),
        }
    }

    pub async fn forward_agent_json(
        &self,
        caller: Option<&CallerContext>,
        method: Method,
        agent_path: &str,
        body: Option<Value>,
    ) -> std::result::Result<Value, ApiError> {
        let pid = caller.map(CallerContext::principal_id);
        self.agent
            .call_json(method, agent_path, pid, body)
            .await
            .map_err(ApiError::from_xpanel)
    }

    pub async fn forward_agent_raw(
        &self,
        caller: Option<&CallerContext>,
        method: Method,
        agent_path: &str,
        body: Option<Bytes>,
        content_type: Option<&str>,
    ) -> std::result::Result<Response, ApiError> {
        let pid = caller.map(CallerContext::principal_id);
        let extra: Vec<(&str, &str)> = content_type
            .map(|ct| vec![("content-type", ct)])
            .unwrap_or_default();
        if method == Method::GET && agent_client::is_download_path(agent_path) {
            let agent_resp = self
                .agent
                .open_stream(method, agent_path, pid, body, &extra, None)
                .await
                .map_err(ApiError::from_xpanel)?;
            let mut builder = Response::builder().status(agent_resp.status());
            for (name, val) in agent_resp.headers().iter() {
                if name != header::TRANSFER_ENCODING && name != header::CONNECTION {
                    builder = builder.header(name, val);
                }
            }
            return builder
                .body(axum::body::Body::new(agent_resp.into_body()))
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "invalid agent response")
                });
        }
        let agent_resp = self
            .agent
            .request_raw(method, agent_path, pid, body, &extra, None)
            .await
            .map_err(ApiError::from_xpanel)?;

        let mut builder = Response::builder().status(agent_resp.status);
        for (name, val) in agent_resp.headers.iter() {
            if name != header::TRANSFER_ENCODING && name != header::CONNECTION {
                builder = builder.header(name, val);
            }
        }
        builder
            .body(axum::body::Body::from(agent_resp.body))
            .map_err(|_| {
                ApiError::unchanged(ErrorCode::ServiceUnavailable, "invalid agent response")
            })
    }

    pub async fn mailbox_op(
        &self,
        caller: Option<&CallerContext>,
        op: &str,
        params: Value,
    ) -> std::result::Result<Value, ApiError> {
        let mut payload = params;
        if let Some(c) = caller
            && c.is_mailbox
        {
            let ctx = self.authorize_mailbox(c, &[]).await?;
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("mailbox".to_owned(), Value::String(ctx.mailbox));
                obj.insert("accountId".to_owned(), Value::String(ctx.account_id));
                obj.insert(
                    "serviceUserId".to_owned(),
                    Value::String(ctx.service_user_id),
                );
                if let Some(sid) = c.session_id.as_deref()
                    && let Some(db) = self.db.as_ref()
                {
                    let db_c = db.clone();
                    let sid_c = sid.to_owned();
                    if let Ok(Ok(Some(mbx))) =
                        tokio::task::spawn_blocking(move || get_mailbox_session(&db_c, &sid_c))
                            .await
                        && let Some(sealed) = mbx.sealed_password
                        && let Ok(pw) = unseal_mailbox_password(&sealed, self.server_secret())
                    {
                        obj.insert("mailboxPassword".to_owned(), Value::String(pw));
                    }
                }
            }
        }
        let path = format!("/mail/op/{op}");
        self.forward_agent_json(caller, Method::POST, &path, Some(payload))
            .await
    }

    pub async fn reconcile(
        &self,
        caller: &CallerContext,
        force: bool,
        scope: Option<AuditScope>,
    ) -> std::result::Result<Value, ApiError> {
        let mut body = json!({ "force": force });
        if let Some(ref s) = scope
            && let Some(obj) = body.as_object_mut()
        {
            obj.insert(
                "scope".to_owned(),
                serde_json::to_value(s).unwrap_or(Value::Null),
            );
        }
        self.forward_agent_json(Some(caller), Method::POST, "/reconcile", Some(body))
            .await
    }

    pub async fn emit_audit(
        &self,
        entry: NewAuditEntry,
        _scope: Option<AuditScope>,
    ) -> std::result::Result<(), ApiError> {
        let db = self.require_db()?;
        let opts = match &self.config.audit_log_path {
            Some(p) => AuditWriteOptions::with_file(p),
            None => AuditWriteOptions::default(),
        };
        tokio::task::spawn_blocking(move || append_audit(&db, &entry, &opts))
            .await
            .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "audit worker failed"))?
            .map_err(ApiError::from_xpanel)?;
        Ok(())
    }

    pub async fn handle_auth_op(
        &self,
        op: &str,
        headers: &HeaderMap,
        query: &str,
        body: Option<Value>,
    ) -> std::result::Result<Response, ApiError> {
        dispatch_auth_op(self, op, headers, query, body).await
    }

    pub async fn handle_hook_op(
        &self,
        op: &str,
        headers: &HeaderMap,
        query: &str,
        body: Bytes,
        path_param: Option<&str>,
    ) -> std::result::Result<Response, ApiError> {
        dispatch_hook_op(self, op, headers, query, body, path_param).await
    }

    pub async fn handle_ws_upgrade(
        &self,
        kind: WsKind,
        ws: WebSocketUpgrade,
        headers: &HeaderMap,
        query: &str,
    ) -> std::result::Result<Response, ApiError> {
        let resp = match kind {
            WsKind::Events => {
                handle_ws_upgrade_from_routes(self.clone(), ws, headers.clone(), query).await
            }
            WsKind::Terminal => {
                handle_terminal_ws_upgrade_from_routes(self.clone(), ws, headers.clone(), query)
                    .await
            }
        };
        Ok(resp)
    }
}

// ---- Dispatch Helpers for Store & Database Ops ----------------------------

fn body_of(params: &Value) -> &Value {
    params.get("body").unwrap_or(params)
}

fn caller_from_params(params: &Value) -> Option<CallerContext> {
    params
        .get("caller")
        .and_then(|v| serde_json::from_value::<CallerContext>(v.clone()).ok())
}

fn reseller_owner_filter(caller: Option<&CallerContext>) -> Option<String> {
    caller.and_then(|c| match &c.principal {
        Principal::Reseller { id, .. } => Some(id.clone()),
        _ => None,
    })
}

fn parse_query_map(query: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for pair in query.trim_start_matches('?').split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(k.to_owned(), v.to_owned());
    }
    map
}

fn sha256_hex_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn mutation_opts_from(params: &Value) -> MutationOptions {
    let body = body_of(params);
    let expected_revision = body
        .get("expectedRevision")
        .or_else(|| params.get("expectedRevision"))
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
        });
    MutationOptions {
        expected_revision,
        fencing_token: None,
    }
}

fn check_cas_hex(params: &Value, expected_hex: &str, message: &str) -> xpanel_core::Result<()> {
    let body = body_of(params);
    if let Some(given) = body
        .get("expectedRevision")
        .or_else(|| params.get("expectedRevision"))
        .and_then(Value::as_str)
        && given != expected_hex
    {
        return Err(XpanelError::new(ErrorCode::Conflict, message));
    }
    Ok(())
}

fn default_whmcs_settings_json() -> Value {
    json!({
        "enabled": false,
        "whmcsUrl": "",
        "allowedAddresses": [],
        "ssoTarget": "xpanel",
        "autoCreate": true,
        "planMap": {},
    })
}

fn build_whmcs_response(
    store: &StateStore,
    secret_opt: Option<String>,
) -> xpanel_core::Result<Value> {
    let existing = store.extended().read_value_if_exists("panel/whmcs.json")?;
    let state_label = if existing.is_some() {
        "saved"
    } else {
        "default"
    };
    let raw = existing.unwrap_or_else(|| json!({}));
    let default_settings = default_whmcs_settings_json();
    let settings_val = raw.get("settings").unwrap_or(&default_settings);
    let settings = json!({
        "enabled": settings_val.get("enabled").and_then(Value::as_bool)
            .or_else(|| raw.get("enabled").and_then(Value::as_bool))
            .unwrap_or(false),
        "whmcsUrl": settings_val.get("whmcsUrl").and_then(Value::as_str).unwrap_or(""),
        "allowedAddresses": settings_val.get("allowedAddresses").cloned().unwrap_or_else(|| json!([])),
        "ssoTarget": settings_val.get("ssoTarget").and_then(Value::as_str).unwrap_or("xpanel"),
        "autoCreate": settings_val.get("autoCreate").and_then(Value::as_bool).unwrap_or(true),
        "planMap": settings_val.get("planMap").cloned().unwrap_or_else(|| json!({})),
    });
    let token = raw
        .get("token")
        .cloned()
        .filter(|v| v.is_object())
        .unwrap_or(Value::Null);
    let updated_at = raw.get("updatedAt").cloned().unwrap_or(Value::Null);
    let rev_input = json!({ "settings": settings, "token": token, "updatedAt": updated_at });
    let revision = sha256_hex_bytes(rev_input.to_string().as_bytes());
    let plans = store.list_plans(None)?;
    let accounts = store.list_stored_accounts(None)?;
    let mut plan_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for acc in &accounts {
        *plan_counts.entry(acc.plan_id.as_str()).or_insert(0) += 1;
    }
    let plans_json: Vec<Value> = plans
        .into_iter()
        .map(|p| {
            let count = plan_counts.get(p.id.as_str()).copied().unwrap_or(0);
            json!({
                "id": p.id,
                "name": p.name,
                "accounts": count,
            })
        })
        .collect();
    let mut out = json!({
        "state": state_label,
        "settings": settings,
        "apiIdentifier": "xpanel-whmcs",
        "token": token,
        "updatedAt": updated_at,
        "revision": revision,
        "plans": plans_json,
    });
    if let Some(secret) = secret_opt
        && let Some(obj) = out.as_object_mut()
    {
        obj.insert("secret".to_owned(), Value::String(secret));
    }
    Ok(out)
}

fn build_external_auth_response(
    auth: &ExternalAuthFile,
    identities: &[xpanel_db::repos::identity_factors::ExternalIdentityRecord],
) -> Value {
    let revision = panel_config_revision(
        "external-auth",
        &serde_json::to_value(auth).unwrap_or(Value::Null),
    );
    let providers: Vec<Value> = auth
        .providers
        .iter()
        .map(|p| {
            json!({
                "id": p.id,
                "label": p.label,
                "issuer": p.issuer,
                "clientId": p.client_id,
                "entryPoints": p.entry_points,
            })
        })
        .collect();
    let id_views: Vec<Value> = identities
        .iter()
        .map(|i| {
            json!({
                "id": i.id,
                "principal": i.principal_id,
                "providerId": i.provider_id,
                "label": i.label.clone().unwrap_or_else(|| i.subject.clone()),
                "lastUsedAt": i.last_used_at,
            })
        })
        .collect();
    json!({
        "state": if auth.providers.is_empty() { "default" } else { "saved" },
        "revision": revision,
        "providers": providers,
        "redirectUris": {
            "xpanel": "/api/auth/oidc/callback",
            "xwhm": "/api/auth/oidc/callback",
        },
        "identities": id_views,
    })
}

fn format_sec_record_view<T: serde::Serialize>(
    kind: &str,
    rec: Option<xpanel_state::SecRecord<T>>,
    default_fn: fn() -> T,
) -> Value {
    match rec {
        Some(r) => {
            let policy_val = serde_json::to_value(&r.policy).unwrap_or(Value::Null);
            let rev = panel_config_revision(kind, &policy_val);
            json!({
                "state": "saved",
                "revision": rev,
                "policy": policy_val,
                "updatedAt": r.updated_at,
            })
        }
        None => {
            let policy_val = serde_json::to_value(default_fn()).unwrap_or(Value::Null);
            let rev = panel_config_revision(kind, &policy_val);
            json!({
                "state": "default",
                "revision": rev,
                "policy": policy_val,
                "updatedAt": Value::Null,
            })
        }
    }
}

fn build_sec_waf_response(store: &StateStore) -> xpanel_core::Result<Value> {
    Ok(format_sec_record_view(
        "waf",
        store.get_sec_waf()?,
        SecWafPolicy::default,
    ))
}

fn build_sec_waf_sites_response(store: &StateStore) -> xpanel_core::Result<Value> {
    Ok(format_sec_record_view(
        "waf-sites",
        store.get_sec_waf_sites()?,
        SecWafSites::default,
    ))
}

fn build_sec_flood_response(store: &StateStore) -> xpanel_core::Result<Value> {
    Ok(format_sec_record_view(
        "flood",
        store.get_sec_flood()?,
        SecFloodPolicy::default,
    ))
}

fn build_sec_compiler_response(store: &StateStore) -> xpanel_core::Result<Value> {
    let rec = store.get_sec_compiler_access()?;
    let mut base = format_sec_record_view("compiler-access", rec, SecCompilerAccessPolicy::default);
    let accounts: Vec<Value> = store
        .list_stored_accounts(None)?
        .into_iter()
        .map(|a| {
            json!({
                "id": a.id,
                "username": a.username,
                "jailedShell": a.shell == ShellAccess::Jailed,
            })
        })
        .collect();
    if let Some(obj) = base.as_object_mut() {
        obj.insert("accounts".to_owned(), Value::Array(accounts));
    }
    Ok(base)
}

fn build_sec_panel_access_response(
    store: &StateStore,
    client_addr: Value,
) -> xpanel_core::Result<Value> {
    let exists = store
        .extended()
        .read_value_if_exists("server/sec-panel-access.json")?
        .is_some();
    let rec = store.get_sec_panel_access()?;
    let policy_val = serde_json::to_value(&rec.policy).unwrap_or(Value::Null);
    let rev = panel_config_revision("panel-access", &policy_val);
    Ok(json!({
        "state": if exists { "saved" } else { "default" },
        "revision": rev,
        "policy": policy_val,
        "client": {
            "listener": "xwhm",
            "address": client_addr,
            "admitted": {
                "xpanel": true,
                "xwhm": true,
                "xmail": true,
            },
        },
        "enforcement": "api_listener",
    }))
}

fn build_sign_in_response(store: &StateStore, client_addr: Value) -> xpanel_core::Result<Value> {
    let view = store.get_sign_in_policy()?;
    let state = if view.state == "configured" {
        "saved"
    } else {
        "default"
    };
    let policy = view.policy.unwrap_or_default();
    Ok(json!({
        "state": state,
        "revision": view.revision,
        "policy": policy,
        "updatedAt": view.updated_at,
        "client": { "address": client_addr },
    }))
}

fn build_security_questions_response(store: &StateStore) -> xpanel_core::Result<Value> {
    let raw = store
        .extended()
        .read_value_if_exists("panel/security-questions.json")?;
    let verified = raw
        .as_ref()
        .and_then(|v| v.get("verifiedIpSignIn"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let policy = json!({ "verifiedIpSignIn": verified });
    let revision = panel_config_revision("security-questions", &policy);
    Ok(json!({
        "revision": revision,
        "policy": policy,
    }))
}

fn req_str_param<'a>(val: &'a Value, key: &str, msg: &str) -> xpanel_core::Result<&'a str> {
    val.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| XpanelError::new(ErrorCode::Validation, msg))
}

fn opt_str_param(val: &Value, key: &str) -> Option<String> {
    val.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn default_fpm_settings() -> FpmSettings {
    FpmSettings {
        mode: FpmMode::Ondemand,
        max_children: 8,
        start_servers: 2,
        min_spare_servers: 1,
        max_spare_servers: 4,
        max_requests: 500,
        process_idle_timeout_sec: 15,
    }
}

fn default_php_settings(store: &StateStore) -> PhpSettings {
    let version = store
        .get_server_settings()
        .ok()
        .flatten()
        .and_then(|s| s.settings.default_php_version)
        .unwrap_or_else(|| "8.3".to_owned());
    PhpSettings {
        version,
        handler: PhpHandler::Fpm,
        fpm: default_fpm_settings(),
        ini: BTreeMap::new(),
    }
}

fn default_resource_limits() -> ResourceLimits {
    ResourceLimits {
        disk_mb: Limit::Bounded(10_240),
        bandwidth_mb_month: Limit::Bounded(102_400),
        io_read_bps: Limit::Unlimited,
        io_write_bps: Limit::Unlimited,
        io_read_iops: Limit::Unlimited,
        io_write_iops: Limit::Unlimited,
        memory_mb: Limit::Bounded(2048),
        max_processes: Limit::Bounded(64),
        cpu_percent: Limit::Bounded(100),
    }
}

fn default_plan_caps() -> PlanCaps {
    PlanCaps {
        addon_domains: Limit::Bounded(5),
        alias_domains: Limit::Bounded(5),
        subdomains: Limit::Bounded(20),
        mailboxes: Limit::Bounded(25),
        forwarders: Limit::Bounded(25),
        mailing_lists: Limit::Bounded(5),
        ftp_accounts: Limit::Bounded(10),
        databases: Limit::Bounded(10),
        php_workers: Limit::Bounded(8),
    }
}

fn default_server_settings() -> ServerSettings {
    ServerSettings {
        hostname: "localhost".to_owned(),
        nameservers: vec!["ns1.localhost".to_owned(), "ns2.localhost".to_owned()],
        admin_email: "admin@localhost".to_owned(),
        engine: Engine::Apache,
        apache_mpm: ApacheMpm::Itk,
        panel_port: 2083,
        ssh_port: 22,
        nginx: xpanel_state::NginxWorkers {
            worker_processes: json!("auto"),
            worker_connections: 1024,
            worker_rlimit_nofile: 4096,
            multi_accept: true,
            keepalive_timeout_sec: 65,
        },
        apache: xpanel_state::ApacheWorkers {
            start_servers: 2,
            min_spare_servers: 2,
            max_spare_servers: 5,
            max_request_workers: 150,
            max_connections_per_child: 1000,
            server_limit: 256,
        },
        backend_port: 12083,
        backend_tls_port: 12443,
        default_site: None,
        default_php_version: Some("8.3".to_owned()),
        php_function_exceptions: None,
        web: None,
        ftp: None,
        ssh: None,
        default_ttl: Some(3600),
    }
}

fn parse_reseller_id_or_none(caller: Option<&CallerContext>) -> Option<String> {
    caller.and_then(|c| match &c.principal {
        Principal::Reseller { id, .. } => Some(id.clone()),
        _ => None,
    })
}

fn personal_preferences_view(raw: Option<Value>) -> Value {
    let rev = sha256_hex_bytes(
        serde_json::to_string(&json!({ "exists": raw.is_some(), "raw": raw }))
            .unwrap_or_default()
            .as_bytes(),
    );
    let prefs = raw.clone().unwrap_or_else(|| {
        json!({
            "locale": Value::Null,
            "noticePosition": "bottom-right",
            "notifications": { "disk": true, "bandwidth": true, "announcements": true },
            "onboardingDismissed": false,
            "timeZone": Value::Null,
        })
    });
    json!({
        "state": if raw.is_some() { "saved" } else { "default" },
        "locale": prefs.get("locale").cloned().unwrap_or(Value::Null),
        "noticePosition": prefs.get("noticePosition").cloned().unwrap_or_else(|| json!("bottom-right")),
        "notifications": prefs.get("notifications").cloned().unwrap_or_else(|| json!({ "disk": true, "bandwidth": true, "announcements": true })),
        "onboardingDismissed": prefs.get("onboardingDismissed").and_then(Value::as_bool).unwrap_or(false),
        "timeZone": prefs.get("timeZone").cloned().unwrap_or(Value::Null),
        "inheritedLocale": Value::Null,
        "choices": {
            "locales": ["en", "ar"],
            "positions": ["top-right", "top-left", "bottom-right", "bottom-left", "center"],
            "timeZones": ["UTC", "local", "Africa/Cairo", "Asia/Amman", "Asia/Gaza", "Asia/Riyadh", "Asia/Dubai", "Europe/London", "Europe/Berlin", "America/New_York", "America/Chicago", "America/Los_Angeles", "Asia/Tokyo", "Australia/Sydney"],
        },
        "revision": rev,
        "updatedAt": prefs.get("updatedAt").cloned().unwrap_or(Value::Null),
    })
}

fn read_account_scoped_ext(
    store: &StateStore,
    bucket: &str,
    params: &Value,
    default: Value,
) -> xpanel_core::Result<Value> {
    let rel = if let Some(aid) = params.get("accountId").and_then(Value::as_str) {
        format!("{bucket}/{aid}.json")
    } else {
        format!("{bucket}/global.json")
    };
    store.extended().read_or_default(&rel, default)
}

fn write_account_scoped_ext(
    store: &StateStore,
    bucket: &str,
    params: &Value,
    payload: &Value,
) -> xpanel_core::Result<()> {
    let rel = if let Some(aid) = params.get("accountId").and_then(Value::as_str) {
        format!("{bucket}/{aid}.json")
    } else {
        format!("{bucket}/global.json")
    };
    store.extended().write_json(&rel, payload)
}

fn account_workspace_view(
    store: &StateStore,
    account_id: &str,
    include_trashed: bool,
) -> xpanel_core::Result<Value> {
    let acc = store
        .get_account_by_id(account_id)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let plan = store.get_plan(&acc.plan_id)?;
    let feature_list = match &plan {
        Some(p) => store.get_feature_list(&p.feature_list_id)?,
        None => None,
    };
    let domains = store.list_domains(Some(&acc.id))?;
    let service_users = store.list_service_users(Some(&acc.id))?;
    let mut databases = store.list_databases(Some(&acc.id))?;
    if !include_trashed {
        databases.retain(|d| d.trashed_at.is_none());
    }
    let db_users = store.list_database_users(Some(&acc.id))?;
    let certificates = store.list_certificates(Some(&acc.id))?;
    let cron_jobs = store.list_cron_jobs(Some(&acc.id))?;
    let auth = store.authority()?;
    Ok(json!({
        "account": Account::from(&acc),
        "storedAccount": acc,
        "plan": plan,
        "featureList": feature_list,
        "domains": domains,
        "serviceUsers": service_users,
        "databases": databases,
        "databaseUsers": db_users,
        "certificates": certificates,
        "cronJobs": cron_jobs,
        "revision": auth.revision,
    }))
}

fn domain_workspace_view(store: &StateStore, account_id: &str) -> xpanel_core::Result<Value> {
    let acc = store
        .get_account_by_id(account_id)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let plan_opt = store.get_plan(&acc.plan_id)?;
    let (addon_limit, alias_limit, sub_limit) = match &plan_opt {
        Some(p) => {
            let eff = xpanel_state::validate::effective_plan(p, &acc);
            (
                eff.caps.addon_domains,
                eff.caps.alias_domains,
                eff.caps.subdomains,
            )
        }
        None => (Limit::Unlimited, Limit::Unlimited, Limit::Unlimited),
    };
    let domains = store.list_domains(Some(&acc.id))?;
    let service_users = store.list_stored_service_users(Some(&acc.id))?;
    let limits = json!({
        "addonDomains": addon_limit,
        "aliasDomains": alias_limit,
        "subdomains": sub_limit,
    });
    let removals: Vec<Value> = domains
        .iter()
        .map(|d| {
            let child_count = domains
                .iter()
                .filter(|other| other.parent_id.as_deref() == Some(d.id.as_str()))
                .count();
            let service_user_count = service_users.iter().filter(|u| u.domain_id == d.id).count();
            let can_remove = d.kind != xpanel_core::DomainKind::Primary
                && child_count == 0
                && service_user_count == 0;
            json!({
                "domainId": d.id,
                "childCount": child_count,
                "serviceUserCount": service_user_count,
                "canRemove": can_remove,
            })
        })
        .collect();
    let rev_payload = json!({
        "namespace": "domains-workspace",
        "accountId": acc.id,
        "home": acc.home,
        "domains": domains,
        "limits": limits,
        "serviceUsers": service_users
            .iter()
            .map(|u| (&u.id, &u.domain_id))
            .collect::<Vec<_>>(),
    });
    let revision = sha256_hex_bytes(rev_payload.to_string().as_bytes());
    Ok(json!({
        "context": {
            "accountId": acc.id,
            "home": acc.home,
        },
        "revision": revision,
        "domains": domains,
        "limits": limits,
        "removals": removals,
        "application": {
            "status": "unverified",
            "targetVerified": false,
        },
    }))
}

fn team_view(store: &StateStore, account_id: &str) -> xpanel_core::Result<Value> {
    let acc = store
        .get_account_by_id(account_id)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let team = store.get_account_team(&acc.id)?;
    let rev = sha256_hex_bytes(
        serde_json::to_string(&team.members)
            .unwrap_or_else(|_| "[]".to_owned())
            .as_bytes(),
    );
    Ok(json!({
        "state": if team.members.is_empty() { "default" } else { "configured" },
        "revision": rev,
        "members": team.members,
        "account": {
            "id": acc.id,
            "username": acc.username,
            "primaryDomain": acc.primary_domain,
        },
        "signIn": { "available": true },
        "limits": {
            "roleHolders": 7,
            "roleHoldersUsed": team.members.len(),
        },
    }))
}

fn parse_team_roles(val: &Value) -> xpanel_core::Result<Vec<TeamRole>> {
    let arr = val.as_array().filter(|a| !a.is_empty()).ok_or_else(|| {
        XpanelError::new(ErrorCode::Validation, "at least one team role is required")
    })?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "team role must be a string"))?;
        let role = match s {
            "administrator" => TeamRole::Administrator,
            "database" => TeamRole::Database,
            "email" => TeamRole::Email,
            "web" => TeamRole::Web,
            _ => {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    format!("unsupported team role: {s}"),
                ));
            }
        };
        if !seen.insert(s.to_owned()) {
            return Err(XpanelError::new(
                ErrorCode::Validation,
                "duplicate team roles are not permitted",
            ));
        }
        out.push(role);
    }
    Ok(out)
}

fn admin_preferences_view(raw: Option<Value>, principal_id: &str) -> Value {
    let default_prefs = json!({
        "language": "en",
        "theme": "light",
        "density": "comfortable",
    });
    let rev = sha256_hex_bytes(
        serde_json::to_string(&json!({
            "namespace": "administrator-preferences:v1",
            "principalId": principal_id,
            "value": raw.clone().unwrap_or(Value::Null),
        }))
        .unwrap_or_default()
        .as_bytes(),
    );
    match raw {
        None => json!({
            "state": "default",
            "preferences": default_prefs,
            "updatedAt": Value::Null,
            "revision": rev,
            "application": "next_navigation",
        }),
        Some(obj) => json!({
            "state": "saved",
            "preferences": {
                "language": obj.get("language").and_then(Value::as_str).unwrap_or("en"),
                "theme": obj.get("theme").and_then(Value::as_str).unwrap_or("light"),
                "density": obj.get("density").and_then(Value::as_str).unwrap_or("comfortable"),
            },
            "updatedAt": obj.get("updatedAt").cloned().unwrap_or(Value::Null),
            "revision": rev,
            "application": "next_navigation",
        }),
    }
}

fn dispatch_store_read(store: &StateStore, op: &str, params: &Value) -> xpanel_core::Result<Value> {
    let caller = caller_from_params(params);
    let reseller_id = reseller_owner_filter(caller.as_ref());
    let aid_param = params.get("accountId").and_then(Value::as_str);

    let val = match op {
        "ui_preferences.get" => {
            let Some(ref c) = caller else {
                return Err(XpanelError::new(
                    ErrorCode::Unauthenticated,
                    "caller required",
                ));
            };
            let rel = preference_state_path(c, "ui");
            store.read_json_value(&rel)?.unwrap_or_else(|| json!({}))
        }
        "personal_preferences.get" => {
            let Some(ref c) = caller else {
                return Err(XpanelError::new(
                    ErrorCode::Unauthenticated,
                    "caller required",
                ));
            };
            let rel = preference_state_path(c, "personal");
            let raw = store.read_json_value(&rel)?;
            personal_preferences_view(raw)
        }
        "admin_preferences.get" => {
            let Some(ref c) = caller else {
                return Err(XpanelError::new(
                    ErrorCode::Unauthenticated,
                    "caller required",
                ));
            };
            let pid = c.principal_id().to_ascii_lowercase();
            let raw = store
                .extended()
                .read_value_if_exists(&format!("preferences/{pid}.json"))?;
            admin_preferences_view(raw, &pid)
        }
        "admin_favorites.get" => {
            let pid = caller
                .as_ref()
                .map(|c| c.principal_id().to_ascii_lowercase())
                .unwrap_or_else(|| "root".to_owned());
            store.extended().read_or_default(
                &format!("admin/favorites/{pid}.json"),
                json!({ "items": [], "favorites": [] }),
            )?
        }
        "admin_notifications.list" => {
            let pid = caller
                .as_ref()
                .map(|c| c.principal_id().to_ascii_lowercase())
                .unwrap_or_else(|| "root".to_owned());
            store.extended().read_or_default(
                &format!("admin/notifications/{pid}.json"),
                json!({ "notifications": [], "readIds": [] }),
            )?
        }
        "account.workspace" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let include_trashed = params
                .get("includeTrashed")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            account_workspace_view(store, aid, include_trashed)?
        }
        "account.preferences.get" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let acc = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            let rev = panel_config_revision(
                "account-preferences",
                &json!({ "accountId": acc.id, "contactEmail": acc.contact_email }),
            );
            json!({
                "context": { "accountId": acc.id },
                "preferences": { "contactEmail": acc.contact_email },
                "accountId": acc.id,
                "username": acc.username,
                "contactEmail": acc.contact_email,
                "revision": rev,
            })
        }
        "account.databases" | "databases.list_scoped" => {
            let aid = aid_param
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "accountId is required"))?;
            let include_trashed = params
                .get("includeTrashed")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut databases = store.list_databases(Some(aid))?;
            if !include_trashed {
                databases.retain(|d| d.trashed_at.is_none());
            }
            let database_users = store.list_database_users(Some(aid))?;
            json!({ "databases": databases, "databaseUsers": database_users })
        }
        "database_users.list" => {
            let users = if let Some(aid) = aid_param {
                store.list_database_users(Some(aid))?
            } else {
                match caller.as_ref().map(|c| &c.principal) {
                    Some(Principal::Root { .. }) => store.list_database_users(None)?,
                    Some(Principal::Reseller { id: rid, .. }) => {
                        let owned_ids: HashSet<String> = store
                            .list_stored_accounts(None)?
                            .into_iter()
                            .filter(|a| a.owner_id.as_deref() == Some(rid.as_str()))
                            .map(|a| a.id)
                            .collect();
                        store
                            .list_database_users(None)?
                            .into_iter()
                            .filter(|u| owned_ids.contains(&u.account_id))
                            .collect()
                    }
                    _ => {
                        return Err(XpanelError::new(
                            ErrorCode::Validation,
                            "accountId is required",
                        ));
                    }
                }
            };
            json!({ "users": users, "databaseUsers": users })
        }
        "databases.remote_hosts.get" | "account.db_remote_access.get" => {
            let aid = aid_param
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "accountId is required"))?;
            workspace_views::build_db_remote_access(store, aid)?
        }
        "account.databases.sql_preview" => {
            let aid = aid_param
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "accountId is required"))?;
            let dbs = store.list_databases(Some(aid))?;
            json!({ "databases": dbs, "preview": params.get("body").cloned().unwrap_or_else(|| json!({})) })
        }
        "account.pg.workspace" => {
            let aid = aid_param
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "accountId is required"))?;
            let acc = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            let saved_dbs = store.list_postgresql_databases(Some(aid))?;
            let saved_users = store.list_postgresql_users(Some(aid))?;
            let max_dbs = store
                .get_plan(&acc.plan_id)?
                .and_then(|p| match p.caps.databases {
                    Limit::Bounded(n) => Some(n),
                    Limit::Unlimited => None,
                });
            let active_count = saved_dbs.iter().filter(|d| d.trashed_at.is_none()).count();
            json!({
                "context": { "accountId": acc.id, "username": acc.username },
                "observedAt": now_iso_utc(),
                "state": "unavailable",
                "version": Value::Null,
                "databases": [],
                "roles": [],
                "provisioning": "unavailable",
                "saved": {
                    "databases": saved_dbs,
                    "users": saved_users,
                    "limit": { "used": active_count, "max": max_dbs },
                },
                "users": saved_users,
            })
        }
        "account.domains.certificate" => {
            let aid = aid_param
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "accountId is required"))?;
            let did = req_str_param(params, "domainId", "domainId is required")?;
            let dom = store
                .get_domain_by_id(did)?
                .filter(|d| d.account_id == aid)
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
            let cert = match &dom.certificate_id {
                Some(cid) => store.get_certificate(cid)?,
                None => None,
            };
            json!({ "domain": dom, "certificate": cert })
        }
        "domains.workspace" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            domain_workspace_view(store, aid)?
        }
        "domains.list" | "domains.list_scoped" => {
            let domains = if let Some(aid) = aid_param {
                store.list_domains(Some(aid))?
            } else if let Some(ref rid) = reseller_id {
                let allowed_ids: HashSet<String> = store
                    .list_stored_accounts(Some(&xpanel_state::AccountFilter {
                        owner_id: Some(Some(rid.clone())),
                        ..Default::default()
                    }))?
                    .into_iter()
                    .map(|a| a.id)
                    .collect();
                store
                    .list_domains(None)?
                    .into_iter()
                    .filter(|d| allowed_ids.contains(&d.account_id))
                    .collect()
            } else {
                store.list_domains(None)?
            };
            json!({ "domains": domains })
        }
        "domains.custom_config.get" => {
            let did = req_str_param(params, "domainId", "domainId is required")?;
            let dom = store
                .get_domain_by_id(did)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
            let cfg = store.get_domain_custom_config(did)?;
            json!({ "domain": dom, "customConfig": cfg })
        }
        "domains.site_settings.get" => {
            let did = req_str_param(params, "domainId", "domainId is required")?;
            let dom = store
                .get_domain_by_id(did)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
            json!({
                "domain": dom,
                "site": dom.site,
                "php": dom.php,
                "forceHttps": dom.force_https,
                "quota": { "state": "unavailable" },
            })
        }
        "domains.reverse_proxy.get" => {
            let did = req_str_param(params, "domainId", "domainId is required")?;
            let dom = store
                .get_domain_by_id(did)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
            json!({ "domain": dom, "upstream": dom.upstream, "proxy": dom.proxy })
        }
        "domains.htaccess.get" => {
            let did = req_str_param(params, "domainId", "domainId is required")?;
            let dom = store
                .get_domain_by_id(did)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
            workspace_views::build_domain_htaccess(store, &dom)?
        }
        "domains.web_directives.get" => {
            let did = req_str_param(params, "domainId", "domainId is required")?;
            let kind = params
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("nginx");
            let dom = store
                .get_domain_by_id(did)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
            workspace_views::build_domain_web_directives(store, &dom, kind)?
        }
        "accounts.list_scoped" | "accounts.list_with_usage" => {
            let filter = reseller_id.as_ref().map(|rid| xpanel_state::AccountFilter {
                owner_id: Some(Some(rid.clone())),
                ..Default::default()
            });
            let accounts = store.list_stored_accounts(filter.as_ref())?;
            json!({ "accounts": accounts, "revision": store.authority()?.revision })
        }
        "accounts.admin.get" => {
            let accounts = store.list_stored_accounts(None)?;
            json!({ "accounts": accounts, "revision": store.authority()?.revision })
        }
        "accounts.disk_quotas" => {
            let filter = reseller_id.as_ref().map(|rid| xpanel_state::AccountFilter {
                owner_id: Some(Some(rid.clone())),
                ..Default::default()
            });
            let accounts = store.list_stored_accounts(filter.as_ref())?;
            let quota_state = store.extended().get_quota_state()?;
            json!({ "accounts": accounts, "quotaState": quota_state })
        }
        "accounts.health" => {
            let filter = reseller_id.as_ref().map(|rid| xpanel_state::AccountFilter {
                owner_id: Some(Some(rid.clone())),
                ..Default::default()
            });
            let accounts = store.list_stored_accounts(filter.as_ref())?;
            let domains = store.list_domains(None)?;
            json!({ "accounts": accounts, "domainCount": domains.len() })
        }
        "accounts.preflight" => {
            let q = parse_query_map(params.get("query").and_then(Value::as_str).unwrap_or(""));
            workspace_views::build_accounts_preflight(store, caller.as_ref(), &q)?
        }
        "accounts.bandwidth.custom" => store
            .extended()
            .read_or_default("accounts/bandwidth-custom.json", json!({ "overrides": [] }))?,
        "accounts.skeleton.get" => {
            workspace_views::build_accounts_skeleton(store, reseller_id.as_deref())?
        }
        "accounts.web_templates.get" => {
            workspace_views::build_accounts_web_templates(store, reseller_id.as_deref())?
        }
        "accounts.enhancements.list" | "server.account_enhancements.get" => {
            workspace_views::build_account_enhancements(store, reseller_id.as_deref())?
        }
        "plans.list" => {
            let plans = store.list_plans(None)?;
            let scoped: Vec<Plan> = match reseller_id {
                Some(ref rid) => plans
                    .into_iter()
                    .filter(|p| p.owner_id.is_none() || p.owner_id.as_deref() == Some(rid.as_str()))
                    .collect(),
                None => plans,
            };
            json!({ "plans": scoped })
        }
        "feature_lists.list" => {
            let lists = store.list_feature_lists(None)?;
            let scoped: Vec<FeatureList> = match reseller_id {
                Some(ref rid) => lists
                    .into_iter()
                    .filter(|f| f.owner_id.is_none() || f.owner_id.as_deref() == Some(rid.as_str()))
                    .collect(),
                None => lists,
            };
            json!({ "featureLists": scoped })
        }
        "resellers.list" => json!({ "resellers": store.list_resellers()? }),
        "resellers.usage" => {
            let resellers = store.list_resellers()?;
            let mut usage_map = Map::new();
            for r in &resellers {
                if let Ok(u) = store.reseller_usage(&r.id) {
                    usage_map.insert(r.id.clone(), serde_json::to_value(u).unwrap_or(Value::Null));
                }
            }
            json!({ "resellers": resellers, "usage": usage_map })
        }
        "resellers.acl_lists.get" => json!({ "aclLists": store.list_reseller_acl_lists()? }),
        "resellers.web_stats.get" => store.extended().read_or_default(
            "resellers/web-stats.json",
            json!({ "enabled": false, "resellers": {} }),
        )?,
        "service_users.list" | "service_users.list_scoped" => {
            json!({ "serviceUsers": store.list_service_users(aid_param)? })
        }
        "dns.zones.list" => json!({ "zones": store.list_zones(aid_param)? }),
        "dns.dnssec.get" => {
            let zone_name = req_str_param(params, "zone", "zone name is required")?;
            let zone = store
                .get_zone(zone_name)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "DNS zone not found"))?;
            let dnssec = store.extended().read_or_default(
                &format!("dns/dnssec/{}.json", zone.name),
                json!({ "zone": zone.name, "enabled": false, "records": [] }),
            )?;
            json!({ "zone": zone.name, "dnssec": dnssec })
        }
        "dns.zone_file.get" => {
            let zone_name = req_str_param(params, "zone", "zone name is required")?;
            let zone = store
                .get_zone(zone_name)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "DNS zone not found"))?;
            let mut lines = vec![
                format!("$ORIGIN {}.", zone.name),
                format!("; serial {}", zone.serial),
            ];
            for rec in &zone.records {
                let prio = rec.priority.map(|p| format!("{p} ")).unwrap_or_default();
                lines.push(format!(
                    "{} {} IN {:?} {}{}",
                    rec.name, rec.ttl, rec.r#type, prio, rec.content
                ));
            }
            json!({ "zone": zone, "zoneFile": lines.join("\n") })
        }
        "dns.templates.get" => json!({ "templates": store.extended().list_dns_templates()? }),
        "certificates.list" => {
            workspace_views::build_certificate_workspace(store, caller.as_ref(), aid_param, "")?
        }
        "certificate_workspace.get" | "certificate_workspace.sub" => {
            let sub = params.get("path").and_then(Value::as_str).unwrap_or("");
            workspace_views::build_certificate_workspace(store, caller.as_ref(), None, sub)?
        }
        "cron.list" => workspace_views::build_account_cron(store, aid_param)?,
        "cron.mailto.get" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let saved = store.extended().read_or_default(
                &format!("cron/mailto/{aid}.json"),
                json!({ "mailto": Value::Null, "mode": "failures" }),
            )?;
            let mailto = saved
                .get("mailto")
                .filter(|v| !v.is_null() && v.as_str() != Some(""))
                .cloned()
                .unwrap_or(Value::Null);
            let mode = saved
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("failures");
            let rev = panel_config_revision(&format!("cron-mailto-{aid}"), &saved);
            json!({
                "mailto": mailto,
                "mode": mode,
                "updatedAt": saved.get("updatedAt").cloned().unwrap_or(Value::Null),
                "revision": rev,
            })
        }
        "cron.preview" | "cron.compat" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            json!({ "jobs": store.list_cron_jobs(Some(aid))?, "preview": params.get("body").cloned().unwrap_or(Value::Null) })
        }
        "dynamic_dns.list" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            workspace_views::build_account_dynamic_dns(store, aid)?
        }
        "backups.destinations.list" => {
            json!({ "destinations": store.extended().list_backup_destinations()? })
        }
        "backups.schedule.get" => json!({ "schedule": store.extended().get_backup_schedule()? }),
        "backups.snapshots.list" | "backups.files.list" => {
            let mut snapshots = store.extended().list_backup_snapshots(aid_param)?;
            if aid_param.is_none() {
                match caller.as_ref().map(|c| &c.principal) {
                    Some(Principal::Root { .. }) => {}
                    Some(Principal::Reseller { id: rid, .. }) => {
                        let owned_ids: HashSet<String> = store
                            .list_stored_accounts(None)?
                            .into_iter()
                            .filter(|a| a.owner_id.as_deref() == Some(rid.as_str()))
                            .map(|a| a.id)
                            .collect();
                        snapshots.retain(|s| owned_ids.contains(&s.account_id));
                    }
                    Some(Principal::User { account_id, .. }) => {
                        snapshots.retain(|s| &s.account_id == account_id);
                    }
                    None => {
                        return Err(XpanelError::new(
                            ErrorCode::Forbidden,
                            "caller context is required",
                        ));
                    }
                }
            }
            json!({ "snapshots": snapshots, "files": [] })
        }
        "backups.workspace.get" | "backups.workspace.dispatch" => {
            if !caller.as_ref().is_some_and(|c| c.is_root()) {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "root role is required",
                ));
            }
            let sub = if op == "backups.workspace.dispatch" {
                Some(params.get("path").and_then(Value::as_str).unwrap_or(""))
            } else {
                None
            };
            workspace_views::build_backups_workspace(store, sub)?
        }
        "transfers.convert_addon.get" => workspace_views::build_transfers_convert_addon(store)?,
        "transfers.credentials.list" => workspace_views::build_transfers_credentials(store)?,
        "transfers.sessions.list" => workspace_views::build_transfers_sessions(store)?,
        "transfers.source.inventory" => store
            .extended()
            .read_or_default("transfers/inventory.json", json!({ "accounts": [] }))?,
        "firewall.get" | "firewall.export" => {
            let mut val = serde_json::to_value(store.get_firewall_state()?).unwrap_or(Value::Null);
            if let Some(obj) = val.as_object_mut() {
                obj.entry("session".to_owned())
                    .or_insert_with(|| json!({ "ip": Value::Null }));
                obj.entry("pending".to_owned()).or_insert(Value::Null);
                obj.entry("confirmWindowSeconds".to_owned())
                    .or_insert_with(|| json!(60));
            }
            val
        }
        "firewall.staged.get" => store.extended().read_or_default(
            "firewall/staged.json",
            json!({ "staged": false, "rules": [] }),
        )?,
        "firewall.prefix_lists.get" => {
            let name = req_str_param(params, "name", "prefix list name is required")?;
            let fw = store.get_firewall_state()?;
            let list = fw
                .prefix_lists
                .into_iter()
                .find(|l| l.name == name)
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "prefix list not found"))?;
            json!({
                "name": list.name,
                "entries": list.entries,
                "prefixList": {
                    "name": list.name,
                    "entries": list.entries,
                },
            })
        }
        "ips.list" => json!({ "ips": store.get_ip_pool()? }),
        "ips.usage" => workspace_views::build_ips_usage(store)?,
        "server.ips.overview" => workspace_views::build_server_ips_overview(store)?,
        "ips.ranges.get" => json!({ "ranges": store.get_ipv6_ranges()? }),
        "mail.ips.get" => serde_json::to_value(store.get_mail_ip_config()?).unwrap_or(Value::Null),
        "mail.domain_forwarders.list" => {
            let aid = caller.as_ref().and_then(|c| c.account_id());
            json!({ "forwarders": store.extended().list_domain_forwarders(aid)? })
        }
        "mail.forwarders.list" => {
            let aid = caller.as_ref().and_then(|c| c.account_id());
            json!({ "forwarders": store.extended().list_email_forwarders(aid)? })
        }
        "mail.mailing_lists.list" | "server.mailing_lists.list" => {
            let aid = caller.as_ref().and_then(|c| c.account_id());
            json!({ "lists": store.extended().list_mailing_lists(aid)? })
        }
        "mail.mailing_lists.moderation.get" => {
            let id = req_str_param(params, "id", "mailing list id is required")?;
            let list = store
                .extended()
                .get_mailing_list(id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "mailing list not found"))?;
            let saved = store.extended().read_or_default(
                &format!("mail/mailing-lists-moderation/{id}.json"),
                json!({}),
            )?;
            let moderation = saved
                .get("moderation")
                .and_then(Value::as_str)
                .unwrap_or("open")
                .to_owned();
            let self_sub = saved
                .get("selfSubscription")
                .and_then(Value::as_str)
                .unwrap_or("closed")
                .to_owned();
            let policy = saved.get("policy").cloned().unwrap_or_else(|| {
                json!({
                    "moderators": [],
                    "moderatedMembers": [],
                    "allowedSenders": [],
                    "blockedSenders": [],
                    "maxMessageKb": 10240,
                    "notifySender": true
                })
            });
            let rev_payload = json!({
                "namespace": "list-moderation:v1",
                "id": list.id,
                "members": list.members,
                "moderation": moderation,
                "selfSubscription": self_sub,
                "policy": policy,
            });
            let revision = sha256_hex_bytes(rev_payload.to_string().as_bytes());
            let gated = moderation != "open";
            json!({
                "id": list.id,
                "address": list.list_address,
                "members": list.members,
                "moderation": moderation,
                "selfSubscription": self_sub,
                "policy": policy,
                "revision": revision,
                "gated": gated,
                "list": list,
                "queue": [],
            })
        }
        "mail.filters.list" | "mail.filters.test" => {
            let aid = caller.as_ref().and_then(|c| c.account_id());
            json!({ "filters": store.extended().list_email_filters(aid)? })
        }
        "mail.spam_settings.get" => {
            let aid = caller
                .as_ref()
                .and_then(|c| c.account_id())
                .unwrap_or("global");
            serde_json::to_value(store.extended().get_spam_settings(aid)?).unwrap_or(Value::Null)
        }
        "mail.default_addresses.get" => {
            let aid = caller
                .as_ref()
                .and_then(|c| c.account_id())
                .unwrap_or("global");
            store.extended().read_or_default(
                &format!("mail/default-addresses/{aid}.json"),
                json!({ "rules": [] }),
            )?
        }
        "mail.autoresponders.get" => {
            let aid = caller
                .as_ref()
                .and_then(|c| c.account_id())
                .unwrap_or("global");
            store.extended().read_or_default(
                &format!("mail/autoresponders/{aid}.json"),
                json!({ "autoresponders": [] }),
            )?
        }
        "mail.quarantine.list" => {
            let aid = caller
                .as_ref()
                .and_then(|c| c.account_id())
                .unwrap_or("global");
            store.extended().read_or_default(
                &format!("mail/quarantine/{aid}.json"),
                json!({ "messages": [] }),
            )?
        }
        "mail.boxtrapper.list" => {
            let aid = aid_param
                .or_else(|| caller.as_ref().and_then(|c| c.account_id()))
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "accountId is required"))?;
            if let Some(ref rid) = reseller_id {
                let acct = store
                    .get_account_by_id(aid)?
                    .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
                if acct.owner_id.as_deref() != Some(rid.as_str()) {
                    return Err(XpanelError::new(
                        ErrorCode::Forbidden,
                        "account is outside your scope",
                    ));
                }
            }
            let mut users: Vec<String> = store
                .list_service_users(Some(aid))?
                .into_iter()
                .filter(|su| su.services.email)
                .map(|su| su.login.to_ascii_lowercase())
                .collect();
            users.sort();
            users.dedup();
            users.truncate(1000);
            let mailboxes: Vec<Value> = users
                .into_iter()
                .map(|mbx| {
                    let mut stem = String::with_capacity(mbx.len() + 8);
                    for b in mbx.bytes() {
                        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                            stem.push(b as char);
                        } else {
                            stem.push_str(&format!("%{:02X}", b));
                        }
                    }
                    let enabled = store
                        .extended()
                        .read_value_if_exists(&format!("webmail/boxtrapper/{stem}.json"))
                        .ok()
                        .flatten()
                        .and_then(|v| v.get("enabled").and_then(Value::as_bool))
                        .unwrap_or(false);
                    json!({ "mailbox": mbx, "enabled": enabled })
                })
                .collect();
            json!({ "mailboxes": mailboxes })
        }
        "mail.boxtrapper.get" => {
            return Err(XpanelError::new(
                ErrorCode::EngineUnavailable,
                "BoxTrapper mailbox inspection must be routed through the host agent",
            ));
        }
        "account.email.compat" | "account.mailx.dispatch" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let path = params.get("path").and_then(Value::as_str).unwrap_or("");
            workspace_views::build_account_mailx_dispatch(store, aid, path)?
        }
        "server.mail.dispatch" => {
            let path = params.get("path").and_then(Value::as_str).unwrap_or("");
            workspace_views::build_server_mail_dispatch(store, path)?
        }
        "server.mail_log.delivery" => {
            let mut records = store.extended().list_delivery_records(None)?;
            match caller.as_ref().map(|c| &c.principal) {
                Some(Principal::Root { .. }) => {}
                Some(Principal::Reseller { id: rid, .. }) => {
                    let owned_ids: HashSet<String> = store
                        .list_stored_accounts(None)?
                        .into_iter()
                        .filter(|a| a.owner_id.as_deref() == Some(rid.as_str()))
                        .map(|a| a.id)
                        .collect();
                    records.retain(|r| owned_ids.contains(&r.account_id));
                }
                _ => {
                    return Err(XpanelError::new(
                        ErrorCode::Forbidden,
                        "administrator access is required",
                    ));
                }
            }
            json!({ "records": records })
        }
        "server.mail_quality.get" | "server.mail_quality.check" => {
            store.extended().read_or_default(
                "mail/quality.json",
                json!({ "checks": [], "dkim": true, "spf": true, "dmarc": true }),
            )?
        }
        "server.mail_reports.send_limits.get" => store.extended().read_or_default(
            "mail/send-limits.json",
            json!({ "maxPerHour": 250, "perDomain": {} }),
        )?,
        "server.mail_server.page" => {
            let page = params.get("page").and_then(Value::as_str).unwrap_or("");
            workspace_views::build_mail_server_page(store, page)?
        }
        "server.mailx.get" | "server.mailx.preview" => {
            let section = params.get("section").and_then(Value::as_str).unwrap_or("");
            workspace_views::build_server_mailx_section(store, section)?
        }
        "team.list" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            team_view(store, aid)?
        }
        "announcements.for_account" => {
            let saved = store.extended().read_or_default(
                "accounts/announcements.json",
                json!({ "announcements": [] }),
            )?;
            let dismissed = if let Some(aid) = aid_param {
                store.extended().read_or_default(
                    &format!("accounts/announcement-dismissals/{aid}.json"),
                    json!({ "dismissedIds": [] }),
                )?
            } else {
                json!({ "dismissedIds": [] })
            };
            json!({ "announcements": saved.get("announcements").cloned().unwrap_or_else(|| json!([])), "dismissedIds": dismissed.get("dismissedIds").cloned().unwrap_or_else(|| json!([])) })
        }
        "server.announcements.list" => store.extended().read_or_default(
            "accounts/announcements.json",
            json!({ "announcements": [] }),
        )?,
        "plugins.for_account" | "server.plugins.list" | "server.plan_features.plugins" => store
            .extended()
            .read_or_default("plugins/installed.json", json!({ "plugins": [] }))?,
        "autossl.scheduler" => workspace_views::build_autossl_scheduler(store)?,
        "staging.list" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            workspace_views::build_staging_list(store, aid)?
        }
        "staging.get" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let id = req_str_param(params, "id", "app id is required")?;
            let app = store
                .extended()
                .get_installed_app(aid, id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "staged app not found"))?;
            json!({ "app": app })
        }
        "containers.project" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            json!({ "containers": store.extended().list_containers(aid)? })
        }
        "cache.project" | "account.edge_cache.get" => {
            let aid = aid_param.unwrap_or("global");
            workspace_views::build_account_edge_cache(store, aid)?
        }
        "account.waf.get" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            workspace_views::build_account_waf(store, aid)?
        }
        "account.ip_blocker.get" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            workspace_views::build_account_ip_blocker(store, aid)?
        }
        "account.leech_protection.get" => read_account_scoped_ext(
            store,
            "web/leech-protection",
            params,
            json!({ "entries": [] }),
        )?,
        "account.php_ini.get" | "account.php_ini.preview" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let domains = store.list_domains(Some(aid))?;
            json!({ "domains": domains, "overrides": read_account_scoped_ext(store, "web/php-ini", params, json!({ "directives": {} }))? })
        }
        "account.proxy_projects.list" => read_account_scoped_ext(
            store,
            "web/proxy-projects",
            params,
            json!({ "projects": [] }),
        )?,
        "account.proxy_projects.get" => {
            let all = read_account_scoped_ext(
                store,
                "web/proxy-projects",
                params,
                json!({ "projects": [] }),
            )?;
            let id = req_str_param(params, "id", "project id is required")?;
            let proj = all
                .get("projects")
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter()
                        .find(|p| p.get("id").and_then(Value::as_str) == Some(id))
                })
                .cloned()
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "proxy project not found"))?;
            json!({ "project": proj })
        }
        "account.proxy_rules.list" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let domains = store.list_domains(Some(aid))?;
            let rules: Vec<Value> = domains
                .into_iter()
                .filter(|d| d.proxy.is_some() || d.upstream.is_some())
                .map(|d| json!({ "domainId": d.id, "domain": d.name, "upstream": d.upstream, "proxy": d.proxy }))
                .collect();
            json!({ "rules": rules })
        }
        "account.proxy_rules.get" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let target = req_str_param(params, "target", "target domain is required")?;
            let dom = store
                .list_domains(Some(aid))?
                .into_iter()
                .find(|d| d.id == target || d.name == target)
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "proxy rule not found"))?;
            json!({ "domain": dom, "upstream": dom.upstream, "proxy": dom.proxy })
        }
        "account.web_disk" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            workspace_views::build_account_web_disk(store, aid)?
        }
        "ftp.anonymous.get" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            workspace_views::build_ftp_anonymous(store, aid)?
        }
        "logs.settings.get" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let acc = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            let defaults_raw = store.extended().read_or_default(
                "server/log-rotation.json",
                json!({ "archive": true, "removePreviousMonthArchive": false, "retentionDays": 30 }),
            )?;
            let defaults = AccountLogSettings {
                archive: defaults_raw
                    .get("archive")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
                remove_previous_month_archive: defaults_raw
                    .get("removePreviousMonthArchive")
                    .or_else(|| defaults_raw.get("removePrevious"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                retention_days: defaults_raw
                    .get("retentionDays")
                    .and_then(Value::as_u64)
                    .map(|n| n as u32)
                    .or(Some(30)),
            };
            let to_wire = |s: &AccountLogSettings| {
                json!({
                    "archive": s.archive,
                    "removePrevious": s.remove_previous_month_archive,
                    "removePreviousMonthArchive": s.remove_previous_month_archive,
                    "retentionDays": s.retention_days,
                })
            };
            let effective = acc.logs.as_ref().unwrap_or(&defaults);
            json!({
                "context": { "accountId": aid },
                "accountId": aid,
                "logs": acc.logs.as_ref().map(to_wire),
                "settings": to_wire(effective),
                "source": if acc.logs.is_some() { "account" } else { "server" },
                "serverDefaults": to_wire(&defaults),
            })
        }
        "web_features.directory_privacy.get" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            workspace_views::build_directory_privacy(store, aid)?
        }
        "web_stats.account.get" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            workspace_views::build_account_web_stats(store, aid)?
        }
        "account.cloudflare.get" | "account.cloudflare.zone" => read_account_scoped_ext(
            store,
            "dns/cloudflare",
            params,
            json!({ "connected": false, "zones": [] }),
        )?,
        "account.phpmyadmin.get" | "account.phppgadmin.get" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let acc = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            let is_pg = op == "account.phppgadmin.get";
            let client = if is_pg { "phppgadmin" } else { "phpmyadmin" };
            let db_count = if is_pg {
                store
                    .list_postgresql_databases(Some(aid))?
                    .into_iter()
                    .filter(|d| d.trashed_at.is_none())
                    .count()
            } else {
                store
                    .list_databases(Some(aid))?
                    .into_iter()
                    .filter(|d| d.trashed_at.is_none())
                    .count()
            };
            json!({
                "context": { "accountId": acc.id, "username": acc.username },
                "accountId": acc.id,
                "client": client,
                "available": true,
                "sso": true,
                "installed": true,
                "signon": { "state": "ready", "reason": Value::Null },
                "postgresql": if is_pg { Some(true) } else { None::<bool> },
                "databases": db_count,
                "ticketSeconds": 60,
                "sessionSeconds": 1800,
            })
        }
        "analytics.io_filter" => {
            let mut snap = params.get("snapshot").cloned().unwrap_or_else(|| json!({}));
            match caller.as_ref().map(|c| c.kind_str()) {
                Some("root") => snap,
                Some("reseller") => {
                    let rid = caller.as_ref().map(|c| c.principal_id()).unwrap_or("");
                    let owned_ids: HashSet<String> = store
                        .list_stored_accounts(None)?
                        .into_iter()
                        .filter(|a| a.owner_id.as_deref() == Some(rid))
                        .map(|a| a.id)
                        .collect();
                    if let Some(arr) = snap.get_mut("accounts").and_then(Value::as_array_mut) {
                        arr.retain(|item| {
                            item.get("accountId")
                                .and_then(Value::as_str)
                                .map(|id| owned_ids.contains(id))
                                .unwrap_or(false)
                        });
                    }
                    snap
                }
                Some("user") => {
                    let aid = caller.as_ref().and_then(|c| c.account_id()).unwrap_or("");
                    if let Some(arr) = snap.get_mut("accounts").and_then(Value::as_array_mut) {
                        arr.retain(|item| {
                            item.get("accountId").and_then(Value::as_str) == Some(aid)
                        });
                    }
                    snap
                }
                _ => {
                    return Err(XpanelError::new(
                        ErrorCode::Forbidden,
                        "hosting account access is required",
                    ));
                }
            }
        }
        "account.site_health" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            workspace_views::build_account_site_health(store, aid)?
        }
        "dav.connection_info" => {
            let aid = aid_param.unwrap_or("global");
            workspace_views::build_dav_connection_info(store, aid)?
        }
        "account.optimize" | "analytics.websites" => {
            let aid = aid_param.unwrap_or("global");
            let domains = if aid != "global" {
                store.list_domains(Some(aid))?
            } else {
                Vec::new()
            };
            let svc_users = if aid != "global" {
                store.list_service_users(Some(aid))?
            } else {
                Vec::new()
            };
            json!({
                "accountId": aid,
                "domains": domains,
                "serviceUsers": svc_users,
                "settings": store.extended().read_or_default(&format!("accounts/op-{}-{aid}.json", op.replace('.', "-")), json!({}))?,
            })
        }
        "developer.account.get"
        | "developer.admin.get"
        | "developer.functions"
        | "developer.openapi" => {
            let surface = params
                .get("surface")
                .and_then(Value::as_str)
                .unwrap_or("xpanel");
            workspace_views::build_developer_surface(store, surface)?
        }
        "panel.branding.get" => {
            serde_json::to_value(store.get_panel_branding()?).unwrap_or(Value::Null)
        }
        "panel.settings.get" => {
            serde_json::to_value(store.get_panel_settings()?).unwrap_or(Value::Null)
        }
        "panel.integrations.get" => store
            .extended()
            .read_or_default("panel/integrations.json", json!({ "integrations": [] }))?,
        "panel.languages.list" => workspace_views::build_panel_languages(store)?,
        "panel.notifications.get" => workspace_views::build_panel_notifications(store)?,
        "panel.whmcs.get" => build_whmcs_response(store, None)?,
        "panel.whmcs.activity" => {
            let raw = store
                .extended()
                .read_or_default("panel/whmcs.json", json!({ "activity": [] }))?;
            json!({
                "entries": raw.get("activity").cloned().unwrap_or_else(|| json!([])),
            })
        }
        "panel_access.get" => workspace_views::build_panel_access(store)?,
        "server.security.access_summary" => workspace_views::build_security_access_summary(store)?,
        "security.workspace" => json!({
            "waf": store.get_sec_waf()?,
            "wafSites": store.get_sec_waf_sites()?,
            "flood": store.get_sec_flood()?,
            "compilerAccess": store.get_sec_compiler_access()?,
            "panelAccess": store.get_sec_panel_access()?,
            "signInPolicy": store.get_sign_in_policy()?,
        }),
        "setup.wizard.get" => json!({ "wizard": store.extended().get_setup_wizard()? }),
        "snapshot.overview" => {
            let snap = store.read_snapshot()?;
            json!({
                "checksum": snap.checksum,
                "revision": snap.revision,
                "accounts": snap.accounts.len(),
                "resellers": snap.resellers.len(),
                "plans": snap.plans.len(),
                "domains": snap.domains.len(),
                "zones": snap.zones.len(),
                "certificates": snap.certificates.len(),
            })
        }
        "server.settings.get" | "server.tweak_settings.get" | "server.settings_index" => {
            json!({
                "settings": store.get_server_settings()?,
                "revision": store.authority()?.revision,
            })
        }
        "server.php.fpm_summary" => {
            let srv = store.get_server_settings()?;
            let domains = store.list_domains(None)?;
            json!({
                "defaultPhpVersion": srv.and_then(|s| s.settings.default_php_version).unwrap_or_else(|| "8.3".to_owned()),
                "domainsCount": domains.len(),
            })
        }
        "server.default_site.get" => workspace_views::build_server_default_site(store)?,
        "server.ftp.settings.get" => {
            let srv = store.get_server_settings()?;
            json!({ "ftp": srv.and_then(|s| s.settings.ftp) })
        }
        "server.ssh.get" => workspace_views::build_server_ssh(store)?,
        "server.dns_cluster.get" => json!({ "cluster": store.get_sec_dns_cluster()? }),
        "server.nodes.list" | "server.nodes.dispatch" | "server.cluster.get" => {
            workspace_views::build_server_nodes(store)?
        }
        "server.account_templates.list" => workspace_views::build_server_account_templates(store)?,
        "server.config_as_code.export" => {
            serde_json::to_value(store.read_snapshot()?).unwrap_or(Value::Null)
        }
        "server.default_index.get" | "server.default_index.sub" => {
            store.extended().read_or_default(
                "server/default-index.json",
                json!({ "html": "", "enabled": false }),
            )?
        }
        "server.demo_mode.get" => store
            .extended()
            .read_or_default("server/demo-mode.json", json!({ "enabled": false }))?,
        "server.dns.nameserver_report" | "server.dns_tools.get" | "server.dns_ops.dispatch" => {
            let srv = store.get_server_settings()?;
            json!({
                "nameservers": srv.map(|s| s.settings.nameservers).unwrap_or_default(),
                "zones": store.list_zones(None)?,
            })
        }
        "server.error_reporting.get" => store
            .extended()
            .read_or_default("server/error-reporting.json", json!({ "enabled": false }))?,
        "server.file_sharing.get" => workspace_views::build_server_file_sharing(store)?,
        "server.file_sharing.links.list" => {
            let doc = store
                .extended()
                .read_or_default("file-sharing/links.json", json!({ "links": [] }))?;
            let revision = panel_config_revision("file-share-links", &doc);
            let now_iso = now_iso_utc();
            let raw_links = doc
                .get("links")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let links: Vec<Value> = raw_links
                .into_iter()
                .filter(|row| {
                    if let Some(aid) = aid_param {
                        row.get("accountId").and_then(Value::as_str) == Some(aid)
                    } else {
                        true
                    }
                })
                .map(|row| {
                    let expires_at = row.get("expiresAt").and_then(Value::as_str).unwrap_or("");
                    let state = if expires_at > now_iso.as_str() {
                        "active"
                    } else {
                        "expired"
                    };
                    json!({
                        "id": row.get("id").cloned().unwrap_or(Value::Null),
                        "username": row.get("username").cloned().unwrap_or(Value::Null),
                        "file": row.get("file").cloned().unwrap_or(Value::Null),
                        "sizeBytes": row.get("sizeBytes").cloned().unwrap_or(json!(0)),
                        "expiresAt": row.get("expiresAt").cloned().unwrap_or(Value::Null),
                        "createdAt": row.get("createdAt").cloned().unwrap_or(Value::Null),
                        "createdBy": row.get("createdBy").cloned().unwrap_or(Value::Null),
                        "state": state,
                    })
                })
                .collect();
            json!({
                "revision": revision,
                "invalid": false,
                "links": links,
            })
        }
        "server.hooks.list" => store
            .extended()
            .read_or_default("server/hooks.json", json!({ "hooks": [] }))?,
        "server.integrations.get" => store
            .extended()
            .read_or_default("server/integrations.json", json!({ "integrations": [] }))?,
        "server.metrics_export.get" => store
            .extended()
            .read_or_default("server/metrics-export.json", json!({ "enabled": false }))?,
        "server.monitoring_alerts.get" | "server.monitoring_alerts.sub" => {
            workspace_views::build_monitoring_alerts(store)?
        }
        "server.nginx_proxy.get" | "server.nginx_proxy.domain.get" => {
            let domain = params.get("domain").and_then(Value::as_str);
            workspace_views::build_server_nginx_proxy(store, domain)?
        }
        "server.notification_templates.get" => store.extended().read_or_default(
            "server/notification-templates.json",
            json!({ "templates": [] }),
        )?,
        "server.ops.domain_forwards.list" => store
            .extended()
            .read_or_default("server/ops-domain-forwards.json", json!({ "forwards": [] }))?,
        "server.ops.maintenance_schedule.get" => {
            workspace_views::build_maintenance_schedule(store)?
        }
        "server.ops.panel_tls.get" => store
            .extended()
            .read_or_default("server/ops-panel-tls.json", json!({ "mode": "managed" }))?,
        "server.ops.resolvers.get" => store
            .extended()
            .read_or_default("server/ops-resolvers.json", json!({ "resolvers": [] }))?,
        "server.ops.role_profile.get" | "server.ops.role_profile.review" => {
            store.extended().read_or_default(
                "server/ops-role-profile.json",
                json!({ "profile": "standard" }),
            )?
        }
        "server.ops.service_selection.get" => store.extended().read_or_default(
            "server/ops-service-selection.json",
            json!({ "services": {} }),
        )?,
        "server.ops.system_mail.get" => store
            .extended()
            .read_or_default("server/ops-system-mail.json", json!({ "forwardTo": "" }))?,
        "server.ops.update_preferences.get" => {
            let saved = store.extended().read_or_default(
                "server/ops-update-prefs.json",
                json!({
                    "tier": "stable",
                    "updates": "manual",
                    "securityPatches": true,
                    "majorDelayDays": 0
                }),
            )?;
            let tier = saved
                .get("tier")
                .and_then(Value::as_str)
                .unwrap_or("stable");
            let updates = saved
                .get("updates")
                .and_then(Value::as_str)
                .unwrap_or("manual");
            let security_patches = saved
                .get("securityPatches")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let major_delay_days = saved
                .get("majorDelayDays")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let core = json!({
                "tier": tier,
                "updates": updates,
                "securityPatches": security_patches,
                "majorDelayDays": major_delay_days,
            });
            let revision = panel_config_revision("update-preferences", &core);
            json!({
                "revision": revision,
                "tier": tier,
                "updates": updates,
                "securityPatches": security_patches,
                "majorDelayDays": major_delay_days,
            })
        }
        "server.registered_apps.list" => store
            .extended()
            .read_or_default("server/registered-apps.json", json!({ "apps": [] }))?,
        "server.remote_service_ips.get" => store
            .extended()
            .read_or_default("server/remote-service-ips.json", json!({ "ips": [] }))?,
        "server.root_password.get" => json!({ "canChange": true }),
        "server.site_software.get" => workspace_views::build_server_site_software(store)?,
        "server.site_software.dispatch" => {
            if params.get("path").and_then(Value::as_str) == Some("instances") {
                json!({ "instances": [] })
            } else {
                workspace_views::build_server_site_software(store)?
            }
        }
        "server.support.get" => workspace_views::build_server_support(store)?,
        "server.themes.list" => store
            .extended()
            .read_or_default("server/themes.json", json!({ "themes": [] }))?,
        "server.trusted_proxies.get" | "server.trusted_proxies.sub" => {
            workspace_views::build_trusted_proxies(store)?
        }
        "server.web_stack.get" => {
            let srv = store.get_server_settings()?;
            json!({ "server": srv })
        }
        "server.web_stats.get" => store
            .extended()
            .read_or_default("server/web-stats.json", json!({ "engines": {} }))?,
        "server.sec.dispatch" => {
            let path = params.get("path").and_then(Value::as_str).unwrap_or("");
            let client_addr = params.get("clientAddr").cloned().unwrap_or(Value::Null);
            match path {
                "waf" => build_sec_waf_response(store)?,
                "waf/sites" => build_sec_waf_sites_response(store)?,
                "flood" => build_sec_flood_response(store)?,
                "compiler" | "compiler-access" => build_sec_compiler_response(store)?,
                "panel-access" => build_sec_panel_access_response(store, client_addr)?,
                "sign-in" | "sign-in-policy" => build_sign_in_response(store, client_addr)?,
                "security-questions" => build_security_questions_response(store)?,
                _ => {
                    return Err(XpanelError::new(
                        ErrorCode::NotFound,
                        "security section not found",
                    ));
                }
            }
        }
        "server.php.dispatch" => {
            let path = params.get("path").and_then(Value::as_str).unwrap_or("");
            match path {
                "fpm-summary" => {
                    let srv = store.get_server_settings()?;
                    let domains = store.list_domains(None)?;
                    json!({
                        "defaultPhpVersion": srv.and_then(|s| s.settings.default_php_version).unwrap_or_else(|| "8.3".to_owned()),
                        "domainsCount": domains.len(),
                    })
                }
                "settings" | "handlers" | "default-version" => {
                    let srv = store.get_server_settings()?;
                    json!({
                        "defaultPhpVersion": srv.as_ref().and_then(|s| s.settings.default_php_version.clone()).unwrap_or_else(|| "8.3".to_owned()),
                        "phpFunctionExceptions": srv.as_ref().and_then(|s| s.settings.php_function_exceptions.clone()),
                    })
                }
                _ => {
                    return Err(XpanelError::new(
                        ErrorCode::NotFound,
                        "PHP settings path not found",
                    ));
                }
            }
        }
        "server.panel.dispatch" => {
            let path = params.get("path").and_then(Value::as_str).unwrap_or("");
            match path {
                "settings" => {
                    serde_json::to_value(store.get_panel_settings()?).unwrap_or(Value::Null)
                }
                "branding" => {
                    serde_json::to_value(store.get_panel_branding()?).unwrap_or(Value::Null)
                }
                "languages" => workspace_views::build_panel_languages(store)?,
                "whmcs" => build_whmcs_response(store, None)?,
                "integrations" => store
                    .extended()
                    .read_or_default("panel/integrations.json", json!({ "integrations": [] }))?,
                "notifications" => workspace_views::build_panel_notifications(store)?,
                _ => {
                    return Err(XpanelError::new(
                        ErrorCode::NotFound,
                        "panel section not found",
                    ));
                }
            }
        }
        "server.databases.dispatch"
        | "server.host_tools.dispatch"
        | "server.monitoring.dispatch"
        | "server.software.dispatch" => {
            return Err(XpanelError::new(
                ErrorCode::EngineUnavailable,
                "this server operation must be forwarded to the host agent",
            ));
        }
        other => {
            return Err(XpanelError::new(
                ErrorCode::NotFound,
                format!("unsupported store read operation: {other}"),
            ));
        }
    };
    Ok(val)
}

fn dispatch_store_mutate(
    store: &StateStore,
    caller: &CallerContext,
    op: &str,
    params: &Value,
) -> xpanel_core::Result<Value> {
    let body = body_of(params);
    let opts = mutation_opts_from(params);

    match op {
        "ui_preferences.put" => {
            let rel = preference_state_path(caller, "ui");
            store.write_json(&rel, body, 0o640, &opts)?;
            Ok(body.clone())
        }
        "personal_preferences.put" => {
            let rel = preference_state_path(caller, "personal");
            let existing = store.read_json_value(&rel)?;
            let current_view = personal_preferences_view(existing.clone());
            let current_rev = current_view
                .get("revision")
                .and_then(Value::as_str)
                .unwrap_or("");
            check_cas_hex(
                params,
                current_rev,
                "preferences changed; reload before saving",
            )?;
            let mut saved_obj = existing
                .as_ref()
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            if let Some(src) = body.as_object() {
                for (k, v) in src {
                    saved_obj.insert(k.clone(), v.clone());
                }
            }
            saved_obj.remove("expectedRevision");
            saved_obj.insert("updatedAt".to_owned(), Value::String(now_iso_utc()));
            let next = Value::Object(saved_obj);
            store.write_json(&rel, &next, 0o640, &opts)?;
            Ok(personal_preferences_view(Some(next)))
        }
        "admin_preferences.put" => {
            let pid = caller.principal_id().to_ascii_lowercase();
            let rel = format!("preferences/{pid}.json");
            let existing = store.extended().read_value_if_exists(&rel)?;
            let current_view = admin_preferences_view(existing, &pid);
            let expected_rev = current_view
                .get("revision")
                .and_then(Value::as_str)
                .unwrap_or("");
            check_cas_hex(
                params,
                expected_rev,
                "preferences changed; reload before saving",
            )?;
            let language = req_str_param(body, "language", "language is required")?;
            let theme = req_str_param(body, "theme", "theme is required")?;
            let density = req_str_param(body, "density", "density is required")?;
            if theme != "light" && theme != "dark" {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "theme must be light or dark",
                ));
            }
            if density != "comfortable" && density != "compact" {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "density must be comfortable or compact",
                ));
            }
            let record = json!({
                "version": 1,
                "principalId": pid,
                "language": language,
                "theme": theme,
                "density": density,
                "updatedAt": now_iso_utc(),
            });
            store.extended().write_json(&rel, &record)?;
            Ok(admin_preferences_view(Some(record), &pid))
        }
        "admin_favorites.put" => {
            let pid = caller.principal_id().to_ascii_lowercase();
            store
                .extended()
                .write_json(&format!("admin/favorites/{pid}.json"), body)?;
            Ok(body.clone())
        }
        "admin_notifications.read" => {
            let pid = caller.principal_id().to_ascii_lowercase();
            let rel = format!("admin/notifications/{pid}.json");
            let mut cur = store
                .extended()
                .read_or_default(&rel, json!({ "notifications": [], "readIds": [] }))?;
            if let Some(id) = body.get("id").and_then(Value::as_str)
                && let Some(arr) = cur.get_mut("readIds").and_then(Value::as_array_mut)
                && !arr.iter().any(|v| v.as_str() == Some(id))
            {
                arr.push(Value::String(id.to_owned()));
            }
            store.extended().write_json(&rel, &cur)?;
            Ok(cur)
        }
        "account.preferences.update" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let mut acc = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            let current_rev = panel_config_revision(
                "account-preferences",
                &json!({ "accountId": acc.id, "contactEmail": acc.contact_email }),
            );
            check_cas_hex(
                params,
                &current_rev,
                "account preferences changed; reload before saving",
            )?;
            let email = req_str_param(body, "contactEmail", "contactEmail is required")?;
            let updated = store.update_account(
                &acc.id,
                &AccountPatch {
                    contact_email: Some(email.to_owned()),
                    shell: None,
                },
                &opts,
            )?;
            acc = updated;
            let next_rev = panel_config_revision(
                "account-preferences",
                &json!({ "accountId": acc.id, "contactEmail": acc.contact_email }),
            );
            Ok(json!({
                "accountId": acc.id,
                "contactEmail": acc.contact_email,
                "revision": next_rev,
            }))
        }
        "accounts.create" => {
            let username = req_str_param(body, "username", "username is required")?.to_owned();
            let primary_domain =
                req_str_param(body, "primaryDomain", "primaryDomain is required")?.to_owned();
            let plan_id = req_str_param(body, "planId", "planId is required")?.to_owned();
            let contact_email =
                req_str_param(body, "contactEmail", "contactEmail is required")?.to_owned();
            let owner_id =
                opt_str_param(body, "ownerId").or_else(|| parse_reseller_id_or_none(Some(caller)));
            let shell = body
                .get("shell")
                .and_then(|v| serde_json::from_value::<ShellAccess>(v.clone()).ok())
                .unwrap_or(ShellAccess::None);
            let php = body
                .get("php")
                .and_then(|v| serde_json::from_value::<PhpSettings>(v.clone()).ok())
                .unwrap_or_else(|| default_php_settings(store));
            let input = NewAccount {
                username,
                primary_domain,
                plan_id,
                owner_id,
                contact_email,
                ipv4: opt_str_param(body, "ipv4"),
                ipv6: body
                    .get("ipv6")
                    .and_then(|v| serde_json::from_value(v.clone()).ok()),
                extra_ips: body
                    .get("extraIps")
                    .and_then(|v| serde_json::from_value(v.clone()).ok()),
                shell,
                home_base: opt_str_param(body, "homeBase"),
                php,
            };
            let (account, domain) = store.create_account(&input, &opts)?;
            let mut out = json!({
                "account": Account::from(&account),
                "storedAccount": account,
                "domain": domain,
                "revision": store.authority()?.revision,
            });
            if let Some(ph) = params.get("_initialPasswordHash").cloned()
                && let Some(obj) = out.as_object_mut()
            {
                obj.insert("_initialPasswordHash".to_owned(), ph);
            }
            Ok(out)
        }
        "accounts.update" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let existing = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            let next_plan_id = opt_str_param(body, "planId");
            if let Some(ref plan_id) = next_plan_id {
                store.assert_reseller_account_quota_for_change(
                    &existing,
                    existing.owner_id.as_deref(),
                    plan_id,
                    existing.limits.as_ref(),
                )?;
            }
            let patch = AccountPatch {
                contact_email: opt_str_param(body, "contactEmail"),
                shell: body
                    .get("shell")
                    .and_then(|v| serde_json::from_value(v.clone()).ok()),
            };
            let mut updated = store.update_account(aid, &patch, &opts)?;
            if let Some(plan_id) = next_plan_id {
                updated.plan_id = plan_id;
                store.write_json(
                    &format!("accounts/{}/account.json", updated.username),
                    &updated,
                    0o600,
                    &opts,
                )?;
            }
            Ok(json!({ "account": Account::from(&updated), "storedAccount": updated }))
        }
        "accounts.delete" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            store.delete_account(aid, &opts)?;
            Ok(json!({ "ok": true, "accountId": aid }))
        }
        "accounts.suspend" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let reason = body
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("suspended by administrator");
            let mut acc = store.suspend_account(aid, reason, &opts)?;
            if let Some(lock) = body.get("lock").and_then(Value::as_bool) {
                acc.suspend_locked = Some(lock);
                store.write_json(
                    &format!("accounts/{}/account.json", acc.username),
                    &acc,
                    0o600,
                    &opts,
                )?;
            }
            Ok(json!({ "account": Account::from(&acc), "storedAccount": acc }))
        }
        "accounts.unsuspend" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let mut acc = store.unsuspend_account(aid, &opts)?;
            if body.get("lock").and_then(Value::as_bool) == Some(false) {
                acc.suspend_locked = Some(false);
                store.write_json(
                    &format!("accounts/{}/account.json", acc.username),
                    &acc,
                    0o600,
                    &opts,
                )?;
            }
            Ok(json!({ "account": Account::from(&acc), "storedAccount": acc }))
        }
        "accounts.password" | "accounts.admin.password_change" | "server.root_password.put" => {
            Ok(json!({ "ok": true, "passwordChanged": true }))
        }
        "accounts.ip" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let mut acc = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            let ipv4 = req_str_param(body, "ipv4", "ipv4 address is required")?;
            acc.ipv4 = ipv4.to_owned();
            store.write_json(
                &format!("accounts/{}/account.json", acc.username),
                &acc,
                0o600,
                &opts,
            )?;
            Ok(json!({ "account": Account::from(&acc) }))
        }
        "accounts.ipv6" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let mut acc = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            acc.ipv6 = body.get("ipv6").and_then(Value::as_str).map(str::to_owned);
            store.write_json(
                &format!("accounts/{}/account.json", acc.username),
                &acc,
                0o600,
                &opts,
            )?;
            Ok(json!({ "account": Account::from(&acc) }))
        }
        "accounts.limits" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let mut acc = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            let limits: AccountLimits = serde_json::from_value(body.clone()).map_err(|e| {
                XpanelError::new(
                    ErrorCode::Validation,
                    format!("invalid account limits: {e}"),
                )
            })?;
            store.assert_reseller_account_quota_for_change(
                &acc,
                acc.owner_id.as_deref(),
                &acc.plan_id,
                Some(&limits),
            )?;
            acc.limits = Some(limits);
            store.write_json(
                &format!("accounts/{}/account.json", acc.username),
                &acc,
                0o600,
                &opts,
            )?;
            Ok(json!({ "account": Account::from(&acc), "limits": acc.limits }))
        }
        "accounts.bandwidth.relief" | "accounts.bandwidth.reset" => {
            let aid = req_str_param(body, "accountId", "accountId is required")?;
            let mut acc = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            if op == "accounts.bandwidth.reset" {
                acc.bandwidth_limited_month = None;
            } else {
                acc.bandwidth_relief_date =
                    opt_str_param(body, "until").or_else(|| Some(now_iso_utc()));
            }
            store.write_json(
                &format!("accounts/{}/account.json", acc.username),
                &acc,
                0o600,
                &opts,
            )?;
            Ok(json!({ "account": Account::from(&acc) }))
        }
        "accounts.bulk.terminate" => {
            let ids = body
                .get("accountIds")
                .or_else(|| body.get("ids"))
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "accountIds array is required")
                })?;
            let mut terminated = Vec::new();
            for v in ids {
                if let Some(id) = v.as_str() {
                    store.delete_account(id, &opts)?;
                    terminated.push(id.to_owned());
                }
            }
            Ok(json!({ "terminated": terminated }))
        }
        "accounts.bulk.suspend" | "accounts.bulk.unsuspend" => {
            let action = op.strip_prefix("accounts.bulk.").unwrap_or("");
            let ids = body
                .get("accountIds")
                .or_else(|| body.get("ids"))
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "accountIds array is required")
                })?;
            let mut updated = Vec::new();
            for v in ids {
                if let Some(id) = v.as_str() {
                    if action == "suspend" {
                        updated.push(store.suspend_account(id, "bulk action", &opts)?);
                    } else {
                        updated.push(store.unsuspend_account(id, &opts)?);
                    }
                }
            }
            Ok(json!({ "accounts": updated }))
        }
        "accounts.bulk.plan" => {
            let ids = body
                .get("accountIds")
                .or_else(|| body.get("ids"))
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "accountIds array is required")
                })?;
            let plan_id = req_str_param(body, "planId", "planId is required")?;
            let mut updated = Vec::new();
            for v in ids {
                if let Some(id) = v.as_str() {
                    let mut acc = store.get_account_by_id(id)?.ok_or_else(|| {
                        XpanelError::new(ErrorCode::NotFound, "account not found")
                    })?;
                    store.assert_reseller_account_quota_for_change(
                        &acc,
                        acc.owner_id.as_deref(),
                        plan_id,
                        acc.limits.as_ref(),
                    )?;
                    acc.plan_id = plan_id.to_owned();
                    store.write_json(
                        &format!("accounts/{}/account.json", acc.username),
                        &acc,
                        0o600,
                        &opts,
                    )?;
                    updated.push(Account::from(&acc));
                }
            }
            Ok(json!({ "accounts": updated }))
        }
        "accounts.bulk.owner" => {
            if !caller.is_root() {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "only root can reassign account ownership",
                ));
            }
            let ids = body
                .get("accountIds")
                .or_else(|| body.get("ids"))
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "accountIds array is required")
                })?;
            let owner_id = opt_str_param(body, "ownerId");
            let mut updated = Vec::new();
            for v in ids {
                if let Some(id) = v.as_str() {
                    let mut acc = store.get_account_by_id(id)?.ok_or_else(|| {
                        XpanelError::new(ErrorCode::NotFound, "account not found")
                    })?;
                    store.assert_reseller_account_quota_for_change(
                        &acc,
                        owner_id.as_deref(),
                        &acc.plan_id,
                        acc.limits.as_ref(),
                    )?;
                    acc.owner_id = owner_id.clone();
                    store.write_json(
                        &format!("accounts/{}/account.json", acc.username),
                        &acc,
                        0o600,
                        &opts,
                    )?;
                    updated.push(Account::from(&acc));
                }
            }
            Ok(json!({ "accounts": updated }))
        }
        "accounts.bulk.shell" => {
            let ids = body
                .get("accountIds")
                .or_else(|| body.get("ids"))
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "accountIds array is required")
                })?;
            let shell: ShellAccess = body
                .get("shell")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "valid shell is required")
                })?;
            let patch = AccountPatch {
                contact_email: None,
                shell: Some(shell),
            };
            let mut updated = Vec::new();
            for v in ids {
                if let Some(id) = v.as_str() {
                    updated.push(Account::from(&store.update_account(id, &patch, &opts)?));
                }
            }
            Ok(json!({ "accounts": updated }))
        }
        "accounts.enhancements.set" | "server.account_enhancements.put" => {
            store
                .extended()
                .write_json("plans/enhancements.json", body)?;
            Ok(body.clone())
        }
        "accounts.skeleton.put" | "accounts.skeleton.delete" => {
            let scope = reseller_owner_filter(Some(caller)).unwrap_or_else(|| "root".to_owned());
            let next = if op == "accounts.skeleton.delete" {
                json!({ "files": [] })
            } else {
                body.clone()
            };
            store
                .extended()
                .write_json(&format!("accounts/skeletons/{scope}.json"), &next)?;
            Ok(next)
        }
        "accounts.web_templates.put" | "accounts.web_templates.delete" => {
            let scope = reseller_owner_filter(Some(caller)).unwrap_or_else(|| "root".to_owned());
            let rel = format!("accounts/web-templates/{scope}.json");
            let mut cur = store
                .extended()
                .read_or_default(&rel, json!({ "templates": {} }))?;
            let kind = params
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("default");
            if let Some(map) = cur.get_mut("templates").and_then(Value::as_object_mut) {
                if op == "accounts.web_templates.delete" {
                    map.remove(kind);
                } else {
                    map.insert(kind.to_owned(), body.clone());
                }
            }
            store.extended().write_json(&rel, &cur)?;
            Ok(cur)
        }
        "feature_lists.create" => {
            let name = req_str_param(body, "name", "feature list name is required")?.to_owned();
            let owner_id =
                opt_str_param(body, "ownerId").or_else(|| parse_reseller_id_or_none(Some(caller)));
            let disabled = body
                .get("disabled")
                .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok())
                .unwrap_or_default();
            let fl = store.create_feature_list(
                &NewFeatureList {
                    name,
                    owner_id,
                    disabled,
                },
                &opts,
            )?;
            Ok(json!({ "featureList": fl }))
        }
        "feature_lists.update" => {
            let id = req_str_param(params, "id", "feature list id is required")?;
            let existing = store
                .get_feature_list(id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "feature list not found"))?;
            if let Some(ref rid) = parse_reseller_id_or_none(Some(caller))
                && existing.owner_id.as_deref() != Some(rid.as_str())
            {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "reseller can only update own feature lists",
                ));
            }
            let patch = FeatureListPatch {
                name: opt_str_param(body, "name"),
                disabled: body
                    .get("disabled")
                    .and_then(|v| serde_json::from_value(v.clone()).ok()),
            };
            let fl = store.update_feature_list(id, &patch, &opts)?;
            Ok(json!({ "featureList": fl }))
        }
        "feature_lists.delete" => {
            let id = req_str_param(params, "id", "feature list id is required")?;
            let existing = store
                .get_feature_list(id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "feature list not found"))?;
            if let Some(ref rid) = parse_reseller_id_or_none(Some(caller))
                && existing.owner_id.as_deref() != Some(rid.as_str())
            {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "reseller can only delete own feature lists",
                ));
            }
            store.delete_feature_list(id, &opts)?;
            Ok(json!({ "ok": true, "deletedId": id }))
        }
        "plans.create" => {
            let name = req_str_param(body, "name", "plan name is required")?.to_owned();
            let feature_list_id =
                req_str_param(body, "featureListId", "featureListId is required")?.to_owned();
            let owner_id =
                opt_str_param(body, "ownerId").or_else(|| parse_reseller_id_or_none(Some(caller)));
            let resources = body
                .get("resources")
                .and_then(|v| serde_json::from_value::<ResourceLimits>(v.clone()).ok())
                .unwrap_or_else(default_resource_limits);
            let caps = body
                .get("caps")
                .and_then(|v| serde_json::from_value::<PlanCaps>(v.clone()).ok())
                .unwrap_or_else(default_plan_caps);
            let dedicated_ip = body
                .get("dedicatedIp")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let shell = body
                .get("shell")
                .and_then(|v| serde_json::from_value::<ShellAccess>(v.clone()).ok())
                .unwrap_or(ShellAccess::None);
            let default_mailbox_quota_mb = body
                .get("defaultMailboxQuotaMb")
                .and_then(|v| serde_json::from_value::<Limit>(v.clone()).ok())
                .unwrap_or(Limit::Bounded(1024));
            let plan = store.create_plan(
                &NewPlan {
                    name,
                    owner_id,
                    feature_list_id,
                    resources,
                    caps,
                    dedicated_ip,
                    shell,
                    default_mailbox_quota_mb,
                    enforce_bandwidth: body.get("enforceBandwidth").and_then(Value::as_bool),
                    updated_at: Some(now_iso_utc()),
                    updated_by: Some(caller.username().to_owned()),
                },
                &opts,
            )?;
            Ok(json!({ "plan": plan }))
        }
        "plans.update" => {
            let id = req_str_param(params, "id", "plan id is required")?;
            let existing = store
                .get_plan(id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "plan not found"))?;
            if let Some(ref rid) = parse_reseller_id_or_none(Some(caller))
                && existing.owner_id.as_deref() != Some(rid.as_str())
            {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "reseller can only update own plans",
                ));
            }
            let patch: PlanPatch = serde_json::from_value(body.clone()).map_err(|e| {
                XpanelError::new(ErrorCode::Validation, format!("invalid plan patch: {e}"))
            })?;
            let plan = store.update_plan(id, &patch, &opts)?;
            Ok(json!({ "plan": plan }))
        }
        "plans.delete" => {
            let id = req_str_param(params, "id", "plan id is required")?;
            let existing = store
                .get_plan(id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "plan not found"))?;
            if let Some(ref rid) = parse_reseller_id_or_none(Some(caller))
                && existing.owner_id.as_deref() != Some(rid.as_str())
            {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "reseller can only delete own plans",
                ));
            }
            store.delete_plan(id, &opts)?;
            Ok(json!({ "ok": true, "deletedId": id }))
        }
        "resellers.create" => {
            let input: NewReseller = if body.get("oversell").is_some() {
                serde_json::from_value(body.clone()).map_err(|e| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        format!("invalid reseller input: {e}"),
                    )
                })?
            } else {
                NewReseller {
                    id: opt_str_param(body, "id"),
                    username: req_str_param(body, "username", "reseller username is required")?
                        .to_owned(),
                    acl: body
                        .get("acl")
                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                        .unwrap_or_default(),
                    max_accounts: body
                        .get("maxAccounts")
                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                        .unwrap_or(Limit::Bounded(25)),
                    total_disk_mb: body
                        .get("totalDiskMb")
                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                        .unwrap_or(Limit::Bounded(51_200)),
                    total_bandwidth_mb: body
                        .get("totalBandwidthMb")
                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                        .unwrap_or(Limit::Unlimited),
                    oversell: ResellerOversell {
                        disk: false,
                        bandwidth: false,
                    },
                    nameservers: body
                        .get("nameservers")
                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                        .unwrap_or_default(),
                    delegated_ips: body
                        .get("delegatedIps")
                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                        .unwrap_or_default(),
                    package_limits: body
                        .get("packageLimits")
                        .and_then(|v| serde_json::from_value(v.clone()).ok()),
                    shared_ip: opt_str_param(body, "sharedIp"),
                    contact_email: opt_str_param(body, "contactEmail"),
                    suspended: body.get("suspended").and_then(Value::as_bool),
                }
            };
            let res = store.create_reseller(&input, &opts)?;
            let mut out = json!({ "reseller": res });
            if let Some(ph) = params.get("_initialPasswordHash").cloned()
                && let Some(obj) = out.as_object_mut()
            {
                obj.insert("_initialPasswordHash".to_owned(), ph);
            }
            Ok(out)
        }
        "resellers.update" => {
            let id = req_str_param(params, "id", "reseller id is required")?;
            let patch: ResellerPatch = serde_json::from_value(body.clone()).map_err(|e| {
                XpanelError::new(
                    ErrorCode::Validation,
                    format!("invalid reseller patch: {e}"),
                )
            })?;
            let res = store.update_reseller(id, &patch, &opts)?;
            let mut out = json!({ "reseller": res });
            if let Some(ph) = params.get("_initialPasswordHash").cloned()
                && let Some(obj) = out.as_object_mut()
            {
                obj.insert("_initialPasswordHash".to_owned(), ph);
            }
            Ok(out)
        }
        "resellers.suspend" => {
            let id = req_str_param(params, "id", "reseller id is required")?;
            let res = store.update_reseller(
                id,
                &ResellerPatch {
                    suspended: Some(true),
                    ..Default::default()
                },
                &opts,
            )?;
            Ok(json!({ "reseller": res }))
        }
        "resellers.unsuspend" => {
            let id = req_str_param(params, "id", "reseller id is required")?;
            let res = store.update_reseller(
                id,
                &ResellerPatch {
                    suspended: Some(false),
                    ..Default::default()
                },
                &opts,
            )?;
            Ok(json!({ "reseller": res }))
        }
        "resellers.delete" => {
            let id = req_str_param(params, "id", "reseller id is required")?;
            store.delete_reseller(id, &opts)?;
            Ok(json!({ "ok": true, "deletedId": id }))
        }
        "resellers.acl_lists.put" => {
            let name = req_str_param(params, "name", "ACL list name is required")?.to_owned();
            let acl = body
                .get("acl")
                .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok())
                .unwrap_or_default();
            let list = store.upsert_reseller_acl_list(&ResellerAclList { name, acl }, &opts)?;
            Ok(json!({ "aclList": list }))
        }
        "resellers.acl_lists.delete" => {
            let name = req_str_param(params, "name", "ACL list name is required")?;
            store.delete_reseller_acl_list(name, &opts)?;
            Ok(json!({ "ok": true, "deleted": name }))
        }
        "resellers.acl_lists.apply" => {
            let name = req_str_param(params, "name", "ACL list name is required")?;
            let list = store
                .get_reseller_acl_list(name)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "ACL list not found"))?;
            let target_ids: Vec<String> = body
                .get("resellerIds")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let mut updated = Vec::new();
            for rid in target_ids {
                updated.push(store.update_reseller(
                    &rid,
                    &ResellerPatch {
                        acl: Some(list.acl.clone()),
                        ..Default::default()
                    },
                    &opts,
                )?);
            }
            Ok(json!({ "applied": updated }))
        }
        "resellers.web_stats.put" => {
            store
                .extended()
                .write_json("resellers/web-stats.json", body)?;
            Ok(body.clone())
        }
        "resellers.email" => {
            Ok(json!({ "ok": true, "queued": false, "recipients": store.list_resellers()?.len() }))
        }
        "domains.create" => {
            let aid = params
                .get("accountId")
                .or_else(|| body.get("accountId"))
                .and_then(Value::as_str)
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "accountId is required"))?;
            let acc = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            let ws_before = domain_workspace_view(store, &acc.id)?;
            let before_rev = ws_before
                .get("revision")
                .and_then(Value::as_str)
                .unwrap_or("");
            check_cas_hex(
                params,
                before_rev,
                "domain workspace revision conflict; reload and retry",
            )?;
            let name = req_str_param(body, "name", "domain name is required")?.to_owned();
            let kind = body
                .get("kind")
                .and_then(|v| serde_json::from_value::<xpanel_core::DomainKind>(v.clone()).ok())
                .unwrap_or(xpanel_core::DomainKind::Addon);
            let doc_root =
                opt_str_param(body, "docRoot").unwrap_or_else(|| format!("{}/{}", acc.home, name));
            let site_type = body
                .get("siteType")
                .and_then(|v| serde_json::from_value::<SiteType>(v.clone()).ok())
                .unwrap_or(SiteType::Php);
            let dom = store.create_domain(
                &NewDomain {
                    account_id: acc.id,
                    name,
                    kind,
                    parent_id: opt_str_param(body, "parentId"),
                    doc_root,
                    site_type,
                    upstream: opt_str_param(body, "upstream"),
                    redirect: body
                        .get("redirect")
                        .and_then(|v| serde_json::from_value(v.clone()).ok()),
                    php: body
                        .get("php")
                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                        .unwrap_or_else(|| default_php_settings(store)),
                    wildcard: body
                        .get("wildcard")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    certificate_id: opt_str_param(body, "certificateId"),
                    suspended: body
                        .get("suspended")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    expires_at: opt_str_param(body, "expiresAt"),
                    path_quota_mb: body
                        .get("pathQuotaMb")
                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                        .unwrap_or(Limit::Unlimited),
                    index_files: body
                        .get("indexFiles")
                        .and_then(|v| serde_json::from_value(v.clone()).ok()),
                    ipv4: opt_str_param(body, "ipv4"),
                    ipv6: opt_str_param(body, "ipv6"),
                    proxy: body
                        .get("proxy")
                        .and_then(|v| serde_json::from_value(v.clone()).ok()),
                    force_https: body.get("forceHttps").and_then(Value::as_bool),
                    site: body
                        .get("site")
                        .and_then(|v| serde_json::from_value(v.clone()).ok()),
                },
                &opts,
            )?;
            let mut out = domain_workspace_view(store, &dom.account_id)?;
            if let Some(obj) = out.as_object_mut() {
                obj.insert(
                    "domain".to_owned(),
                    serde_json::to_value(&dom).unwrap_or(Value::Null),
                );
            }
            Ok(out)
        }
        "domains.update" => {
            let did = req_str_param(params, "domainId", "domainId is required")?;
            let current = store
                .get_domain_by_id(did)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
            let ws_before = domain_workspace_view(store, &current.account_id)?;
            let before_rev = ws_before
                .get("revision")
                .and_then(Value::as_str)
                .unwrap_or("");
            check_cas_hex(
                params,
                before_rev,
                "domain workspace revision conflict; reload and retry",
            )?;
            let patch: DomainPatch = serde_json::from_value(body.clone()).map_err(|e| {
                XpanelError::new(ErrorCode::Validation, format!("invalid domain patch: {e}"))
            })?;
            let dom = store.update_domain(did, &patch, &opts)?;
            let mut out = domain_workspace_view(store, &dom.account_id)?;
            if let Some(obj) = out.as_object_mut() {
                obj.insert(
                    "domain".to_owned(),
                    serde_json::to_value(&dom).unwrap_or(Value::Null),
                );
            }
            Ok(out)
        }
        "domains.delete" => {
            let did = req_str_param(params, "domainId", "domainId is required")?;
            let current = store
                .get_domain_by_id(did)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
            let ws_before = domain_workspace_view(store, &current.account_id)?;
            let before_rev = ws_before
                .get("revision")
                .and_then(Value::as_str)
                .unwrap_or("");
            check_cas_hex(
                params,
                before_rev,
                "domain workspace revision conflict; reload and retry",
            )?;
            if let Some(confirm) = body.get("confirmName").and_then(Value::as_str)
                && !confirm.trim().eq_ignore_ascii_case(&current.name)
            {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "confirmation domain name does not match",
                ));
            }
            store.delete_domain(did, &opts)?;
            let mut out = domain_workspace_view(store, &current.account_id)?;
            if let Some(obj) = out.as_object_mut() {
                obj.insert("ok".to_owned(), Value::Bool(true));
                obj.insert("deletedId".to_owned(), Value::String(did.to_owned()));
            }
            Ok(out)
        }
        "domains.force_https" | "account.domains.force_https" => {
            let enabled = body
                .get("forceHttps")
                .or_else(|| body.get("enabled"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if let Some(arr) = body.get("domainIds").and_then(Value::as_array) {
                let mut ids = Vec::with_capacity(arr.len());
                for item in arr {
                    let s = item
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            XpanelError::new(
                                ErrorCode::Validation,
                                "domainIds must contain valid IDs",
                            )
                        })?;
                    ids.push(s.to_owned());
                }
                if ids.is_empty() {
                    return Err(XpanelError::new(
                        ErrorCode::Validation,
                        "at least one domainId is required",
                    ));
                }
                let mut target_aid = params
                    .get("accountId")
                    .or_else(|| body.get("accountId"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                for id in &ids {
                    let d = store
                        .get_domain_by_id(id)?
                        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
                    if d.kind == xpanel_core::DomainKind::Alias {
                        return Err(XpanelError::new(
                            ErrorCode::Validation,
                            "force HTTPS is not supported on alias domains",
                        ));
                    }
                    match &target_aid {
                        Some(aid) if aid != &d.account_id => {
                            return Err(XpanelError::new(
                                ErrorCode::Forbidden,
                                "domain belongs to a different account",
                            ));
                        }
                        None => target_aid = Some(d.account_id),
                        _ => {}
                    }
                }
                let aid = target_aid.ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "accountId is required")
                })?;
                let ws_before = domain_workspace_view(store, &aid)?;
                let before_rev = ws_before
                    .get("revision")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                check_cas_hex(
                    params,
                    before_rev,
                    "domain workspace revision conflict; reload and retry",
                )?;
                for id in &ids {
                    store.update_domain(
                        id,
                        &DomainPatch {
                            force_https: Some(Some(enabled)),
                            ..Default::default()
                        },
                        &opts,
                    )?;
                }
                let mut out = domain_workspace_view(store, &aid)?;
                if let Some(obj) = out.as_object_mut() {
                    obj.insert("updatedIds".to_owned(), json!(ids));
                }
                Ok(out)
            } else {
                let did = params
                    .get("domainId")
                    .or_else(|| body.get("domainId"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        XpanelError::new(ErrorCode::Validation, "domainId is required")
                    })?;
                let current = store
                    .get_domain_by_id(did)?
                    .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
                let ws_before = domain_workspace_view(store, &current.account_id)?;
                let before_rev = ws_before
                    .get("revision")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                check_cas_hex(
                    params,
                    before_rev,
                    "domain workspace revision conflict; reload and retry",
                )?;
                let dom = store.update_domain(
                    did,
                    &DomainPatch {
                        force_https: Some(Some(enabled)),
                        ..Default::default()
                    },
                    &opts,
                )?;
                let mut out = domain_workspace_view(store, &dom.account_id)?;
                if let Some(obj) = out.as_object_mut() {
                    obj.insert(
                        "domain".to_owned(),
                        serde_json::to_value(&dom).unwrap_or(Value::Null),
                    );
                }
                Ok(out)
            }
        }
        "account.domains.redirect" => {
            let did = params
                .get("domainId")
                .or_else(|| body.get("domainId"))
                .and_then(Value::as_str)
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "domainId is required"))?;
            let redirect = if body.get("clear").and_then(Value::as_bool) == Some(true)
                || body.get("to").is_none()
            {
                None
            } else {
                Some(xpanel_state::DomainRedirect {
                    to: req_str_param(body, "to", "redirect target URL is required")?.to_owned(),
                    code: body.get("code").and_then(Value::as_u64).unwrap_or(301) as u16,
                })
            };
            let dom = store.update_domain(
                did,
                &DomainPatch {
                    redirect: Some(redirect),
                    ..Default::default()
                },
                &opts,
            )?;
            Ok(json!({ "domain": dom }))
        }
        "account.domains.rename_primary" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let new_name =
                req_str_param(body, "primaryDomain", "primaryDomain is required")?.to_owned();
            let mut acc = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            acc.primary_domain = new_name.clone();
            store.write_json(
                &format!("accounts/{}/account.json", acc.username),
                &acc,
                0o600,
                &opts,
            )?;
            Ok(json!({ "account": Account::from(&acc), "primaryDomain": new_name }))
        }
        "domains.custom_config.put" | "domains.web_directives.put" => {
            let did = req_str_param(params, "domainId", "domainId is required")?.to_owned();
            let existing = store.get_domain_custom_config(&did)?;
            let dom = store
                .get_domain_by_id(&did)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
            let cfg = store.upsert_domain_custom_config(
                &NewDomainCustomConfig {
                    domain_id: did,
                    account_id: Some(dom.account_id),
                    domain_name: Some(dom.name),
                    nginx_include: opt_str_param(body, "nginxInclude").unwrap_or_else(|| {
                        existing
                            .as_ref()
                            .map(|e| e.nginx_include.clone())
                            .unwrap_or_default()
                    }),
                    apache_include: opt_str_param(body, "apacheInclude").unwrap_or_else(|| {
                        existing
                            .as_ref()
                            .map(|e| e.apache_include.clone())
                            .unwrap_or_default()
                    }),
                    user_ini: body
                        .get("userIni")
                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                        .unwrap_or_else(|| {
                            existing
                                .as_ref()
                                .map(|e| e.user_ini.clone())
                                .unwrap_or_default()
                        }),
                    custom_headers: body
                        .get("customHeaders")
                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                        .unwrap_or_else(|| {
                            existing
                                .as_ref()
                                .map(|e| e.custom_headers.clone())
                                .unwrap_or_default()
                        }),
                    cache_bypass_paths: body
                        .get("cacheBypassPaths")
                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                        .unwrap_or_else(|| {
                            existing
                                .as_ref()
                                .map(|e| e.cache_bypass_paths.clone())
                                .unwrap_or_default()
                        }),
                    updated_by: Some(caller.username().to_owned()),
                    updated_at: Some(now_iso_utc()),
                },
                &opts,
            )?;
            Ok(json!({ "customConfig": cfg }))
        }
        "domains.custom_config.delete" => {
            let did = req_str_param(params, "domainId", "domainId is required")?;
            store.delete_domain_custom_config(did, &opts)?;
            Ok(json!({ "ok": true, "domainId": did }))
        }
        "domains.site_settings.put" => {
            let did = req_str_param(params, "domainId", "domainId is required")?;
            let patch: DomainPatch = serde_json::from_value(body.clone()).map_err(|e| {
                XpanelError::new(ErrorCode::Validation, format!("invalid site settings: {e}"))
            })?;
            let dom = store.update_domain(did, &patch, &opts)?;
            Ok(json!({ "domain": dom }))
        }
        "domains.reverse_proxy.put" => {
            let did = req_str_param(params, "domainId", "domainId is required")?;
            let patch = DomainPatch {
                upstream: body.get("upstream").map(|v| v.as_str().map(str::to_owned)),
                proxy: body
                    .get("proxy")
                    .and_then(|v| serde_json::from_value(v.clone()).ok()),
                site_type: body
                    .get("upstream")
                    .and_then(Value::as_str)
                    .map(|_| SiteType::Proxy),
                ..Default::default()
            };
            let dom = store.update_domain(did, &patch, &opts)?;
            Ok(json!({ "domain": dom }))
        }
        "domains.htaccess.post" | "domains.htaccess.put" => {
            let did = req_str_param(params, "domainId", "domainId is required")?;
            if let Ok(prev) = store
                .extended()
                .read_or_default(&format!("domains/htaccess/{did}.json"), json!({}))
                && prev.get("content").and_then(Value::as_str).is_some()
            {
                let _ = store
                    .extended()
                    .write_json(&format!("domains/htaccess-backups/{did}.json"), &prev);
            }
            store
                .extended()
                .write_json(&format!("domains/htaccess/{did}.json"), body)?;
            Ok(json!({ "domainId": did, "htaccess": body }))
        }
        "domains.htaccess.restore" => {
            let did = req_str_param(params, "domainId", "domainId is required")?;
            let restored = if let Some(content) = body.get("content").and_then(Value::as_str) {
                json!({ "content": content, "restoredAt": now_iso_utc() })
            } else {
                let mut prev = store.extended().read_or_default(
                    &format!("domains/htaccess-backups/{did}.json"),
                    json!({ "content": "" }),
                )?;
                if let Some(obj) = prev.as_object_mut() {
                    obj.insert("restoredAt".to_owned(), Value::String(now_iso_utc()));
                }
                prev
            };
            store
                .extended()
                .write_json(&format!("domains/htaccess/{did}.json"), &restored)?;
            Ok(json!({ "ok": true, "domainId": did, "action": "restore", "htaccess": restored }))
        }
        "domains.htaccess.migrate-php" => {
            let did = req_str_param(params, "domainId", "domainId is required")?;
            let mut cur = store.extended().read_or_default(
                &format!("domains/htaccess/{did}.json"),
                json!({ "content": "" }),
            )?;
            let target_ver = body
                .get("phpVersion")
                .and_then(Value::as_str)
                .unwrap_or("fpm");
            if let Some(obj) = cur.as_object_mut() {
                obj.insert(
                    "migratedPhp".to_owned(),
                    Value::String(target_ver.to_owned()),
                );
                obj.insert("migratedAt".to_owned(), Value::String(now_iso_utc()));
            }
            store
                .extended()
                .write_json(&format!("domains/htaccess/{did}.json"), &cur)?;
            Ok(json!({ "ok": true, "domainId": did, "action": "migrate-php", "htaccess": cur }))
        }
        "domains.bulk_actions" => {
            let ids = body
                .get("domainIds")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "domainIds array is required")
                })?;
            let action = req_str_param(body, "action", "action is required")?;
            let mut updated = Vec::new();
            for v in ids {
                if let Some(id) = v.as_str()
                    && (action == "suspend" || action == "unsuspend")
                {
                    updated.push(store.update_domain(
                        id,
                        &DomainPatch {
                            suspended: Some(action == "suspend"),
                            ..Default::default()
                        },
                        &opts,
                    )?);
                }
            }
            Ok(json!({ "domains": updated }))
        }
        "service_users.create" => {
            let aid = params
                .get("accountId")
                .or_else(|| body.get("accountId"))
                .and_then(Value::as_str)
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "accountId is required"))?;
            let login = match opt_str_param(body, "login").filter(|s| !s.is_empty()) {
                Some(explicit) => explicit,
                None => {
                    let local_part = req_str_param(body, "localPart", "login is required")?;
                    let domain_id = req_str_param(body, "domainId", "domainId is required")?;
                    let domain = store
                        .get_domain_by_id(domain_id)?
                        .filter(|d| d.account_id == aid)
                        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
                    format!("{local_part}@{}", domain.name)
                }
            };
            let password_hash = params
                .get("_servicePasswordHash")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "password is required"))?;
            let default_email = !matches!(
                caller.team.as_ref(),
                Some(t)
                    if !t.roles.contains(&TeamRole::Administrator)
                        && !t.roles.contains(&TeamRole::Email)
            );
            let services = body
                .get("services")
                .and_then(|v| serde_json::from_value::<ServiceUserServices>(v.clone()).ok())
                .unwrap_or(ServiceUserServices {
                    email: body
                        .get("email")
                        .and_then(Value::as_bool)
                        .unwrap_or(default_email),
                    ftp: body.get("ftp").and_then(Value::as_bool).unwrap_or(false),
                    webdisk: body
                        .get("webdisk")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                });
            let ftp_dir = opt_str_param(body, "ftpDir").unwrap_or_default();
            if let Some(ref team) = caller.team
                && !team.roles.contains(&TeamRole::Administrator)
            {
                let allow_email = team.roles.contains(&TeamRole::Email);
                let allow_files = team.roles.contains(&TeamRole::Web);
                if services.email && !allow_email {
                    return Err(XpanelError::new(
                        ErrorCode::Forbidden,
                        "team member roles do not allow email service users",
                    ));
                }
                if (services.ftp
                    || services.webdisk
                    || !ftp_dir.is_empty()
                    || body.get("webdiskReadOnly").is_some())
                    && !allow_files
                {
                    return Err(XpanelError::new(
                        ErrorCode::Forbidden,
                        "team member roles do not allow FTP or Web Disk service users",
                    ));
                }
            }
            let mailbox_quota_mb = body
                .get("mailboxQuotaMb")
                .and_then(|v| serde_json::from_value::<Limit>(v.clone()).ok())
                .unwrap_or(Limit::Bounded(512));
            let su = store.create_service_user(
                &NewServiceUser {
                    id: None,
                    account_id: aid.to_owned(),
                    login,
                    password_hash,
                    services,
                    mailbox_quota_mb,
                    ftp_dir,
                    webdisk_read_only: body.get("webdiskReadOnly").and_then(Value::as_bool),
                },
                &opts,
            )?;
            Ok(json!({ "serviceUser": xpanel_state::ServiceUser::from(&su) }))
        }
        "service_users.update" => {
            let id = req_str_param(params, "id", "service user id is required")?;
            let existing = store
                .get_service_user(id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "service user not found"))?;
            let patch = ServiceUserPatch {
                services: body
                    .get("services")
                    .and_then(|v| serde_json::from_value(v.clone()).ok()),
                mailbox_quota_mb: body
                    .get("mailboxQuotaMb")
                    .and_then(|v| serde_json::from_value(v.clone()).ok()),
                ftp_dir: opt_str_param(body, "ftpDir"),
                webdisk_read_only: body.get("webdiskReadOnly").map(|v| v.as_bool()),
                password_hash: params
                    .get("_servicePasswordHash")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            };
            if let Some(ref team) = caller.team
                && !team.roles.contains(&TeamRole::Administrator)
            {
                let allow_email = team.roles.contains(&TeamRole::Email);
                let allow_files = team.roles.contains(&TeamRole::Web);
                if !allow_email
                    && ((existing.services.email
                        && !existing.services.ftp
                        && !existing.services.webdisk)
                        || patch.services.as_ref().is_some_and(|s| s.email)
                        || patch.mailbox_quota_mb.is_some())
                {
                    return Err(XpanelError::new(
                        ErrorCode::Forbidden,
                        "team member roles do not allow email service users",
                    ));
                }
                if !allow_files
                    && (((existing.services.ftp || existing.services.webdisk)
                        && !existing.services.email)
                        || patch.services.as_ref().is_some_and(|s| s.ftp || s.webdisk)
                        || patch.ftp_dir.is_some()
                        || patch.webdisk_read_only.is_some())
                {
                    return Err(XpanelError::new(
                        ErrorCode::Forbidden,
                        "team member roles do not allow FTP or Web Disk service users",
                    ));
                }
            }
            let su = store.update_service_user(id, &patch, &opts)?;
            Ok(json!({ "serviceUser": xpanel_state::ServiceUser::from(&su) }))
        }
        "service_users.delete" => {
            let id = req_str_param(params, "id", "service user id is required")?;
            let existing = store
                .get_service_user(id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "service user not found"))?;
            if let Some(ref team) = caller.team
                && !team.roles.contains(&TeamRole::Administrator)
            {
                let allow_email = team.roles.contains(&TeamRole::Email);
                let allow_files = team.roles.contains(&TeamRole::Web);
                if existing.services.email && !allow_email {
                    return Err(XpanelError::new(
                        ErrorCode::Forbidden,
                        "team member roles do not allow email service users",
                    ));
                }
                if (existing.services.ftp || existing.services.webdisk) && !allow_files {
                    return Err(XpanelError::new(
                        ErrorCode::Forbidden,
                        "team member roles do not allow FTP or Web Disk service users",
                    ));
                }
            }
            store.delete_service_user(id, &opts)?;
            Ok(json!({ "ok": true, "deletedId": id }))
        }
        "databases.create" => {
            let aid = params
                .get("accountId")
                .or_else(|| body.get("accountId"))
                .and_then(Value::as_str)
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "accountId is required"))?;
            let name = req_str_param(body, "name", "database name is required")?;
            let db = store.create_database(aid, name, &opts)?;
            Ok(json!({ "database": db }))
        }
        "databases.trash" | "databases.restore" => {
            let id = req_str_param(params, "id", "database id is required")?;
            let mut db = store
                .get_database(id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "database not found"))?;
            let acc = store
                .get_account_by_id(&db.account_id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            db.trashed_at = if op == "databases.trash" {
                Some(now_iso_utc())
            } else {
                None
            };
            store.write_json(
                &format!("accounts/{}/databases/{}.json", acc.username, db.name),
                &db,
                0o600,
                &opts,
            )?;
            Ok(json!({ "database": db }))
        }
        "databases.purge" => {
            let id = req_str_param(params, "id", "database id is required")?;
            store.delete_database(id, &opts)?;
            Ok(json!({ "ok": true, "deletedId": id }))
        }
        "databases.rename"
        | "databases.repair"
        | "databases.import"
        | "account.databases.charset" => {
            let id = params
                .get("id")
                .or_else(|| body.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if !id.is_empty()
                && let Some(db) = store.get_database(id)?
            {
                return Ok(json!({ "database": db, "ok": true }));
            }
            Ok(json!({ "ok": true }))
        }
        "databases.remote_hosts.put" | "account.db_remote_access.post" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let hosts: Vec<String> = body
                .get("hosts")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            store.extended().save_remote_db_hosts(aid, &hosts)?;
            Ok(json!({ "hosts": hosts }))
        }
        "database_users.create" => {
            let aid = params
                .get("accountId")
                .or_else(|| body.get("accountId"))
                .and_then(Value::as_str)
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "accountId is required"))?;
            let name = req_str_param(body, "name", "database user name is required")?.to_owned();
            let raw_pw = req_str_param(body, "password", "password is required")?;
            let auth_plugin = opt_str_param(body, "authPlugin");
            let auth_string = match auth_plugin.as_deref() {
                None | Some("mysql_native_password") => {
                    if raw_pw.len() == 41
                        && raw_pw.starts_with('*')
                        && raw_pw[1..]
                            .bytes()
                            .all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'))
                    {
                        raw_pw.to_owned()
                    } else {
                        xpanel_os::db::mysql_native_password_hash(raw_pw)?
                    }
                }
                _ => raw_pw.to_owned(),
            };
            let initial_grant = body
                .get("initialGrant")
                .and_then(|v| serde_json::from_value::<DatabaseGrant>(v.clone()).ok());
            let user = store.create_database_user(
                &NewDatabaseUser {
                    account_id: aid.to_owned(),
                    name,
                    auth_string,
                    auth_plugin,
                    initial_grant,
                },
                &opts,
            )?;
            Ok(json!({ "databaseUser": xpanel_state::DatabaseUser::from(&user) }))
        }
        "database_users.password" => {
            let id = req_str_param(params, "id", "database user id is required")?;
            let raw_pw = req_str_param(body, "password", "password is required")?;
            let existing = store
                .get_database_user(id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "database user not found"))?;
            let hash = if existing.auth_plugin == "mysql_native_password" {
                xpanel_os::db::mysql_native_password_hash(raw_pw)?
            } else {
                raw_pw.to_owned()
            };
            let user = store.update_database_user_password(id, &hash, None, &opts)?;
            Ok(json!({ "databaseUser": xpanel_state::DatabaseUser::from(&user) }))
        }
        "database_users.grant" => {
            let id = req_str_param(params, "id", "database user id is required")?;
            let grants: Vec<DatabaseGrant> = body
                .get("grants")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "grants array is required")
                })?;
            let user = store.set_database_user_grants(id, grants, &opts)?;
            Ok(json!({ "databaseUser": xpanel_state::DatabaseUser::from(&user) }))
        }
        "database_users.delete" => {
            let id = req_str_param(params, "id", "database user id is required")?;
            store.delete_database_user(id, &opts)?;
            Ok(json!({ "ok": true, "deletedId": id }))
        }
        "account.pg.databases.create" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let name = req_str_param(body, "name", "PostgreSQL database name is required")?;
            let owner = body.get("owner").and_then(Value::as_str);
            let db = store.create_postgresql_database(aid, name, owner, &opts)?;
            Ok(json!({ "database": db }))
        }
        "account.pg.databases.trash" | "account.pg.databases.restore" => {
            let id = req_str_param(params, "id", "PostgreSQL database id is required")?;
            let mut db = store.get_postgresql_database(id)?.ok_or_else(|| {
                XpanelError::new(ErrorCode::NotFound, "PostgreSQL database not found")
            })?;
            let acc = store
                .get_account_by_id(&db.account_id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            db.trashed_at = if op == "account.pg.databases.trash" {
                Some(now_iso_utc())
            } else {
                None
            };
            store.write_json(
                &format!(
                    "accounts/{}/postgresql/databases/{}.json",
                    acc.username, db.name
                ),
                &db,
                0o600,
                &opts,
            )?;
            Ok(json!({ "database": db }))
        }
        "account.pg.databases.delete" => {
            let id = req_str_param(params, "id", "PostgreSQL database id is required")?;
            store.delete_postgresql_database(id, &opts)?;
            Ok(json!({ "ok": true, "deletedId": id }))
        }
        "account.pg.users.create" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let name = req_str_param(body, "name", "PostgreSQL username is required")?;
            let pw = req_str_param(body, "password", "password is required")?;
            let u = store.create_postgresql_user(aid, name, pw, &opts)?;
            Ok(json!({ "user": xpanel_state::PostgresqlUser::from(&u) }))
        }
        "account.pg.users.password" => {
            let id = req_str_param(params, "id", "PostgreSQL user id is required")?;
            let pw = req_str_param(body, "password", "password is required")?;
            let u = store.update_postgresql_user_password(id, pw, &opts)?;
            Ok(json!({ "user": xpanel_state::PostgresqlUser::from(&u) }))
        }
        "account.pg.users.delete" => {
            let id = req_str_param(params, "id", "PostgreSQL user id is required")?;
            store.delete_postgresql_user(id, &opts)?;
            Ok(json!({ "ok": true, "deletedId": id }))
        }
        "dns.zones.put" => {
            let zone_name = req_str_param(params, "zone", "zone name is required")?;
            if let Some(rec_id) = body.get("deleteRecordId").and_then(Value::as_str) {
                let z = store.delete_dns_record(zone_name, rec_id, &opts)?;
                return Ok(json!({ "zone": z }));
            }
            if let Some(add) = body.get("addRecord") {
                let rname = req_str_param(add, "name", "record name is required")?;
                let rtype: DnsRecordType =
                    serde_json::from_value(add.get("type").cloned().unwrap_or(Value::Null))
                        .map_err(|_| {
                            XpanelError::new(
                                ErrorCode::Validation,
                                "valid DNS record type is required",
                            )
                        })?;
                let ttl = add.get("ttl").and_then(Value::as_u64).unwrap_or(3600) as u32;
                let content = req_str_param(add, "content", "record content is required")?;
                let priority = add
                    .get("priority")
                    .and_then(Value::as_u64)
                    .map(|p| p as u16);
                let z =
                    store.add_dns_record(zone_name, rname, rtype, ttl, content, priority, &opts)?;
                return Ok(json!({ "zone": z }));
            }
            let existing = store.get_zone(zone_name)?;
            let mut records: Vec<DnsRecord> = match body.get("records") {
                Some(raw) => {
                    serde_json::from_value::<Vec<DnsRecord>>(raw.clone()).map_err(|e| {
                        XpanelError::new(ErrorCode::Validation, format!("invalid DNS records: {e}"))
                    })?
                }
                None => existing
                    .as_ref()
                    .map(|e| e.records.clone())
                    .unwrap_or_default(),
            };
            for rec in &mut records {
                if rec.zone.trim().is_empty() {
                    rec.zone = zone_name.to_owned();
                }
            }
            let zone = DnsZoneState {
                id: existing
                    .as_ref()
                    .map(|e| e.id.clone())
                    .unwrap_or_else(|| Uuid::new_v4().to_string()),
                account_id: opt_str_param(body, "accountId")
                    .or_else(|| existing.as_ref().and_then(|e| e.account_id.clone())),
                name: zone_name.to_owned(),
                serial: existing.map(|e| e.serial.saturating_add(1)).unwrap_or(1),
                records,
                replica: body
                    .get("replica")
                    .and_then(|v| serde_json::from_value(v.clone()).ok()),
            };
            let z = store.upsert_zone(&zone, &opts)?;
            Ok(json!({ "zone": z }))
        }
        "dns.zones.delete" => {
            let zone_name = req_str_param(params, "zone", "zone name is required")?;
            store.delete_zone(zone_name, &opts)?;
            Ok(json!({ "ok": true, "deleted": zone_name }))
        }
        "dns.templates.put" => {
            let name = req_str_param(body, "name", "template name is required")?.to_owned();
            let raw_records = body.get("records").ok_or_else(|| {
                XpanelError::new(ErrorCode::Validation, "records array is required")
            })?;
            let records: Vec<DnsTemplateRecord> = serde_json::from_value(raw_records.clone())
                .map_err(|e| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        format!("invalid template records: {e}"),
                    )
                })?;
            let tmpl = DnsTemplate {
                name,
                records,
                updated_at: now_iso_utc(),
            };
            store.extended().save_dns_template(&tmpl)?;
            Ok(json!({ "template": tmpl }))
        }
        "dns.templates.apply" => {
            let name = req_str_param(body, "template", "template name is required")?;
            let zone_name = req_str_param(body, "zone", "zone name is required")?;
            let tmpl = store
                .extended()
                .get_dns_template(name)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "DNS template not found"))?;
            let mut zone = store
                .get_zone(zone_name)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "DNS zone not found"))?;
            for r in tmpl.records {
                if let Ok(rtype) = serde_json::from_value::<DnsRecordType>(Value::String(
                    r.r#type.to_ascii_uppercase(),
                )) {
                    zone = store.add_dns_record(
                        zone_name, &r.name, rtype, r.ttl, &r.content, r.priority, &opts,
                    )?;
                }
            }
            Ok(json!({ "zone": zone }))
        }
        "dns.dnssec.post" => {
            let zone_name = req_str_param(params, "zone", "zone name is required")?;
            store
                .extended()
                .write_json(&format!("dns/dnssec/{zone_name}.json"), body)?;
            Ok(json!({ "zone": zone_name, "dnssec": body }))
        }
        "dns.zone_file.preview" => Ok(json!({ "preview": body })),
        "dns.email_auth.batch" => {
            let domains_arr = body
                .get("domains")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "domains array is required")
                })?;
            let mut results = Vec::with_capacity(domains_arr.len());
            for item in domains_arr {
                let Some(dom_name) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    return Err(XpanelError::new(
                        ErrorCode::Validation,
                        "each entry in domains must be a non-empty domain name",
                    ));
                };
                match store.get_zone(dom_name)? {
                    Some(zone) => {
                        let has_spf = zone.records.iter().any(|r| {
                            r.r#type == DnsRecordType::Txt
                                && r.content.trim_start_matches('"').starts_with("v=spf1")
                        });
                        if !has_spf {
                            let spf_val = opt_str_param(body, "spfValue")
                                .unwrap_or_else(|| "v=spf1 a mx ~all".to_owned());
                            let _ = store.add_dns_record(
                                dom_name,
                                dom_name,
                                DnsRecordType::Txt,
                                3600,
                                &spf_val,
                                None,
                                &opts,
                            )?;
                            results.push(json!({ "domain": dom_name, "status": "updated" }));
                        } else {
                            results.push(json!({ "domain": dom_name, "status": "unchanged" }));
                        }
                    }
                    None => {
                        results.push(json!({ "domain": dom_name, "status": "not_found" }));
                    }
                }
            }
            Ok(json!({ "ok": true, "results": results }))
        }
        "dns.cleanup" => {
            let active_domains: HashSet<String> = store
                .list_domains(None)?
                .into_iter()
                .map(|d| d.name.to_ascii_lowercase())
                .collect();
            let zones = store.list_zones(None)?;
            let orphan_zones: Vec<String> = zones
                .into_iter()
                .filter(|z| !active_domains.contains(&z.name.to_ascii_lowercase()))
                .map(|z| z.name)
                .collect();
            let apply = body.get("confirm").and_then(Value::as_bool) == Some(true)
                && body.get("dryRun").and_then(Value::as_bool) != Some(true);
            let mut removed = Vec::new();
            if apply {
                for zname in &orphan_zones {
                    store.delete_zone(zname, &opts)?;
                    removed.push(zname.clone());
                }
            }
            Ok(json!({
                "ok": true,
                "orphanZones": orphan_zones,
                "removed": removed,
                "dryRun": !apply,
            }))
        }
        "certificates.create" | "certificates.install" => {
            let input: NewCertificate = serde_json::from_value(body.clone()).map_err(|e| {
                XpanelError::new(
                    ErrorCode::Validation,
                    format!("invalid certificate payload: {e}"),
                )
            })?;
            let cert = store.upsert_certificate(&input, &opts)?;
            Ok(json!({ "certificate": cert }))
        }
        "certificates.delete" => {
            let id = req_str_param(params, "id", "certificate id is required")?;
            store.delete_certificate(id, &opts)?;
            Ok(json!({ "ok": true, "deletedId": id }))
        }
        "certificate_workspace.post" | "certificate_workspace.sub" => {
            if !caller.is_root() {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "root role is required",
                ));
            }
            let sub = params
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("settings");
            store.extended().write_json(
                &format!("tls/workspace-{}.json", sub.replace('/', "-")),
                body,
            )?;
            Ok(json!({ "ok": true, "data": body }))
        }
        "certificate_workspace.delete" => {
            if !caller.is_root() {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "root role is required",
                ));
            }
            let id = req_str_param(params, "id", "certificate id or path is required")?;
            let certs = store.list_certificates(None)?;
            if let Some(cert) = certs.into_iter().find(|c| c.id.eq_ignore_ascii_case(id)) {
                if let Principal::Reseller { id: rid, .. } = &caller.principal {
                    let owned = match cert.account_id.as_deref() {
                        Some(aid) => {
                            store
                                .get_account_by_id(aid)?
                                .and_then(|a| a.owner_id)
                                .as_deref()
                                == Some(rid.as_str())
                        }
                        None => false,
                    };
                    if !owned {
                        return Err(XpanelError::new(
                            ErrorCode::Forbidden,
                            "certificate is outside reseller scope",
                        ));
                    }
                }
                store.delete_certificate(&cert.id, &opts)?;
                return Ok(json!({ "ok": true, "removedCertificateId": cert.id }));
            }
            let rel = format!("tls/workspace-{}.json", id.replace('/', "-"));
            if store.extended().read_value_if_exists(&rel)?.is_some() {
                store.extended().remove(&rel)?;
                return Ok(json!({ "ok": true, "deleted": id }));
            }
            Err(XpanelError::new(
                ErrorCode::NotFound,
                "certificate not found",
            ))
        }
        "cron.create" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let schedule = req_str_param(body, "schedule", "cron schedule is required")?;
            let command = req_str_param(body, "command", "cron command is required")?;
            let comment = body.get("comment").and_then(Value::as_str).unwrap_or("");
            let enabled = body.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            let max_runtime = body
                .get("maxRuntimeSec")
                .and_then(Value::as_u64)
                .map(|n| n as u32);
            let job = store.create_cron_job(
                aid,
                schedule,
                command,
                comment,
                enabled,
                max_runtime,
                &opts,
            )?;
            Ok(json!({ "job": job }))
        }
        "cron.update" => {
            let id = req_str_param(params, "id", "cron job id is required")?;
            let job = store.update_cron_job(
                id,
                opt_str_param(body, "schedule"),
                opt_str_param(body, "command"),
                opt_str_param(body, "comment"),
                body.get("enabled").and_then(Value::as_bool),
                body.get("maxRuntimeSec")
                    .map(|v| v.as_u64().map(|n| n as u32)),
                &opts,
            )?;
            Ok(json!({ "job": job }))
        }
        "cron.delete" => {
            let id = req_str_param(params, "id", "cron job id is required")?;
            store.delete_cron_job(id, &opts)?;
            Ok(json!({ "ok": true, "deletedId": id }))
        }
        "cron.mailto.put" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            store
                .extended()
                .write_json(&format!("cron/mailto/{aid}.json"), body)?;
            Ok(body.clone())
        }
        "cron.compat" => Ok(json!({ "ok": true })),
        "dynamic_dns.create" | "dynamic_dns.delete" | "dynamic_dns.rotate" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let rel = format!("dns/dynamic/{aid}.json");
            let mut cur = store
                .extended()
                .read_or_default(&rel, json!({ "entries": [] }))?;
            if op == "dynamic_dns.create" {
                let mut entry = body.clone();
                if let Some(obj) = entry.as_object_mut() {
                    obj.entry("id".to_owned())
                        .or_insert_with(|| Value::String(Uuid::new_v4().to_string()));
                    obj.entry("token".to_owned())
                        .or_insert_with(|| Value::String(Uuid::new_v4().simple().to_string()));
                }
                if let Some(arr) = cur.get_mut("entries").and_then(Value::as_array_mut) {
                    arr.push(entry);
                }
            } else if op == "dynamic_dns.delete" {
                let id = req_str_param(params, "id", "dynamic DNS entry id is required")?;
                if let Some(arr) = cur.get_mut("entries").and_then(Value::as_array_mut) {
                    arr.retain(|e| e.get("id").and_then(Value::as_str) != Some(id));
                }
            } else {
                let id = req_str_param(params, "id", "dynamic DNS entry id is required")?;
                if let Some(arr) = cur.get_mut("entries").and_then(Value::as_array_mut) {
                    for e in arr.iter_mut() {
                        if e.get("id").and_then(Value::as_str) == Some(id)
                            && let Some(obj) = e.as_object_mut()
                        {
                            obj.insert(
                                "token".to_owned(),
                                Value::String(Uuid::new_v4().simple().to_string()),
                            );
                        }
                    }
                }
            }
            store.extended().write_json(&rel, &cur)?;
            Ok(cur)
        }
        "backups.destinations.create" => {
            let dest = BackupDestination {
                id: opt_str_param(body, "id").unwrap_or_else(|| Uuid::new_v4().to_string()),
                name: req_str_param(body, "name", "destination name is required")?.to_owned(),
                protocol: opt_str_param(body, "protocol").unwrap_or_else(|| "s3".to_owned()),
                host: opt_str_param(body, "host").unwrap_or_default(),
                bucket_or_path: opt_str_param(body, "bucketOrPath").unwrap_or_default(),
                enabled: body.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                retention_days: body
                    .get("retentionDays")
                    .and_then(Value::as_u64)
                    .unwrap_or(30) as u32,
                updated_at: now_iso_utc(),
            };
            store.extended().save_backup_destination(&dest)?;
            Ok(json!({ "destination": dest }))
        }
        "backups.destinations.delete" => {
            let id = req_str_param(params, "id", "destination id is required")?;
            store.extended().delete_backup_destination(id)?;
            Ok(json!({ "ok": true, "deletedId": id }))
        }
        "backups.schedule.put" => {
            let sched: BackupSchedule = serde_json::from_value(json!({
                "enabled": body.get("enabled").and_then(Value::as_bool).unwrap_or(false),
                "frequency": body.get("frequency").and_then(Value::as_str).unwrap_or("daily"),
                "retainCount": body.get("retainCount").and_then(Value::as_u64).unwrap_or(7),
                "selectedAccountIds": body.get("selectedAccountIds").cloned().unwrap_or_else(|| json!([])),
                "destinationIds": body.get("destinationIds").cloned().unwrap_or_else(|| json!([])),
                "includeDatabases": body.get("includeDatabases").and_then(Value::as_bool).unwrap_or(true),
                "includeMail": body.get("includeMail").and_then(Value::as_bool).unwrap_or(true),
                "updatedAt": now_iso_utc(),
            }))
            .map_err(|e| XpanelError::new(ErrorCode::Validation, format!("invalid backup schedule: {e}")))?;
            store.extended().save_backup_schedule(&sched)?;
            Ok(json!({ "schedule": sched }))
        }
        "backups.snapshots.create" => {
            let aid = opt_str_param(body, "accountId").unwrap_or_default();
            let acc = if aid.is_empty() {
                None
            } else {
                store.get_account_by_id(&aid)?
            };
            let snap = BackupSnapshotRecord {
                id: Uuid::new_v4().to_string(),
                account_id: acc.as_ref().map(|a| a.id.clone()).unwrap_or(aid),
                username: acc
                    .map(|a| a.username)
                    .unwrap_or_else(|| "system".to_owned()),
                kind: opt_str_param(body, "kind").unwrap_or_else(|| "manual".to_owned()),
                size_bytes: 0,
                files: BTreeMap::new(),
                databases: Vec::new(),
                created_at: now_iso_utc(),
            };
            store.extended().save_backup_snapshot(&snap)?;
            Ok(json!({ "snapshot": snap }))
        }
        "backups.snapshots.restore_file" | "backups.workspace.dispatch" => Err(XpanelError::new(
            ErrorCode::EngineUnavailable,
            "snapshot and backup workspace operations require the host backup engine",
        )),
        "firewall.policy.put" => {
            let mut fw = store.get_firewall_state()?;
            if let Some(enabled) = body.get("enabled").and_then(Value::as_bool) {
                fw.enabled = Some(enabled);
            }
            if let Some(bp) = body.get("blockPing").and_then(Value::as_bool) {
                fw.block_ping = Some(bp);
            }
            let saved = store.save_firewall_state(&fw, &opts)?;
            Ok(serde_json::to_value(saved).unwrap_or(Value::Null))
        }
        "firewall.rules.create" => {
            let kind: FirewallRuleKind = match body.get("kind") {
                Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        format!("invalid firewall rule kind: {e}"),
                    )
                })?,
                None => FirewallRuleKind::Port,
            };
            let action: FirewallAction = match body.get("action") {
                Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        format!("invalid firewall rule action: {e}"),
                    )
                })?,
                None => FirewallAction::Accept,
            };
            let protocol: Option<FirewallProtocol> = match body.get("protocol") {
                Some(Value::Null) | None => None,
                Some(v) => Some(serde_json::from_value(v.clone()).map_err(|e| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        format!("invalid firewall protocol: {e}"),
                    )
                })?),
            };
            let rule = FirewallRule {
                id: opt_str_param(body, "id").unwrap_or_else(|| Uuid::new_v4().to_string()),
                kind,
                action,
                protocol,
                port: opt_str_param(body, "port"),
                source: opt_str_param(body, "source"),
                forward_to: opt_str_param(body, "forwardTo"),
                list: opt_str_param(body, "list"),
                comment: opt_str_param(body, "comment").unwrap_or_default(),
                enabled: body.get("enabled").and_then(Value::as_bool).unwrap_or(true),
            };
            let saved = store.add_firewall_rule(&rule, &opts)?;
            Ok(serde_json::to_value(saved).unwrap_or(Value::Null))
        }
        "firewall.rules.update" => {
            let id = req_str_param(params, "id", "rule id is required")?;
            let mut fw = store.get_firewall_state()?;
            let rule =
                fw.rules.iter_mut().find(|r| r.id == id).ok_or_else(|| {
                    XpanelError::new(ErrorCode::NotFound, "firewall rule not found")
                })?;
            if let Some(enabled) = body.get("enabled").and_then(Value::as_bool) {
                rule.enabled = enabled;
            }
            if let Some(comment) = opt_str_param(body, "comment") {
                rule.comment = comment;
            }
            if let Some(port) = opt_str_param(body, "port") {
                rule.port = Some(port);
            }
            if let Some(source) = opt_str_param(body, "source") {
                rule.source = Some(source);
            }
            let saved = store.save_firewall_state(&fw, &opts)?;
            Ok(serde_json::to_value(saved).unwrap_or(Value::Null))
        }
        "firewall.rules.delete" => {
            let id = req_str_param(params, "id", "rule id is required")?;
            let saved = store.delete_firewall_rule(id, &opts)?;
            Ok(serde_json::to_value(saved).unwrap_or(Value::Null))
        }
        "firewall.import" => {
            let fw: StoredFirewallState = serde_json::from_value(body.clone()).map_err(|e| {
                XpanelError::new(
                    ErrorCode::Validation,
                    format!("invalid firewall state: {e}"),
                )
            })?;
            let saved = store.save_firewall_state(&fw, &opts)?;
            Ok(serde_json::to_value(saved).unwrap_or(Value::Null))
        }
        "firewall.confirm" | "firewall.staged.apply" => {
            store.extended().write_json(
                "firewall/staged.json",
                &json!({ "staged": false, "confirmedAt": now_iso_utc() }),
            )?;
            Ok(json!({ "confirmed": true }))
        }
        "firewall.prefix_lists.put" => {
            let name = req_str_param(params, "name", "prefix list name is required")?;
            let entries: Vec<String> = match body.get("entries") {
                Some(Value::String(raw)) => raw
                    .lines()
                    .map(|l| l.split('#').next().unwrap_or("").trim())
                    .filter(|l| !l.is_empty())
                    .map(str::to_owned)
                    .collect(),
                Some(Value::Array(arr)) => {
                    let mut out = Vec::with_capacity(arr.len());
                    for item in arr {
                        let s = item.as_str().map(str::trim).ok_or_else(|| {
                            XpanelError::new(
                                ErrorCode::Validation,
                                "prefix list entries must be strings",
                            )
                        })?;
                        if !s.is_empty() {
                            out.push(s.to_owned());
                        }
                    }
                    out
                }
                _ => {
                    return Err(XpanelError::new(
                        ErrorCode::Validation,
                        "prefix list entries are required",
                    ));
                }
            };
            let mut fw = store.upsert_prefix_list(name, &entries, &opts)?;
            if let Some(action_val) = body.get("action") {
                let action: FirewallAction =
                    serde_json::from_value(action_val.clone()).map_err(|_| {
                        XpanelError::new(ErrorCode::Validation, "invalid firewall rule action")
                    })?;
                let has_rule = fw.rules.iter().any(|r| {
                    r.kind == FirewallRuleKind::PrefixList && r.list.as_deref() == Some(name)
                });
                if !has_rule {
                    let ports = opt_str_param(body, "ports")
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty());
                    let rule = FirewallRule {
                        id: format!("list-{name}"),
                        kind: FirewallRuleKind::PrefixList,
                        action,
                        protocol: ports.as_ref().map(|_| FirewallProtocol::Both),
                        port: ports,
                        source: None,
                        forward_to: None,
                        list: Some(name.to_owned()),
                        comment: format!("prefix list {name}"),
                        enabled: true,
                    };
                    fw.rules.insert(0, rule);
                    fw = store.save_firewall_state(&fw, &opts)?;
                }
            }
            Ok(serde_json::to_value(fw).unwrap_or(Value::Null))
        }
        "firewall.prefix_lists.delete" => {
            let name = req_str_param(params, "name", "prefix list name is required")?;
            let mut fw = store.get_firewall_state()?;
            if !fw.prefix_lists.iter().any(|l| l.name == name) {
                return Err(XpanelError::new(
                    ErrorCode::NotFound,
                    "prefix list not found",
                ));
            }
            fw.prefix_lists.retain(|l| l.name != name);
            fw.rules.retain(|r| r.list.as_deref() != Some(name));
            let saved = store.save_firewall_state(&fw, &opts)?;
            Ok(serde_json::to_value(saved).unwrap_or(Value::Null))
        }
        "ips.save" => {
            let entry = ServerIpEntry {
                id: opt_str_param(body, "id").unwrap_or_else(|| Uuid::new_v4().to_string()),
                address: req_str_param(body, "address", "IP address is required")?.to_owned(),
                version: body.get("version").and_then(Value::as_u64).unwrap_or(4) as u8,
                prefix_length: body
                    .get("prefixLength")
                    .and_then(Value::as_u64)
                    .unwrap_or(32) as u8,
                interface_name: opt_str_param(body, "interfaceName")
                    .unwrap_or_else(|| "eth0".to_owned()),
                role: body
                    .get("role")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or(IpRole::Shared),
                owner_kind: body
                    .get("ownerKind")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or(IpOwnerKind::Root),
                owner_id: opt_str_param(body, "ownerId"),
                ptr_hostname: opt_str_param(body, "ptrHostname"),
                is_primary: body
                    .get("isPrimary")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                notes: opt_str_param(body, "notes").unwrap_or_default(),
                reserved: body.get("reserved").and_then(Value::as_bool),
                public_address: opt_str_param(body, "publicAddress"),
                releasing: None,
            };
            let mut pool = store.get_ip_pool()?;
            pool.push(entry);
            let saved = store.save_ip_pool(&pool, &opts)?;
            Ok(json!({ "ips": saved }))
        }
        "ips.update" => {
            let id = req_str_param(params, "id", "IP id is required")?;
            let mut pool = store.get_ip_pool()?;
            let entry = pool
                .iter_mut()
                .find(|e| e.id == id)
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "IP entry not found"))?;
            if let Some(notes) = opt_str_param(body, "notes") {
                entry.notes = notes;
            }
            if let Some(reserved) = body.get("reserved").and_then(Value::as_bool) {
                entry.reserved = Some(reserved);
            }
            let saved = store.save_ip_pool(&pool, &opts)?;
            Ok(json!({ "ips": saved }))
        }
        "ips.delete" => {
            let id = req_str_param(params, "id", "IP id is required")?;
            let mut pool = store.get_ip_pool()?;
            let before = pool.len();
            pool.retain(|e| e.id != id);
            if pool.len() == before {
                return Err(XpanelError::new(ErrorCode::NotFound, "IP entry not found"));
            }
            let saved = store.save_ip_pool(&pool, &opts)?;
            Ok(json!({ "ips": saved }))
        }
        "ips.ranges.put" => {
            let ranges: Vec<Ipv6Range> =
                serde_json::from_value(body.get("ranges").cloned().unwrap_or_else(|| json!([])))
                    .map_err(|e| {
                        XpanelError::new(ErrorCode::Validation, format!("invalid IPv6 ranges: {e}"))
                    })?;
            let saved = store.save_ipv6_ranges(&ranges, &opts)?;
            Ok(json!({ "ranges": saved }))
        }
        "ips.change_many" | "ips.migrate" | "ips.rebuild" => {
            Ok(json!({ "ips": store.get_ip_pool()?, "ok": true }))
        }
        "mail.ips.put" => {
            let cfg: MailIpConfig = serde_json::from_value(body.clone()).map_err(|e| {
                XpanelError::new(
                    ErrorCode::Validation,
                    format!("invalid mail IP config: {e}"),
                )
            })?;
            let saved = store.save_mail_ip_config(&cfg, &opts)?;
            Ok(serde_json::to_value(saved).unwrap_or(Value::Null))
        }
        "mail.domain_forwarders.create" => {
            let aid = caller.account_id().unwrap_or("").to_owned();
            let item = DomainForwarder {
                id: Uuid::new_v4().to_string(),
                account_id: aid,
                from_domain: req_str_param(body, "fromDomain", "fromDomain is required")?
                    .to_owned(),
                to_domain: req_str_param(body, "toDomain", "toDomain is required")?.to_owned(),
                created_at: now_iso_utc(),
                updated_at: now_iso_utc(),
            };
            store.extended().save_domain_forwarder(&item)?;
            Ok(json!({ "forwarder": item }))
        }
        "mail.domain_forwarders.delete" => {
            let id = params
                .get("id")
                .or_else(|| body.get("id"))
                .and_then(Value::as_str)
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "id is required"))?;
            store.extended().delete_domain_forwarder(id)?;
            Ok(json!({ "ok": true, "deletedId": id }))
        }
        "mail.forwarders.create" => {
            let aid = caller.account_id().unwrap_or("").to_owned();
            let item = EmailForwarder {
                id: Uuid::new_v4().to_string(),
                account_id: aid,
                source: req_str_param(body, "source", "source email is required")?.to_owned(),
                destination: req_str_param(body, "destination", "destination email is required")?
                    .to_owned(),
                created_at: now_iso_utc(),
                updated_at: now_iso_utc(),
            };
            store.extended().save_email_forwarder(&item)?;
            Ok(json!({ "forwarder": item }))
        }
        "mail.forwarders.delete" => {
            let id = params
                .get("id")
                .or_else(|| body.get("id"))
                .and_then(Value::as_str)
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "id is required"))?;
            store.extended().delete_email_forwarder(id)?;
            Ok(json!({ "ok": true, "deletedId": id }))
        }
        "mail.mailing_lists.create" => {
            let aid = caller.account_id().unwrap_or("").to_owned();
            let name = req_str_param(body, "name", "list name is required")?.to_owned();
            let domain = req_str_param(body, "domain", "domain is required")?.to_owned();
            let item = MailingList {
                id: Uuid::new_v4().to_string(),
                account_id: aid,
                list_address: format!("{name}@{domain}"),
                name,
                domain,
                admin_email: opt_str_param(body, "adminEmail").unwrap_or_default(),
                archive_public: body
                    .get("archivePublic")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                members: body
                    .get("members")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default(),
                created_at: now_iso_utc(),
                updated_at: now_iso_utc(),
            };
            store.extended().save_mailing_list(&item)?;
            Ok(json!({ "list": item }))
        }
        "mail.mailing_lists.delete" => {
            let id = params
                .get("id")
                .or_else(|| body.get("id"))
                .and_then(Value::as_str)
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "id is required"))?;
            store.extended().delete_mailing_list(id)?;
            Ok(json!({ "ok": true, "deletedId": id }))
        }
        "mail.mailing_lists.password" | "server.mailing_lists.password" => {
            let id = req_str_param(params, "id", "mailing list id is required")?;
            let list = store
                .extended()
                .get_mailing_list(id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "mailing list not found"))?;
            let pw = req_str_param(body, "password", "password is required")?;
            if pw.len() < 8 || pw.len() > 1024 {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "password must be 8 to 1024 bytes",
                ));
            }
            let rel = format!("mail/mailing-lists-moderation/{id}.json");
            let mut cur = store.extended().read_or_default(&rel, json!({}))?;
            if let Some(obj) = cur.as_object_mut() {
                obj.insert(
                    "passwordHash".to_owned(),
                    Value::String(sha256_hex_bytes(pw.as_bytes())),
                );
                obj.insert("updatedAt".to_owned(), Value::String(now_iso_utc()));
            }
            store.extended().write_json(&rel, &cur)?;
            Ok(json!({ "ok": true, "id": list.id }))
        }
        "mail.mailing_lists.moderation.put" => {
            let id = req_str_param(params, "id", "mailing list id is required")?;
            let list = store
                .extended()
                .get_mailing_list(id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "mailing list not found"))?;
            let moderation = req_str_param(body, "moderation", "moderation policy is required")?;
            if !matches!(moderation, "open" | "members" | "moderated") {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "moderation must be open, members, or moderated",
                ));
            }
            let self_sub = req_str_param(body, "selfSubscription", "selfSubscription is required")?;
            if !matches!(self_sub, "open" | "closed") {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "selfSubscription must be open or closed",
                ));
            }
            let policy = body.get("policy").cloned().unwrap_or_else(|| json!({}));
            if !policy.is_object() {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "policy must be an object",
                ));
            }
            let rel = format!("mail/mailing-lists-moderation/{id}.json");
            let cur = store.extended().read_or_default(&rel, json!({}))?;
            let cur_mod = cur
                .get("moderation")
                .and_then(Value::as_str)
                .unwrap_or("open");
            let cur_sub = cur
                .get("selfSubscription")
                .and_then(Value::as_str)
                .unwrap_or("closed");
            let cur_pol = cur.get("policy").cloned().unwrap_or_else(|| {
                json!({
                    "moderators": [],
                    "moderatedMembers": [],
                    "allowedSenders": [],
                    "blockedSenders": [],
                    "maxMessageKb": 10240,
                    "notifySender": true
                })
            });
            let cur_rev_payload = json!({
                "namespace": "list-moderation:v1",
                "id": list.id,
                "members": list.members,
                "moderation": cur_mod,
                "selfSubscription": cur_sub,
                "policy": cur_pol,
            });
            let cur_rev = sha256_hex_bytes(cur_rev_payload.to_string().as_bytes());
            check_cas_hex(
                params,
                &cur_rev,
                "mailing list changed; reload before saving",
            )?;
            let doc = json!({
                "moderation": moderation,
                "selfSubscription": self_sub,
                "policy": policy,
                "updatedAt": now_iso_utc(),
            });
            store.extended().write_json(&rel, &doc)?;
            let next_rev_payload = json!({
                "namespace": "list-moderation:v1",
                "id": list.id,
                "members": list.members,
                "moderation": moderation,
                "selfSubscription": self_sub,
                "policy": doc["policy"],
            });
            let next_rev = sha256_hex_bytes(next_rev_payload.to_string().as_bytes());
            Ok(json!({
                "id": list.id,
                "address": list.list_address,
                "members": list.members,
                "moderation": moderation,
                "selfSubscription": self_sub,
                "policy": doc["policy"],
                "revision": next_rev,
                "gated": moderation != "open",
                "stateChanged": true,
            }))
        }
        "mail.mailing_lists.moderation.queue" | "mail.boxtrapper.put" | "mail.boxtrapper.queue" => {
            Err(XpanelError::new(
                ErrorCode::EngineUnavailable,
                "mailbox moderation and BoxTrapper queue calls require the host agent",
            ))
        }
        "mail.filters.create" => {
            let aid = caller.account_id().unwrap_or("").to_owned();
            let rules: Vec<EmailFilterRule> = body
                .get("rules")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let item = EmailFilter {
                id: Uuid::new_v4().to_string(),
                account_id: aid,
                mailbox: opt_str_param(body, "mailbox"),
                name: req_str_param(body, "name", "filter name is required")?.to_owned(),
                rules,
                action: opt_str_param(body, "action").unwrap_or_else(|| "deliver".to_owned()),
                action_target: opt_str_param(body, "actionTarget"),
                enabled: body.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                priority: body.get("priority").and_then(Value::as_u64).unwrap_or(10) as u32,
                created_at: now_iso_utc(),
                updated_at: now_iso_utc(),
            };
            store.extended().save_email_filter(&item)?;
            Ok(json!({ "filter": item }))
        }
        "mail.filters.update" => {
            let id = req_str_param(params, "id", "filter id is required")?;
            let mut item = store
                .extended()
                .get_email_filter(id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "email filter not found"))?;
            if let Some(name) = opt_str_param(body, "name") {
                item.name = name;
            }
            if let Some(enabled) = body.get("enabled").and_then(Value::as_bool) {
                item.enabled = enabled;
            }
            if let Some(prio) = body.get("priority").and_then(Value::as_u64) {
                item.priority = prio as u32;
            }
            item.updated_at = now_iso_utc();
            store.extended().save_email_filter(&item)?;
            Ok(json!({ "filter": item }))
        }
        "mail.filters.delete" => {
            let id = req_str_param(params, "id", "filter id is required")?;
            store.extended().delete_email_filter(id)?;
            Ok(json!({ "ok": true, "deletedId": id }))
        }
        "mail.filters.reorder" => {
            let aid = caller.account_id();
            let raw_ids = body
                .get("ids")
                .or_else(|| body.get("filterIds"))
                .or_else(|| body.get("order"))
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        "ids array is required to reorder filters",
                    )
                })?;
            let existing = store.extended().list_email_filters(aid)?;
            let mut by_id: BTreeMap<String, EmailFilter> =
                existing.into_iter().map(|f| (f.id.clone(), f)).collect();
            let mut seen = HashSet::new();
            let mut updated = Vec::new();
            for (idx, item) in raw_ids.iter().enumerate() {
                let fid = item.as_str().ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "filter ids must be strings")
                })?;
                if !seen.insert(fid.to_owned()) {
                    return Err(XpanelError::new(
                        ErrorCode::Validation,
                        "duplicate filter id in reorder list",
                    ));
                }
                let mut f = by_id.remove(fid).ok_or_else(|| {
                    XpanelError::new(ErrorCode::NotFound, "email filter not found")
                })?;
                f.priority = (idx as u32) + 1;
                f.updated_at = now_iso_utc();
                store.extended().save_email_filter(&f)?;
                updated.push(f);
            }
            let next_prio = (updated.len() as u32) + 1;
            for (offset, mut rem) in by_id.into_values().enumerate() {
                rem.priority = next_prio + (offset as u32);
                rem.updated_at = now_iso_utc();
                store.extended().save_email_filter(&rem)?;
                updated.push(rem);
            }
            Ok(json!({ "ok": true, "filters": updated }))
        }
        "mail.spam_settings.put" => {
            let aid = caller.account_id().unwrap_or("global").to_owned();
            let mut cur = store.extended().get_spam_settings(&aid)?;
            if let Some(v) = body.get("spamAssassinEnabled").and_then(Value::as_bool) {
                cur.spam_assassin_enabled = v;
            }
            if let Some(v) = body.get("scoreThreshold").and_then(Value::as_f64) {
                cur.score_threshold = v;
            }
            if let Some(v) = body.get("autoDelete").and_then(Value::as_bool) {
                cur.auto_delete = v;
            }
            if let Some(v) = body.get("autoDeleteScore").and_then(Value::as_f64) {
                cur.auto_delete_score = v;
            }
            if let Some(v) = body.get("spamBoxEnabled").and_then(Value::as_bool) {
                cur.spam_box_enabled = v;
            }
            cur.updated_at = now_iso_utc();
            store.extended().save_spam_settings(&cur)?;
            Ok(serde_json::to_value(cur).unwrap_or(Value::Null))
        }
        "mail.default_addresses.put"
        | "mail.autoresponders.put"
        | "mail.autoresponders.delete"
        | "mail.quarantine.release"
        | "mail.quarantine.delete"
        | "mail.quarantine.expire"
        | "mail.import_csv"
        | "account.email.compat"
        | "account.mailx.dispatch"
        | "server.mail.dispatch" => {
            let aid = caller.account_id().unwrap_or("global");
            let rel = match op {
                "mail.default_addresses.put" => format!("mail/default-addresses/{aid}.json"),
                "mail.autoresponders.put" | "mail.autoresponders.delete" => {
                    format!("mail/autoresponders/{aid}.json")
                }
                "mail.quarantine.release" | "mail.quarantine.delete" | "mail.quarantine.expire" => {
                    format!("mail/quarantine/{aid}.json")
                }
                _ => format!("mail/{}-{aid}.json", op.replace('.', "-")),
            };
            store.extended().write_json(&rel, body)?;
            Ok(json!({ "ok": true, "data": body }))
        }
        "team.create" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let mut team = store.get_account_team(aid)?;
            let current_rev = sha256_hex_bytes(
                serde_json::to_string(&team.members)
                    .unwrap_or_default()
                    .as_bytes(),
            );
            check_cas_hex(params, &current_rev, "team changed; reload before saving")?;
            if team.members.len() >= 7 {
                return Err(XpanelError::new(
                    ErrorCode::LimitExceeded,
                    "at most 7 team role holders are allowed per account",
                ));
            }
            let username =
                req_str_param(body, "username", "team username is required")?.to_ascii_lowercase();
            if team
                .members
                .iter()
                .any(|m| m.username.eq_ignore_ascii_case(&username))
            {
                return Err(XpanelError::new(
                    ErrorCode::Conflict,
                    "team member username already exists",
                ));
            }
            let roles = parse_team_roles(body.get("roles").unwrap_or(&Value::Null))?;
            let member = TeamMember {
                id: Uuid::new_v4().to_string(),
                username,
                roles,
                contact_email: opt_str_param(body, "contactEmail").unwrap_or_default(),
                notes: opt_str_param(body, "notes").unwrap_or_default(),
                expires_at: opt_str_param(body, "expiresAt"),
                expiry_reason: opt_str_param(body, "expiryReason"),
                status: TeamMemberStatus::Active,
                suspend_reason: None,
                created_at: now_iso_utc(),
                created_by: caller.username().to_owned(),
                updated_at: now_iso_utc(),
                updated_by: caller.username().to_owned(),
            };
            team.members.push(member.clone());
            let saved = store.save_account_team(aid, &team)?;
            let next_rev = sha256_hex_bytes(
                serde_json::to_string(&saved.members)
                    .unwrap_or_default()
                    .as_bytes(),
            );
            Ok(json!({ "member": member, "members": saved.members, "revision": next_rev }))
        }
        "team.update" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let id = req_str_param(params, "id", "team member id is required")?;
            let mut team = store.get_account_team(aid)?;
            let current_rev = sha256_hex_bytes(
                serde_json::to_string(&team.members)
                    .unwrap_or_default()
                    .as_bytes(),
            );
            check_cas_hex(params, &current_rev, "team changed; reload before saving")?;
            let roles_opt = if let Some(r) = body.get("roles") {
                Some(parse_team_roles(r)?)
            } else {
                None
            };
            let m = team
                .members
                .iter_mut()
                .find(|m| m.id == id)
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "team member not found"))?;
            if let Some(roles) = roles_opt {
                m.roles = roles;
            }
            if let Some(email) = opt_str_param(body, "contactEmail") {
                m.contact_email = email;
            }
            if let Some(notes) = opt_str_param(body, "notes") {
                m.notes = notes;
            }
            if body.get("expiresAt").is_some() {
                m.expires_at = opt_str_param(body, "expiresAt");
            }
            m.updated_at = now_iso_utc();
            m.updated_by = caller.username().to_owned();
            let member_out = m.clone();
            let saved = store.save_account_team(aid, &team)?;
            let next_rev = sha256_hex_bytes(
                serde_json::to_string(&saved.members)
                    .unwrap_or_default()
                    .as_bytes(),
            );
            Ok(json!({ "member": member_out, "members": saved.members, "revision": next_rev }))
        }
        "team.delete" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let id = req_str_param(params, "id", "team member id is required")?;
            let mut team = store.get_account_team(aid)?;
            let current_rev = sha256_hex_bytes(
                serde_json::to_string(&team.members)
                    .unwrap_or_default()
                    .as_bytes(),
            );
            check_cas_hex(params, &current_rev, "team changed; reload before saving")?;
            let before = team.members.len();
            team.members.retain(|m| m.id != id);
            if team.members.len() == before {
                return Err(XpanelError::new(
                    ErrorCode::NotFound,
                    "team member not found",
                ));
            }
            let saved = store.save_account_team(aid, &team)?;
            let next_rev = sha256_hex_bytes(
                serde_json::to_string(&saved.members)
                    .unwrap_or_default()
                    .as_bytes(),
            );
            Ok(
                json!({ "ok": true, "deletedId": id, "members": saved.members, "revision": next_rev }),
            )
        }
        "team.suspend" | "team.reinstate" | "team.revoke-sessions" | "team.password-link" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let id = req_str_param(params, "id", "team member id is required")?;
            let mut team = store.get_account_team(aid)?;
            let current_rev = sha256_hex_bytes(
                serde_json::to_string(&team.members)
                    .unwrap_or_default()
                    .as_bytes(),
            );
            check_cas_hex(params, &current_rev, "team changed; reload before saving")?;
            let m = team
                .members
                .iter_mut()
                .find(|m| m.id == id)
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "team member not found"))?;
            if op == "team.suspend" {
                m.status = TeamMemberStatus::Suspended;
                m.suspend_reason = opt_str_param(body, "reason");
            } else if op == "team.reinstate" {
                m.status = TeamMemberStatus::Active;
                m.suspend_reason = None;
            } else if op == "team.password-link" && m.status == TeamMemberStatus::Suspended {
                return Err(XpanelError::new(
                    ErrorCode::Conflict,
                    "suspended team member cannot receive a password link",
                ));
            }
            m.updated_at = now_iso_utc();
            m.updated_by = caller.username().to_owned();
            let member_out = m.clone();
            let saved = store.save_account_team(aid, &team)?;
            let next_rev = sha256_hex_bytes(
                serde_json::to_string(&saved.members)
                    .unwrap_or_default()
                    .as_bytes(),
            );
            let mut out =
                json!({ "member": member_out, "members": saved.members, "revision": next_rev });
            if op == "team.password-link"
                && let (Some(raw_token), Some(link_hash), Some(expires_at)) = (
                    params.get("_linkToken").and_then(Value::as_str),
                    params.get("_linkHash").and_then(Value::as_str),
                    params.get("_linkExpiresAt").and_then(Value::as_str),
                )
                && let Some(obj) = out.as_object_mut()
            {
                obj.insert(
                    "passwordLink".to_owned(),
                    json!({
                        "path": format!("/login/team-password?token={raw_token}"),
                        "expiresAt": expires_at,
                    }),
                );
                obj.insert("_linkHash".to_owned(), Value::String(link_hash.to_owned()));
                obj.insert(
                    "_linkExpiresAt".to_owned(),
                    Value::String(expires_at.to_owned()),
                );
                obj.insert("_accountId".to_owned(), Value::String(aid.to_owned()));
            }
            Ok(out)
        }
        "announcements.dismiss" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let id = req_str_param(params, "id", "announcement id is required")?;
            let rel = format!("accounts/announcement-dismissals/{aid}.json");
            let mut cur = store
                .extended()
                .read_or_default(&rel, json!({ "dismissedIds": [] }))?;
            if let Some(arr) = cur.get_mut("dismissedIds").and_then(Value::as_array_mut)
                && !arr.iter().any(|v| v.as_str() == Some(id))
            {
                arr.push(Value::String(id.to_owned()));
            }
            store.extended().write_json(&rel, &cur)?;
            Ok(cur)
        }
        "server.announcements.create"
        | "server.announcements.update"
        | "server.announcements.delete"
        | "server.announcements.email" => {
            let rel = "accounts/announcements.json";
            let mut cur = store
                .extended()
                .read_or_default(rel, json!({ "announcements": [] }))?;
            if op == "server.announcements.create" {
                let mut item = body.clone();
                if let Some(obj) = item.as_object_mut() {
                    obj.entry("id".to_owned())
                        .or_insert_with(|| Value::String(Uuid::new_v4().to_string()));
                    obj.insert("createdAt".to_owned(), Value::String(now_iso_utc()));
                }
                if let Some(arr) = cur.get_mut("announcements").and_then(Value::as_array_mut) {
                    arr.push(item);
                }
            } else if op == "server.announcements.update" {
                let id = req_str_param(params, "id", "announcement id is required")?;
                if let Some(arr) = cur.get_mut("announcements").and_then(Value::as_array_mut)
                    && let Some(item) = arr
                        .iter_mut()
                        .find(|a| a.get("id").and_then(Value::as_str) == Some(id))
                    && let (Some(dst), Some(src)) = (item.as_object_mut(), body.as_object())
                {
                    for (k, v) in src {
                        dst.insert(k.clone(), v.clone());
                    }
                }
            } else if op == "server.announcements.delete" {
                let id = req_str_param(params, "id", "announcement id is required")?;
                if let Some(arr) = cur.get_mut("announcements").and_then(Value::as_array_mut) {
                    arr.retain(|a| a.get("id").and_then(Value::as_str) != Some(id));
                }
            }
            store.extended().write_json(rel, &cur)?;
            Ok(cur)
        }
        "panel.branding.put" => {
            let cur = store.get_panel_branding()?;
            check_cas_hex(
                params,
                &cur.revision,
                "branding changed; reload before saving",
            )?;
            let fields: PanelBrandingFields =
                serde_json::from_value(body.clone()).map_err(|e| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        format!("invalid branding payload: {e}"),
                    )
                })?;
            let existing_logo = cur.branding.as_ref().and_then(|b| b.logo.clone());
            let existing_favicon = cur.branding.as_ref().and_then(|b| b.favicon.clone());
            let saved = store.save_panel_branding(&fields, existing_logo, existing_favicon)?;
            Ok(serde_json::to_value(saved).unwrap_or(Value::Null))
        }
        "panel.branding.delete" => {
            let cur = store.get_panel_branding()?;
            check_cas_hex(
                params,
                &cur.revision,
                "branding changed; reload before saving",
            )?;
            if let Some(ref b) = cur.branding {
                if let Some(ref logo) = b.logo {
                    let ext = match logo.content_type.as_str() {
                        "image/jpeg" => "jpg",
                        "image/x-icon" | "image/vnd.microsoft.icon" => "ico",
                        _ => "png",
                    };
                    let _ = store.remove_branding_asset(BrandingAssetKind::Logo, &logo.sha256, ext);
                }
                if let Some(ref fav) = b.favicon {
                    let ext = match fav.content_type.as_str() {
                        "image/jpeg" => "jpg",
                        "image/x-icon" | "image/vnd.microsoft.icon" => "ico",
                        _ => "png",
                    };
                    let _ =
                        store.remove_branding_asset(BrandingAssetKind::Favicon, &fav.sha256, ext);
                }
            }
            store.extended().remove("panel/branding.json")?;
            let view = store.get_panel_branding()?;
            Ok(serde_json::to_value(view).unwrap_or(Value::Null))
        }
        "panel.branding.asset_delete" => {
            let cur = store.get_panel_branding()?;
            check_cas_hex(
                params,
                &cur.revision,
                "branding changed; reload before saving",
            )?;
            let asset_kind = req_str_param(params, "asset", "branding asset kind is required")?;
            let existing = cur.branding.ok_or_else(|| {
                XpanelError::new(ErrorCode::Validation, format!("no {asset_kind} is saved"))
            })?;
            let (kind_enum, old_asset, next_logo, next_favicon) = match asset_kind {
                "logo" => {
                    let old = existing.logo.clone().ok_or_else(|| {
                        XpanelError::new(ErrorCode::Validation, "no logo is saved")
                    })?;
                    (BrandingAssetKind::Logo, old, None, existing.favicon.clone())
                }
                "favicon" => {
                    let old = existing.favicon.clone().ok_or_else(|| {
                        XpanelError::new(ErrorCode::Validation, "no favicon is saved")
                    })?;
                    (BrandingAssetKind::Favicon, old, existing.logo.clone(), None)
                }
                _ => {
                    return Err(XpanelError::new(
                        ErrorCode::NotFound,
                        "branding asset not found",
                    ));
                }
            };
            let fields = PanelBrandingFields {
                company_name: existing.company_name,
                product_name: existing.product_name,
                footer_text: existing.footer_text,
                hide_powered_by: existing.hide_powered_by,
                primary_color: existing.primary_color,
                accent_color: existing.accent_color,
                support_url: existing.support_url,
                support_email: existing.support_email,
                default_theme: existing.default_theme,
                default_density: existing.default_density,
            };
            let saved = store.save_panel_branding(&fields, next_logo, next_favicon)?;
            let ext = match old_asset.content_type.as_str() {
                "image/jpeg" => "jpg",
                "image/x-icon" | "image/vnd.microsoft.icon" => "ico",
                _ => "png",
            };
            let _ = store.remove_branding_asset(kind_enum, &old_asset.sha256, ext);
            Ok(serde_json::to_value(saved).unwrap_or(Value::Null))
        }
        "panel.settings.put" => {
            let cur = store.get_panel_settings()?;
            check_cas_hex(
                params,
                &cur.revision,
                "panel settings changed; reload before saving",
            )?;
            let fields: PanelSettingsFields =
                serde_json::from_value(body.clone()).map_err(|e| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        format!("invalid panel settings payload: {e}"),
                    )
                })?;
            let saved = store.save_panel_settings(&fields)?;
            Ok(serde_json::to_value(saved).unwrap_or(Value::Null))
        }
        "panel.integrations.post" => {
            store
                .extended()
                .write_json("panel/integrations.json", body)?;
            Ok(body.clone())
        }
        "panel.languages.update" => {
            let mut cur = store.extended().read_or_default(
                "panel/languages.json",
                json!({ "locales": ["en", "ar"], "offered": ["en", "ar"], "defaultLocale": "en", "copies": [] }),
            )?;
            if let Some(expected) = cur.get("revision").and_then(Value::as_str) {
                check_cas_hex(
                    params,
                    expected,
                    "language settings changed; reload before saving",
                )?;
            }
            let obj = cur.as_object_mut().ok_or_else(|| {
                XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    "invalid language policy state",
                )
            })?;
            if let Some(offered) = body.get("offered").and_then(Value::as_array) {
                let mut clean = Vec::new();
                for v in offered {
                    let tag = v
                        .as_str()
                        .map(str::trim)
                        .filter(|s| {
                            !s.is_empty()
                                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                        })
                        .ok_or_else(|| {
                            XpanelError::new(
                                ErrorCode::Validation,
                                "invalid language tag in offered",
                            )
                        })?;
                    if !clean.iter().any(|existing: &String| existing == tag) {
                        clean.push(tag.to_owned());
                    }
                }
                if clean.is_empty() {
                    return Err(XpanelError::new(
                        ErrorCode::Validation,
                        "offered must include at least one locale",
                    ));
                }
                let arr: Vec<Value> = clean.into_iter().map(Value::String).collect();
                obj.insert("offered".to_owned(), Value::Array(arr.clone()));
                obj.insert("locales".to_owned(), Value::Array(arr));
            }
            if let Some(def_loc) = opt_str_param(body, "defaultLocale") {
                let offered_list: Vec<String> = obj
                    .get("offered")
                    .or_else(|| obj.get("locales"))
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_else(|| vec!["en".to_owned(), "ar".to_owned()]);
                if !offered_list.iter().any(|l| l == &def_loc) {
                    return Err(XpanelError::new(
                        ErrorCode::Validation,
                        "defaultLocale must be one of the offered locales",
                    ));
                }
                obj.insert("defaultLocale".to_owned(), Value::String(def_loc));
            }
            obj.insert("updatedAt".to_owned(), Value::String(now_iso_utc()));
            obj.insert(
                "updatedBy".to_owned(),
                Value::String(caller.username().to_owned()),
            );
            store.extended().write_json("panel/languages.json", &cur)?;
            Ok(cur)
        }
        "panel.languages.catalog_delete" => {
            let tag = req_str_param(params, "tag", "language tag is required")?;
            if !tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "invalid language tag",
                ));
            }
            if tag == "en" {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "the source locale has no uploaded catalog",
                ));
            }
            let rel = format!("panel/languages/{tag}.json");
            if store.extended().read_value_if_exists(&rel)?.is_none() {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "this locale has no uploaded catalog",
                ));
            }
            store.extended().remove(&rel)?;
            Ok(json!({ "ok": true, "tag": tag }))
        }
        "panel.languages.copy_create" | "panel.languages.copy_delete" => {
            store.extended().write_json("panel/languages.json", body)?;
            Ok(body.clone())
        }
        "panel.notifications.put" | "panel.notifications.action" => {
            store
                .extended()
                .write_json("panel/notifications.json", body)?;
            Ok(body.clone())
        }
        "panel.whmcs.put" => {
            let current_resp = build_whmcs_response(store, None)?;
            let current_rev = current_resp
                .get("revision")
                .and_then(Value::as_str)
                .unwrap_or("");
            check_cas_hex(
                params,
                current_rev,
                "WHMCS settings changed; reload before saving",
            )?;
            let mut stored = store
                .extended()
                .read_or_default("panel/whmcs.json", json!({}))?;
            let Some(obj) = stored.as_object_mut() else {
                return Err(XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    "invalid stored WHMCS state",
                ));
            };
            let existing_settings = obj
                .get("settings")
                .cloned()
                .unwrap_or_else(default_whmcs_settings_json);
            let mut next_settings = existing_settings.as_object().cloned().unwrap_or_default();
            for key in [
                "enabled",
                "whmcsUrl",
                "allowedAddresses",
                "ssoTarget",
                "autoCreate",
                "planMap",
            ] {
                if let Some(val) = body.get(key) {
                    next_settings.insert(key.to_owned(), val.clone());
                }
            }
            obj.insert("settings".to_owned(), Value::Object(next_settings));
            obj.insert("updatedAt".to_owned(), Value::String(now_iso_utc()));
            if let Some(enabled) = obj
                .get("settings")
                .and_then(|s| s.get("enabled"))
                .and_then(Value::as_bool)
            {
                obj.insert("enabled".to_owned(), Value::Bool(enabled));
            }
            store.extended().write_json("panel/whmcs.json", &stored)?;
            build_whmcs_response(store, None)
        }
        "panel.whmcs.token" => {
            let mut stored = store
                .extended()
                .read_or_default("panel/whmcs.json", json!({}))?;
            let Some(obj) = stored.as_object_mut() else {
                return Err(XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    "invalid stored WHMCS state",
                ));
            };
            let secret = format!("xpw_{}", auth::random_token_b64url(32));
            let token_hash = session::sha256_hex(&secret);
            let hint = if secret.len() >= 10 {
                format!("{}…{}", &secret[..8], &secret[secret.len() - 4..])
            } else {
                "rotated".to_owned()
            };
            let now = now_iso_utc();
            obj.insert("tokenHash".to_owned(), Value::String(token_hash));
            obj.insert(
                "token".to_owned(),
                json!({
                    "hint": hint,
                    "createdAt": now,
                }),
            );
            obj.insert("updatedAt".to_owned(), Value::String(now));
            if !obj.contains_key("settings") {
                obj.insert("settings".to_owned(), default_whmcs_settings_json());
            }
            if !obj.contains_key("activity") {
                obj.insert("activity".to_owned(), json!([]));
            }
            store.extended().write_json("panel/whmcs.json", &stored)?;
            build_whmcs_response(store, Some(secret))
        }
        "panel_access.gate.put" | "panel_access.entrance" | "panel_access.service" => {
            let inner = body.get("policy").cloned().unwrap_or_else(|| body.clone());
            let policy: PanelGatePolicy = if op == "panel_access.gate.put" {
                serde_json::from_value(inner).map_err(|e| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        format!("invalid panel gate policy: {e}"),
                    )
                })?
            } else if op == "panel_access.entrance" {
                let mut cur = store.get_panel_gate().map(|r| r.policy).unwrap_or_default();
                if let Some(ent) = inner.get("entrance") {
                    cur.entrance = serde_json::from_value(ent.clone()).map_err(|e| {
                        XpanelError::new(
                            ErrorCode::Validation,
                            format!("invalid entrance gate policy: {e}"),
                        )
                    })?;
                } else {
                    cur.entrance = Some(serde_json::from_value(inner).map_err(|e| {
                        XpanelError::new(
                            ErrorCode::Validation,
                            format!("invalid entrance gate policy: {e}"),
                        )
                    })?);
                }
                cur
            } else {
                let mut cur = store.get_panel_gate().map(|r| r.policy).unwrap_or_default();
                let stopped = inner.get("stopped").cloned().ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "stopped listener list is required")
                })?;
                cur.stopped = serde_json::from_value(stopped).map_err(|e| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        format!("invalid stopped listeners: {e}"),
                    )
                })?;
                cur
            };
            let saved = store.save_panel_gate(&policy)?;
            Ok(serde_json::to_value(saved).unwrap_or(Value::Null))
        }
        "panel_access.put" | "panel_access.binding.put" => {
            let inner = body.get("policy").cloned().unwrap_or_else(|| body.clone());
            let policy: SecPanelAccessPolicy = serde_json::from_value(inner).map_err(|e| {
                XpanelError::new(
                    ErrorCode::Validation,
                    format!("invalid panel access policy: {e}"),
                )
            })?;
            let saved = store.save_sec_panel_access(&policy)?;
            Ok(serde_json::to_value(saved).unwrap_or(Value::Null))
        }
        "panel_access.temporary.create" => {
            let mut cur = store.get_panel_temporary_logins()?;
            let mut raw_token = [0u8; 24];
            rand::RngExt::fill(&mut rand::rng(), &mut raw_token);
            let token = URL_SAFE_NO_PAD.encode(raw_token);
            let id = Uuid::new_v4().to_string();
            let ttl_hours = body
                .get("hours")
                .and_then(Value::as_i64)
                .unwrap_or(4)
                .clamp(1, 72);
            let exp = (OffsetDateTime::now_utc() + Duration::hours(ttl_hours))
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_else(|_| now_iso_utc());
            cur.logins.push(xpanel_state::PanelTemporaryLogin {
                id: id.clone(),
                token_hash: sha256_hex_bytes(token.as_bytes()),
                note: opt_str_param(body, "note").unwrap_or_default(),
                issuer_id: caller.principal_id().to_owned(),
                issuer: caller.username().to_owned(),
                created_at: now_iso_utc(),
                expires_at: exp,
                used_at: None,
                revoked_at: None,
            });
            let saved = store.save_panel_temporary_logins(&cur)?;
            Ok(json!({ "id": id, "token": token, "temporary": saved }))
        }
        "panel_access.temporary.revoke" => {
            let id = req_str_param(body, "id", "temporary login id is required")?;
            let mut cur = store.get_panel_temporary_logins()?;
            for entry in &mut cur.logins {
                if entry.id == id && entry.revoked_at.is_none() {
                    entry.revoked_at = Some(now_iso_utc());
                }
            }
            let saved = store.save_panel_temporary_logins(&cur)?;
            Ok(json!({ "temporary": saved }))
        }
        "setup.wizard.post" | "setup.wizard.complete" => {
            let existing = store.extended().get_setup_wizard()?;
            let completed = op == "setup.wizard.complete"
                || body
                    .get("completed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            let wizard = SetupWizardState {
                hostname: opt_str_param(body, "hostname").unwrap_or_else(|| {
                    existing
                        .as_ref()
                        .map(|w| w.hostname.clone())
                        .unwrap_or_else(|| "localhost".to_owned())
                }),
                nameservers: body
                    .get("nameservers")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_else(|| {
                        existing
                            .as_ref()
                            .map(|w| w.nameservers.clone())
                            .unwrap_or_default()
                    }),
                contact_email: opt_str_param(body, "contactEmail").unwrap_or_else(|| {
                    existing
                        .as_ref()
                        .map(|w| w.contact_email.clone())
                        .unwrap_or_else(|| "admin@localhost".to_owned())
                }),
                engine: body
                    .get("engine")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or(Engine::Apache),
                primary_ipv4: opt_str_param(body, "primaryIpv4").unwrap_or_else(|| {
                    existing
                        .as_ref()
                        .map(|w| w.primary_ipv4.clone())
                        .unwrap_or_else(|| "127.0.0.1".to_owned())
                }),
                primary_ipv6: opt_str_param(body, "primaryIpv6"),
                quota_filesystem: opt_str_param(body, "quotaFilesystem")
                    .unwrap_or_else(|| "/".to_owned()),
                quota_initialized: body
                    .get("quotaInitialized")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                completed,
                current_step: body.get("currentStep").and_then(Value::as_u64).unwrap_or(1) as u8,
                completed_at: if completed {
                    Some(now_iso_utc())
                } else {
                    existing.and_then(|w| w.completed_at)
                },
                updated_at: now_iso_utc(),
            };
            store.extended().save_setup_wizard(&wizard)?;
            if completed && store.get_server_settings()?.is_some() {
                let _ = store.mark_setup_completed(&opts);
            }
            Ok(json!({ "wizard": wizard }))
        }
        "server.settings.put" | "server.tweak_settings.put" => {
            let mut srv = store
                .get_server_settings()?
                .map(|s| s.settings)
                .unwrap_or_else(default_server_settings);
            if let Some(h) = opt_str_param(body, "hostname") {
                srv.hostname = h;
            }
            if let Some(e) = opt_str_param(body, "adminEmail") {
                srv.admin_email = e;
            }
            if let Some(ns) = body
                .get("nameservers")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
            {
                srv.nameservers = ns;
            }
            if let Some(ttl) = body.get("defaultTtl").and_then(Value::as_u64) {
                srv.default_ttl = Some(ttl);
            }
            if let Some(php_ver) = opt_str_param(body, "defaultPhpVersion") {
                srv.default_php_version = Some(php_ver);
            }
            let saved = store.save_server_settings(&srv, None, &opts)?;
            Ok(json!({ "settings": saved }))
        }
        "server.hostname.set" => {
            let mut srv = store
                .get_server_settings()?
                .map(|s| s.settings)
                .unwrap_or_else(default_server_settings);
            srv.hostname = req_str_param(body, "hostname", "hostname is required")?.to_owned();
            let saved = store.save_server_settings(&srv, None, &opts)?;
            Ok(json!({ "settings": saved }))
        }
        "server.default_site.put" => {
            let mut srv = store
                .get_server_settings()?
                .map(|s| s.settings)
                .unwrap_or_else(default_server_settings);
            let policy: DefaultSitePolicy = serde_json::from_value(body.clone()).map_err(|e| {
                XpanelError::new(
                    ErrorCode::Validation,
                    format!("invalid default site policy: {e}"),
                )
            })?;
            srv.default_site = Some(policy);
            let saved = store.save_server_settings(&srv, None, &opts)?;
            Ok(json!({ "settings": saved }))
        }
        "server.ftp.settings.put" => {
            let mut srv = store
                .get_server_settings()?
                .map(|s| s.settings)
                .unwrap_or_else(default_server_settings);
            let inner = body.get("ftp").unwrap_or(body);
            let ftp: ServerFtpSettings = serde_json::from_value(inner.clone()).map_err(|e| {
                XpanelError::new(ErrorCode::Validation, format!("invalid FTP settings: {e}"))
            })?;
            srv.ftp = Some(ftp);
            let saved = store.save_server_settings(&srv, None, &opts)?;
            Ok(json!({ "settings": saved }))
        }
        "server.ssh.put" | "server.ssh.login_alarm" => {
            let mut srv = store
                .get_server_settings()?
                .map(|s| s.settings)
                .unwrap_or_else(default_server_settings);
            if op == "server.ssh.login_alarm" {
                let alarm = body
                    .get("loginAlarm")
                    .and_then(Value::as_bool)
                    .ok_or_else(|| {
                        XpanelError::new(ErrorCode::Validation, "loginAlarm boolean is required")
                    })?;
                if let Some(ref mut ssh) = srv.ssh {
                    ssh.login_alarm = alarm;
                } else {
                    return Err(XpanelError::new(
                        ErrorCode::PreconditionFailed,
                        "SSH settings are not configured",
                    ));
                }
            } else {
                let inner = body.get("ssh").unwrap_or(body);
                let ssh: ServerSshSettings =
                    serde_json::from_value(inner.clone()).map_err(|e| {
                        XpanelError::new(
                            ErrorCode::Validation,
                            format!("invalid SSH settings: {e}"),
                        )
                    })?;
                srv.ssh = Some(ssh);
            }
            let saved = store.save_server_settings(&srv, None, &opts)?;
            Ok(json!({ "settings": saved }))
        }
        "security.ssh_keys.add" | "security.ssh_keys.delete" => {
            let rel = "server/ssh-keys.json";
            let mut cur = store
                .extended()
                .read_or_default(rel, json!({ "keys": [] }))?;
            if op == "security.ssh_keys.add" {
                let mut key = body.clone();
                if let Some(obj) = key.as_object_mut() {
                    obj.entry("id".to_owned())
                        .or_insert_with(|| Value::String(Uuid::new_v4().to_string()));
                }
                if let Some(arr) = cur.get_mut("keys").and_then(Value::as_array_mut) {
                    arr.push(key);
                }
            } else {
                let id = body
                    .get("id")
                    .or_else(|| params.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if let Some(arr) = cur.get_mut("keys").and_then(Value::as_array_mut) {
                    arr.retain(|k| k.get("id").and_then(Value::as_str) != Some(id));
                }
            }
            store.extended().write_json(rel, &cur)?;
            Ok(cur)
        }
        "server.dns_cluster.put" | "server.dns_cluster.dispatch" => {
            let cfg: SecDnsClusterConfig = serde_json::from_value(body.clone()).map_err(|e| {
                XpanelError::new(
                    ErrorCode::Validation,
                    format!("invalid DNS cluster config: {e}"),
                )
            })?;
            let saved = store.save_sec_dns_cluster(&cfg)?;
            Ok(serde_json::to_value(saved).unwrap_or(Value::Null))
        }
        "server.nodes.post" | "server.nodes.dispatch" | "server.cluster.dispatch" => {
            if let Some(hostname) = body.get("hostname").and_then(Value::as_str) {
                let node = ClusterNodeRecord {
                    id: opt_str_param(body, "id").unwrap_or_else(|| Uuid::new_v4().to_string()),
                    name: opt_str_param(body, "name").unwrap_or_else(|| hostname.to_owned()),
                    hostname: hostname.to_owned(),
                    ipv4: opt_str_param(body, "ipv4").unwrap_or_else(|| "127.0.0.1".to_owned()),
                    role: opt_str_param(body, "role").unwrap_or_else(|| "worker".to_owned()),
                    status: opt_str_param(body, "status").unwrap_or_else(|| "active".to_owned()),
                    updated_at: now_iso_utc(),
                };
                store.extended().save_cluster_node(&node)?;
                return Ok(json!({ "node": node }));
            }
            Ok(json!({ "nodes": store.extended().list_cluster_nodes()? }))
        }
        "account.edge_cache.post" => {
            write_account_scoped_ext(store, "web/edge-cache", params, body)?;
            Ok(body.clone())
        }
        "account.waf.put" => {
            write_account_scoped_ext(store, "web/account-waf", params, body)?;
            Ok(body.clone())
        }
        "account.ip_blocker.post" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let mut extras = store.extended().get_web_extras(aid)?;
            if let Some(ips) = body
                .get("blockedIps")
                .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok())
            {
                extras.ip_blocker = ips;
            }
            extras.updated_at = now_iso_utc();
            store.extended().save_web_extras(&extras)?;
            Ok(json!({ "accountId": aid, "blockedIps": extras.ip_blocker }))
        }
        "account.leech_protection.post" => {
            write_account_scoped_ext(store, "web/leech-protection", params, body)?;
            Ok(body.clone())
        }
        "account.php_ini.apply" => {
            write_account_scoped_ext(store, "web/php-ini", params, body)?;
            Ok(body.clone())
        }
        "account.proxy_projects.create"
        | "account.proxy_projects.put"
        | "account.proxy_projects.delete"
        | "account.proxy_projects.rules.add"
        | "account.proxy_projects.rules.delete" => {
            let mut cur = read_account_scoped_ext(
                store,
                "web/proxy-projects",
                params,
                json!({ "projects": [] }),
            )?;
            if op == "account.proxy_projects.create" {
                let mut item = body.clone();
                if let Some(obj) = item.as_object_mut() {
                    obj.entry("id".to_owned())
                        .or_insert_with(|| Value::String(Uuid::new_v4().to_string()));
                }
                if let Some(arr) = cur.get_mut("projects").and_then(Value::as_array_mut) {
                    arr.push(item);
                }
            } else if op == "account.proxy_projects.delete" {
                let id = req_str_param(params, "id", "project id is required")?;
                if let Some(arr) = cur.get_mut("projects").and_then(Value::as_array_mut) {
                    arr.retain(|p| p.get("id").and_then(Value::as_str) != Some(id));
                }
            }
            write_account_scoped_ext(store, "web/proxy-projects", params, &cur)?;
            Ok(cur)
        }
        "account.proxy_rules.create" | "account.proxy_rules.put" | "account.proxy_rules.delete" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let target = params
                .get("target")
                .or_else(|| body.get("domainId"))
                .or_else(|| body.get("domain"))
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "domain target is required")
                })?;
            let dom = store
                .list_domains(Some(aid))?
                .into_iter()
                .find(|d| d.id == target || d.name == target)
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
            let updated = if op == "account.proxy_rules.delete" {
                store.update_domain(
                    &dom.id,
                    &DomainPatch {
                        upstream: Some(None),
                        proxy: Some(None),
                        ..Default::default()
                    },
                    &opts,
                )?
            } else {
                store.update_domain(
                    &dom.id,
                    &DomainPatch {
                        upstream: Some(opt_str_param(body, "upstream")),
                        proxy: body
                            .get("proxy")
                            .and_then(|v| serde_json::from_value(v.clone()).ok()),
                        ..Default::default()
                    },
                    &opts,
                )?
            };
            Ok(json!({ "domain": updated }))
        }
        "ftp.anonymous.put" => {
            write_account_scoped_ext(store, "ftp/anonymous", params, body)?;
            Ok(body.clone())
        }
        "logs.settings.put" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let mut acc = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            let defaults_raw = store.extended().read_or_default(
                "server/log-rotation.json",
                json!({ "archive": true, "removePreviousMonthArchive": false, "retentionDays": 30 }),
            )?;
            let defaults = AccountLogSettings {
                archive: defaults_raw
                    .get("archive")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
                remove_previous_month_archive: defaults_raw
                    .get("removePreviousMonthArchive")
                    .or_else(|| defaults_raw.get("removePrevious"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                retention_days: defaults_raw
                    .get("retentionDays")
                    .and_then(Value::as_u64)
                    .map(|n| n as u32)
                    .or(Some(30)),
            };
            let next_logs = match body.get("settings") {
                Some(Value::Null) => None,
                Some(inner) => {
                    let obj = inner.as_object().ok_or_else(|| {
                        XpanelError::new(
                            ErrorCode::Validation,
                            "settings must be an object or null",
                        )
                    })?;
                    let archive = obj.get("archive").and_then(Value::as_bool).ok_or_else(|| {
                        XpanelError::new(
                            ErrorCode::Validation,
                            "settings.archive boolean is required",
                        )
                    })?;
                    let remove_prev = obj
                        .get("removePreviousMonthArchive")
                        .or_else(|| obj.get("removePrevious"))
                        .and_then(Value::as_bool)
                        .ok_or_else(|| {
                            XpanelError::new(
                                ErrorCode::Validation,
                                "settings.removePrevious boolean is required",
                            )
                        })?;
                    let retention_days = match obj.get("retentionDays") {
                        None | Some(Value::Null) => acc
                            .logs
                            .as_ref()
                            .and_then(|l| l.retention_days)
                            .or(defaults.retention_days),
                        Some(v) => {
                            let n = v.as_u64().filter(|&n| (1..=3650).contains(&n)).ok_or_else(
                                || {
                                    XpanelError::new(
                                        ErrorCode::Validation,
                                        "retentionDays must be between 1 and 3650",
                                    )
                                },
                            )?;
                            Some(n as u32)
                        }
                    };
                    Some(AccountLogSettings {
                        archive,
                        remove_previous_month_archive: remove_prev,
                        retention_days,
                    })
                }
                None => {
                    let obj = body.as_object().ok_or_else(|| {
                        XpanelError::new(
                            ErrorCode::Validation,
                            "log settings must be a JSON object",
                        )
                    })?;
                    let archive = obj.get("archive").and_then(Value::as_bool).ok_or_else(|| {
                        XpanelError::new(ErrorCode::Validation, "archive boolean is required")
                    })?;
                    let remove_prev = obj
                        .get("removePreviousMonthArchive")
                        .or_else(|| obj.get("removePrevious"))
                        .and_then(Value::as_bool)
                        .ok_or_else(|| {
                            XpanelError::new(
                                ErrorCode::Validation,
                                "removePrevious boolean is required",
                            )
                        })?;
                    let retention_days = match obj.get("retentionDays") {
                        None | Some(Value::Null) => acc
                            .logs
                            .as_ref()
                            .and_then(|l| l.retention_days)
                            .or(defaults.retention_days),
                        Some(v) => {
                            let n = v.as_u64().filter(|&n| (1..=3650).contains(&n)).ok_or_else(
                                || {
                                    XpanelError::new(
                                        ErrorCode::Validation,
                                        "retentionDays must be between 1 and 3650",
                                    )
                                },
                            )?;
                            Some(n as u32)
                        }
                    };
                    Some(AccountLogSettings {
                        archive,
                        remove_previous_month_archive: remove_prev,
                        retention_days,
                    })
                }
            };
            acc.logs = next_logs;
            store.write_json(
                &format!("accounts/{}/account.json", acc.username),
                &acc,
                0o600,
                &opts,
            )?;
            let to_wire = |s: &AccountLogSettings| {
                json!({
                    "archive": s.archive,
                    "removePrevious": s.remove_previous_month_archive,
                    "removePreviousMonthArchive": s.remove_previous_month_archive,
                    "retentionDays": s.retention_days,
                })
            };
            let effective = acc.logs.as_ref().unwrap_or(&defaults);
            Ok(json!({
                "context": { "accountId": aid },
                "accountId": aid,
                "logs": acc.logs.as_ref().map(to_wire),
                "settings": to_wire(effective),
                "source": if acc.logs.is_some() { "account" } else { "server" },
                "serverDefaults": to_wire(&defaults),
            }))
        }
        "web_features.directory_privacy.put" => {
            write_account_scoped_ext(store, "web/directory-privacy", params, body)?;
            Ok(body.clone())
        }
        "web_features.extras.put" => {
            let aid = caller
                .account_id()
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "accountId is required"))?;
            let mut extras = store.extended().get_web_extras(aid)?;
            if let Some(di) = opt_str_param(body, "directoryIndexes") {
                extras.directory_indexes = di;
            }
            extras.updated_at = now_iso_utc();
            store.extended().save_web_extras(&extras)?;
            Ok(serde_json::to_value(extras).unwrap_or(Value::Null))
        }
        "web_stats.account.put" => {
            write_account_scoped_ext(store, "web/stats-account", params, body)?;
            Ok(body.clone())
        }
        "staging.create" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let app = InstalledAppRecord {
                id: Uuid::new_v4().to_string(),
                account_id: aid.to_owned(),
                kind: opt_str_param(body, "kind").unwrap_or_else(|| "wordpress".to_owned()),
                domain: req_str_param(body, "domain", "domain is required")?.to_owned(),
                doc_root: opt_str_param(body, "docRoot")
                    .unwrap_or_else(|| "/public_html".to_owned()),
                version: opt_str_param(body, "version").unwrap_or_else(|| "latest".to_owned()),
                auto_update: body
                    .get("autoUpdate")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
                staging_domain: opt_str_param(body, "stagingDomain"),
                last_staging_sync_at: Some(now_iso_utc()),
                installed_at: now_iso_utc(),
                updated_at: now_iso_utc(),
            };
            store.extended().save_installed_app(&app)?;
            Ok(json!({ "app": app }))
        }
        "transfers.credentials.create" | "transfers.credentials.delete" => {
            let rel = "transfers/credentials.json";
            let mut cur = store
                .extended()
                .read_or_default(rel, json!({ "credentials": [] }))?;
            if op == "transfers.credentials.create" {
                let mut item = body.clone();
                if let Some(obj) = item.as_object_mut() {
                    obj.entry("id".to_owned())
                        .or_insert_with(|| Value::String(Uuid::new_v4().to_string()));
                }
                if let Some(arr) = cur.get_mut("credentials").and_then(Value::as_array_mut) {
                    arr.push(item);
                }
            } else {
                let id = req_str_param(params, "id", "credential id is required")?;
                if let Some(arr) = cur.get_mut("credentials").and_then(Value::as_array_mut) {
                    arr.retain(|c| c.get("id").and_then(Value::as_str) != Some(id));
                }
            }
            store.extended().write_json(rel, &cur)?;
            Ok(cur)
        }
        "transfers.sessions.create" | "transfers.sessions.update" | "transfers.sessions.delete" => {
            if op == "transfers.sessions.delete" {
                let id = req_str_param(params, "id", "transfer session id is required")?;
                let existing = store.extended().get_transfer(id)?.ok_or_else(|| {
                    XpanelError::new(ErrorCode::NotFound, "transfer session not found")
                })?;
                store
                    .extended()
                    .remove(&format!("backups/transfers/{}.json", existing.id))?;
                return Ok(json!({ "ok": true, "deletedId": existing.id }));
            }
            let id = opt_str_param(params, "id").unwrap_or_else(|| Uuid::new_v4().to_string());
            let sess = TransferSession {
                id,
                source_host: req_str_param(body, "sourceHost", "sourceHost is required")?
                    .to_owned(),
                auth_method: opt_str_param(body, "authMethod")
                    .unwrap_or_else(|| "token".to_owned()),
                selected_accounts: body
                    .get("selectedAccounts")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default(),
                status: opt_str_param(body, "status").unwrap_or_else(|| "pending".to_owned()),
                progress_percent: body
                    .get("progressPercent")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u8,
                logs: Vec::new(),
                updated_at: now_iso_utc(),
            };
            store.extended().save_transfer(&sess)?;
            Ok(json!({ "session": sess }))
        }
        "server.account_templates.create"
        | "server.account_templates.update"
        | "server.account_templates.delete" => {
            let rel = "server/account-templates.json";
            let mut cur = store
                .extended()
                .read_or_default(rel, json!({ "templates": [] }))?;
            if op == "server.account_templates.create" {
                let mut item = body.clone();
                if let Some(obj) = item.as_object_mut() {
                    obj.entry("id".to_owned())
                        .or_insert_with(|| Value::String(Uuid::new_v4().to_string()));
                }
                if let Some(arr) = cur.get_mut("templates").and_then(Value::as_array_mut) {
                    arr.push(item);
                }
            } else if op == "server.account_templates.update" {
                let id = req_str_param(params, "id", "template id is required")?;
                if let Some(arr) = cur.get_mut("templates").and_then(Value::as_array_mut)
                    && let Some(item) = arr
                        .iter_mut()
                        .find(|t| t.get("id").and_then(Value::as_str) == Some(id))
                {
                    *item = body.clone();
                }
            } else {
                let id = req_str_param(params, "id", "template id is required")?;
                if let Some(arr) = cur.get_mut("templates").and_then(Value::as_array_mut) {
                    arr.retain(|t| t.get("id").and_then(Value::as_str) != Some(id));
                }
            }
            store.extended().write_json(rel, &cur)?;
            Ok(cur)
        }
        "server.hooks.create"
        | "server.hooks.update"
        | "server.hooks.delete"
        | "server.hooks.move" => {
            let rel = "server/hooks.json";
            let mut cur = store
                .extended()
                .read_or_default(rel, json!({ "hooks": [] }))?;
            if op == "server.hooks.create" {
                let mut item = body.clone();
                if let Some(obj) = item.as_object_mut() {
                    obj.entry("id".to_owned())
                        .or_insert_with(|| Value::String(Uuid::new_v4().to_string()));
                }
                if let Some(arr) = cur.get_mut("hooks").and_then(Value::as_array_mut) {
                    arr.push(item);
                }
            } else if op == "server.hooks.delete" {
                let id = req_str_param(params, "id", "hook id is required")?;
                if let Some(arr) = cur.get_mut("hooks").and_then(Value::as_array_mut) {
                    arr.retain(|h| h.get("id").and_then(Value::as_str) != Some(id));
                }
            }
            store.extended().write_json(rel, &cur)?;
            Ok(cur)
        }
        "server.plugins.install" | "server.plugins.delete" | "server.plugin_generator" => {
            let rel = "plugins/installed.json";
            let mut cur = store
                .extended()
                .read_or_default(rel, json!({ "plugins": [] }))?;
            if op == "server.plugins.install" {
                if let Some(arr) = cur.get_mut("plugins").and_then(Value::as_array_mut) {
                    arr.push(body.clone());
                }
            } else if op == "server.plugins.delete" {
                let name = req_str_param(params, "name", "plugin name is required")?;
                if let Some(arr) = cur.get_mut("plugins").and_then(Value::as_array_mut) {
                    arr.retain(|p| p.get("name").and_then(Value::as_str) != Some(name));
                }
            }
            store.extended().write_json(rel, &cur)?;
            Ok(cur)
        }
        "server.themes.install" | "server.themes.delete" | "server.themes.clone" => {
            let rel = "server/themes.json";
            let mut cur = store
                .extended()
                .read_or_default(rel, json!({ "themes": [] }))?;
            if op == "server.themes.install" {
                if let Some(arr) = cur.get_mut("themes").and_then(Value::as_array_mut) {
                    arr.push(body.clone());
                }
            } else if op == "server.themes.delete" {
                let id = req_str_param(params, "id", "theme id is required")?;
                if let Some(arr) = cur.get_mut("themes").and_then(Value::as_array_mut) {
                    arr.retain(|t| t.get("id").and_then(Value::as_str) != Some(id));
                }
            }
            store.extended().write_json(rel, &cur)?;
            Ok(cur)
        }
        "account.phpmyadmin.sign_on" | "account.phppgadmin.sign_on" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let _acc = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            let client = if op == "account.phppgadmin.sign_on" {
                "phppgadmin"
            } else {
                "phpmyadmin"
            };
            let action = opt_str_param(body, "action").unwrap_or_else(|| "open".to_owned());
            let mut raw = [0u8; 24];
            rand::RngExt::fill(&mut rand::rng(), &mut raw);
            let ticket = URL_SAFE_NO_PAD.encode(raw);
            let now = OffsetDateTime::now_utc();
            let expires_at = (now + Duration::seconds(60))
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_else(|_| now_iso_utc());
            let session_expires_at = (now + Duration::seconds(1800))
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_else(|_| now_iso_utc());
            Ok(json!({
                "client": client,
                "action": action,
                "ticket": ticket,
                "expiresAt": expires_at,
                "sessionExpiresAt": session_expires_at,
            }))
        }
        "server.file_sharing.links.create" => {
            let path = req_str_param(body, "path", "file path is required")?.trim();
            if !path.starts_with('/')
                || path.contains("..")
                || path.bytes().any(|b| b < 0x20 || b == 0x7f)
            {
                return Err(XpanelError::new(ErrorCode::Validation, "invalid file path"));
            }
            let expires_hours = body
                .get("expiresHours")
                .and_then(Value::as_i64)
                .filter(|&h| (1..=720).contains(&h))
                .ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "expiresHours must be 1 to 720")
                })?;
            let expected_rev = body
                .get("expectedRevision")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "expectedRevision is required")
                })?;
            let (account_id, username) = if let Some(home) =
                params.get("home").and_then(Value::as_str)
            {
                let norm_home = home.trim_end_matches('/');
                if norm_home.is_empty() || !path.starts_with(&format!("{norm_home}/")) {
                    return Err(XpanelError::new(
                        ErrorCode::Forbidden,
                        "shared path must stay inside the account home directory",
                    ));
                }
                let aid = req_str_param(params, "accountId", "accountId is required")?.to_owned();
                let uname = req_str_param(params, "username", "username is required")?.to_owned();
                (aid, uname)
            } else {
                let matched = store
                    .list_stored_accounts(None)?
                    .into_iter()
                    .find(|a| {
                        let h = a.home.trim_end_matches('/');
                        !h.is_empty() && path.starts_with(&format!("{h}/"))
                    })
                    .ok_or_else(|| {
                        XpanelError::new(
                            ErrorCode::Validation,
                            "shared path must belong to a hosting account home directory",
                        )
                    })?;
                (matched.id, matched.username)
            };
            let rel = "file-sharing/links.json";
            let cur = store
                .extended()
                .read_or_default(rel, json!({ "links": [] }))?;
            let cur_rev = panel_config_revision("file-share-links", &cur);
            if expected_rev != cur_rev {
                return Err(XpanelError::new(
                    ErrorCode::Conflict,
                    "file share links changed; reload before saving",
                ));
            }
            let now_dt = OffsetDateTime::now_utc();
            let now_iso = now_dt
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_else(|_| now_iso_utc());
            let mut live: Vec<Value> = cur
                .get("links")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|r| {
                    r.get("expiresAt")
                        .and_then(Value::as_str)
                        .is_some_and(|exp| exp > now_iso.as_str())
                })
                .collect();
            if live.len() >= 200 {
                return Err(XpanelError::new(
                    ErrorCode::LimitExceeded,
                    "at most 200 share links can be active",
                ));
            }
            let mut id_bytes = [0u8; 8];
            rand::RngExt::fill(&mut rand::rng(), &mut id_bytes);
            let mut id_hex = String::with_capacity(16);
            for b in id_bytes {
                id_hex.push_str(&format!("{b:02x}"));
            }
            let link_id = format!("fsl_{id_hex}");
            let mut tok_bytes = [0u8; 32];
            rand::RngExt::fill(&mut rand::rng(), &mut tok_bytes);
            let token = URL_SAFE_NO_PAD.encode(tok_bytes);
            let token_hash = sha256_hex_bytes(token.as_bytes());
            let expires_at = (now_dt + Duration::hours(expires_hours))
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_else(|_| now_iso_utc());
            let size_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            let row = json!({
                "id": link_id,
                "tokenHash": token_hash,
                "accountId": account_id,
                "username": username,
                "file": path,
                "sizeBytes": size_bytes,
                "expiresAt": expires_at,
                "createdAt": now_iso,
                "createdBy": caller.username(),
                "createdById": caller.principal_id(),
            });
            let view = json!({
                "id": row["id"],
                "username": row["username"],
                "file": row["file"],
                "sizeBytes": row["sizeBytes"],
                "expiresAt": row["expiresAt"],
                "createdAt": row["createdAt"],
                "createdBy": row["createdBy"],
                "state": "active",
            });
            live.push(row);
            let next_doc = json!({ "links": live });
            store.extended().write_json(rel, &next_doc)?;
            let next_rev = panel_config_revision("file-share-links", &next_doc);
            Ok(json!({
                "link": view,
                "path": format!("/share/{token}"),
                "revision": next_rev,
            }))
        }
        "server.file_sharing.links.revoke" => {
            let id = req_str_param(params, "id", "share link id is required")?;
            let rel = "file-sharing/links.json";
            let cur = store
                .extended()
                .read_or_default(rel, json!({ "links": [] }))?;
            let rows = cur
                .get("links")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let scope_aid = params.get("accountId").and_then(Value::as_str);
            let target = rows.iter().find(|r| {
                r.get("id").and_then(Value::as_str) == Some(id)
                    && scope_aid
                        .is_none_or(|aid| r.get("accountId").and_then(Value::as_str) == Some(aid))
            });
            if target.is_none() {
                return Err(XpanelError::new(ErrorCode::NotFound, "link not found"));
            }
            let next_rows: Vec<Value> = rows
                .into_iter()
                .filter(|r| r.get("id").and_then(Value::as_str) != Some(id))
                .collect();
            store
                .extended()
                .write_json(rel, &json!({ "links": next_rows }))?;
            Ok(json!({ "revoked": id }))
        }
        "server.ops.update_preferences.put" => {
            let rel = "server/ops-update-prefs.json";
            let existing = store.extended().read_or_default(
                rel,
                json!({
                    "tier": "stable",
                    "updates": "manual",
                    "securityPatches": true,
                    "majorDelayDays": 0
                }),
            )?;
            let cur_core = json!({
                "tier": existing.get("tier").and_then(Value::as_str).unwrap_or("stable"),
                "updates": existing.get("updates").and_then(Value::as_str).unwrap_or("manual"),
                "securityPatches": existing.get("securityPatches").and_then(Value::as_bool).unwrap_or(true),
                "majorDelayDays": existing.get("majorDelayDays").and_then(Value::as_u64).unwrap_or(0),
            });
            let cur_rev = panel_config_revision("update-preferences", &cur_core);
            if let Some(exp) = body.get("expectedRevision").and_then(Value::as_str)
                && exp != cur_rev
            {
                return Err(XpanelError::new(
                    ErrorCode::Conflict,
                    "update preferences changed; reload before saving",
                ));
            }
            let tier = body
                .get("tier")
                .and_then(Value::as_str)
                .filter(|t| matches!(*t, "long-term" | "stable" | "release" | "current" | "edge"))
                .ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "valid update tier is required")
                })?;
            let updates = body
                .get("updates")
                .and_then(Value::as_str)
                .filter(|u| matches!(*u, "automatic" | "manual"))
                .ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "updates must be automatic or manual")
                })?;
            let security_patches = body
                .get("securityPatches")
                .and_then(Value::as_bool)
                .ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "securityPatches boolean is required")
                })?;
            let major_delay_days = body
                .get("majorDelayDays")
                .and_then(Value::as_u64)
                .filter(|&d| d <= 365)
                .ok_or_else(|| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        "majorDelayDays must be between 0 and 365",
                    )
                })?;
            let core = json!({
                "tier": tier,
                "updates": updates,
                "securityPatches": security_patches,
                "majorDelayDays": major_delay_days,
            });
            store.extended().write_json(rel, &core)?;
            let revision = panel_config_revision("update-preferences", &core);
            Ok(json!({
                "revision": revision,
                "tier": tier,
                "updates": updates,
                "securityPatches": security_patches,
                "majorDelayDays": major_delay_days,
            }))
        }
        "server.sec.dispatch" => {
            let path = params.get("path").and_then(Value::as_str).unwrap_or("");
            let client_addr = params.get("clientAddr").cloned().unwrap_or(Value::Null);
            let inner = body.get("policy").cloned().unwrap_or_else(|| body.clone());
            match path {
                "waf" => {
                    let cur = build_sec_waf_response(store)?;
                    check_cas_hex(
                        params,
                        cur.get("revision").and_then(Value::as_str).unwrap_or(""),
                        "WAF policy changed; reload before saving",
                    )?;
                    let pol: SecWafPolicy = serde_json::from_value(inner).map_err(|e| {
                        XpanelError::new(ErrorCode::Validation, format!("invalid WAF policy: {e}"))
                    })?;
                    let saved = store.save_sec_waf(&pol)?;
                    let mut out = format_sec_record_view("waf", Some(saved), SecWafPolicy::default);
                    if let Some(obj) = out.as_object_mut() {
                        obj.insert(
                            "reconcile".to_owned(),
                            Value::String("requested".to_owned()),
                        );
                    }
                    Ok(out)
                }
                "waf/sites" => {
                    let pol: SecWafSites = serde_json::from_value(inner).map_err(|e| {
                        XpanelError::new(
                            ErrorCode::Validation,
                            format!("invalid WAF sites policy: {e}"),
                        )
                    })?;
                    let saved = store.save_sec_waf_sites(&pol)?;
                    Ok(format_sec_record_view(
                        "waf-sites",
                        Some(saved),
                        SecWafSites::default,
                    ))
                }
                "flood" | "flood/reset" => {
                    let cur = build_sec_flood_response(store)?;
                    if path == "flood" {
                        check_cas_hex(
                            params,
                            cur.get("revision").and_then(Value::as_str).unwrap_or(""),
                            "flood policy changed; reload before saving",
                        )?;
                    }
                    let pol: SecFloodPolicy = if path == "flood/reset" {
                        SecFloodPolicy::default()
                    } else {
                        serde_json::from_value(inner).map_err(|e| {
                            XpanelError::new(
                                ErrorCode::Validation,
                                format!("invalid flood policy: {e}"),
                            )
                        })?
                    };
                    let saved = store.save_sec_flood(&pol)?;
                    let mut out =
                        format_sec_record_view("flood", Some(saved), SecFloodPolicy::default);
                    if let Some(obj) = out.as_object_mut() {
                        obj.insert(
                            "reconcile".to_owned(),
                            Value::String("requested".to_owned()),
                        );
                    }
                    Ok(out)
                }
                "compiler" | "compiler-access" => {
                    let cur = build_sec_compiler_response(store)?;
                    check_cas_hex(
                        params,
                        cur.get("revision").and_then(Value::as_str).unwrap_or(""),
                        "compiler access policy changed; reload before saving",
                    )?;
                    let pol: SecCompilerAccessPolicy =
                        serde_json::from_value(inner).map_err(|e| {
                            XpanelError::new(
                                ErrorCode::Validation,
                                format!("invalid compiler access policy: {e}"),
                            )
                        })?;
                    store.save_sec_compiler_access(&pol)?;
                    build_sec_compiler_response(store)
                }
                "panel-access" => {
                    let cur = build_sec_panel_access_response(store, client_addr.clone())?;
                    check_cas_hex(
                        params,
                        cur.get("revision").and_then(Value::as_str).unwrap_or(""),
                        "panel access allowlist changed; reload before saving",
                    )?;
                    let pol: SecPanelAccessPolicy = serde_json::from_value(inner).map_err(|e| {
                        XpanelError::new(
                            ErrorCode::Validation,
                            format!("invalid panel access policy: {e}"),
                        )
                    })?;
                    store.save_sec_panel_access(&pol)?;
                    build_sec_panel_access_response(store, client_addr)
                }
                "sign-in" | "sign-in-policy" => {
                    let cur = store.get_sign_in_policy()?;
                    check_cas_hex(
                        params,
                        &cur.revision,
                        "sign-in policy changed; reload before saving",
                    )?;
                    let pol: SignInPolicy = serde_json::from_value(inner).map_err(|e| {
                        XpanelError::new(
                            ErrorCode::Validation,
                            format!("invalid sign-in policy: {e}"),
                        )
                    })?;
                    store.save_sign_in_policy(&pol)?;
                    build_sign_in_response(store, client_addr)
                }
                "security-questions" => {
                    let cur = build_security_questions_response(store)?;
                    check_cas_hex(
                        params,
                        cur.get("revision").and_then(Value::as_str).unwrap_or(""),
                        "security questions settings changed; reload before saving",
                    )?;
                    let verified_ip = body
                        .get("verifiedIpSignIn")
                        .or_else(|| inner.get("verifiedIpSignIn"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    store.extended().write_json(
                        "panel/security-questions.json",
                        &json!({ "verifiedIpSignIn": verified_ip, "updatedAt": now_iso_utc() }),
                    )?;
                    build_security_questions_response(store)
                }
                _ => Err(XpanelError::new(
                    ErrorCode::EngineUnavailable,
                    "security tool mutation must be forwarded to the host agent",
                )),
            }
        }
        "server.php.dispatch" => {
            let path = params.get("path").and_then(Value::as_str).unwrap_or("");
            match path {
                "settings" | "default-version" => {
                    let mut srv = store
                        .get_server_settings()?
                        .map(|s| s.settings)
                        .unwrap_or_else(default_server_settings);
                    if let Some(v) = body.get("defaultPhpVersion").and_then(Value::as_str) {
                        srv.default_php_version = Some(v.to_owned());
                    }
                    let saved = store.save_server_settings(&srv, None, &opts)?;
                    Ok(json!({ "settings": saved }))
                }
                _ => Err(XpanelError::new(
                    ErrorCode::EngineUnavailable,
                    "PHP host operation requires the host agent",
                )),
            }
        }
        "server.panel.dispatch" => {
            let path = params.get("path").and_then(Value::as_str).unwrap_or("");
            match path {
                "settings" => {
                    let cur = store.get_panel_settings()?;
                    check_cas_hex(
                        params,
                        &cur.revision,
                        "panel settings changed; reload before saving",
                    )?;
                    let fields: PanelSettingsFields = serde_json::from_value(body.clone())
                        .map_err(|e| {
                            XpanelError::new(
                                ErrorCode::Validation,
                                format!("invalid panel settings payload: {e}"),
                            )
                        })?;
                    let saved = store.save_panel_settings(&fields)?;
                    Ok(serde_json::to_value(saved).unwrap_or(Value::Null))
                }
                "branding" => {
                    let cur = store.get_panel_branding()?;
                    check_cas_hex(
                        params,
                        &cur.revision,
                        "branding changed; reload before saving",
                    )?;
                    let fields: PanelBrandingFields = serde_json::from_value(body.clone())
                        .map_err(|e| {
                            XpanelError::new(
                                ErrorCode::Validation,
                                format!("invalid branding payload: {e}"),
                            )
                        })?;
                    let existing_logo = cur.branding.as_ref().and_then(|b| b.logo.clone());
                    let existing_favicon = cur.branding.as_ref().and_then(|b| b.favicon.clone());
                    let saved =
                        store.save_panel_branding(&fields, existing_logo, existing_favicon)?;
                    Ok(serde_json::to_value(saved).unwrap_or(Value::Null))
                }
                _ => Err(XpanelError::new(
                    ErrorCode::NotFound,
                    "panel section not found",
                )),
            }
        }
        "server.databases.dispatch"
        | "server.host_tools.dispatch"
        | "server.monitoring.dispatch"
        | "server.software.dispatch" => Err(XpanelError::new(
            ErrorCode::EngineUnavailable,
            "this server operation must be forwarded to the host agent",
        )),
        "account.cloudflare.purge"
        | "account.traffic_monitor.block_ip"
        | "developer.account.post"
        | "developer.admin.post"
        | "developer.call"
        | "server.default_index.post"
        | "server.default_index.put"
        | "server.demo_mode.put"
        | "server.dns_tools.post"
        | "server.dns_ops.dispatch"
        | "server.error_reporting.put"
        | "server.error_reporting.test"
        | "server.file_sharing.put"
        | "server.file_sharing.apply"
        | "server.integrations.put"
        | "server.integrations.test"
        | "server.mail_reports.send_limits.put"
        | "server.mailx.put"
        | "server.mailx.apply"
        | "server.metrics_export.put"
        | "server.monitoring_alerts.put"
        | "server.monitoring_alerts.sub"
        | "server.nginx_proxy.domain.post"
        | "server.ops.domain_forwards.create"
        | "server.ops.domain_forwards.delete"
        | "server.ops.domain_forwards.certificate"
        | "server.ops.maintenance_schedule.put"
        | "server.ops.panel_tls.put"
        | "server.ops.resolvers.put"
        | "server.ops.role_profile.put"
        | "server.ops.service_selection.put"
        | "server.ops.system_mail.put"
        | "server.remote_service_ips.put"
        | "server.security_tools.put"
        | "server.site_software.put"
        | "server.site_software.dispatch"
        | "server.trusted_proxies.put"
        | "server.trusted_proxies.sub"
        | "server.web_stats.put"
        | "transfers.cpanel_imports.create"
        | "transfers.cpanel_imports.patch"
        | "transfers.cpanel_imports.put"
        | "transfers.cpanel_imports.ssh" => {
            let key = op.replace('.', "-");
            store
                .extended()
                .write_json(&format!("server/{key}.json"), body)?;
            Ok(json!({ "ok": true, "op": op, "data": body }))
        }
        other
            if other.starts_with("staging.")
                || other.starts_with("server.config_as_code.")
                || other.starts_with("server.notification_templates.")
                || other.starts_with("server.web_stack.")
                || other.starts_with("panel_access.binding.")
                || other.starts_with("transfers.convert_addon.") =>
        {
            let key = other.replace('.', "-");
            store
                .extended()
                .write_json(&format!("server/{key}.json"), body)?;
            Ok(json!({ "ok": true, "op": other, "data": body }))
        }
        other => Err(XpanelError::new(
            ErrorCode::NotFound,
            format!("unsupported store mutation operation: {other}"),
        )),
    }
}

fn token_state(tok: &ApiTokenRecord, now_iso: &str) -> &'static str {
    if tok.revoked_at.is_some() {
        "revoked"
    } else if tok.expires_at.as_str() <= now_iso {
        "expired"
    } else {
        "active"
    }
}

fn token_public_view(tok: &ApiTokenRecord, now_iso: &str) -> Value {
    json!({
        "id": tok.id,
        "name": tok.name,
        "scopes": tok.scopes,
        "allowedIps": tok.allowed_ips,
        "createdAt": tok.created_at,
        "expiresAt": tok.expires_at,
        "lastUsedAt": tok.last_used_at,
        "lastUsedIp": tok.last_used_ip,
        "revokedAt": tok.revoked_at,
        "state": token_state(tok, now_iso),
    })
}

fn valid_token_name(name: &str, panel: bool) -> bool {
    if panel {
        !name.is_empty()
            && name.len() <= 64
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !name.starts_with('-')
            && !name.ends_with('-')
    } else {
        !name.is_empty()
            && name.len() <= 50
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    }
}

fn dispatch_db_op(
    db: &Db,
    caller: Option<&CallerContext>,
    op: &str,
    params: &Value,
) -> xpanel_core::Result<Value> {
    let caller_pid = caller.map(|c| c.principal_id());
    let caller_sid = caller.and_then(|c| c.session_id.as_deref());
    let now_rfc3339 = OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| now_iso_utc());

    match op {
        "events.recent" => {
            let Some(c) = caller else {
                return Err(XpanelError::new(
                    ErrorCode::Unauthenticated,
                    "authentication required",
                ));
            };
            if c.is_mailbox || is_mailbox_principal_username(c.username()) {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "mailbox principals cannot access panel events",
                ));
            }
            let qmap = parse_query_map(params.get("query").and_then(Value::as_str).unwrap_or(""));
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .or_else(|| qmap.get("limit").and_then(|s| s.parse::<u64>().ok()))
                .map(|n| n.clamp(1, 500) as usize)
                .unwrap_or(100);
            let before_id = params
                .get("beforeId")
                .and_then(Value::as_i64)
                .or_else(|| qmap.get("before").and_then(|s| s.parse::<i64>().ok()));

            let query_limit = if c.is_root() { Some(limit) } else { Some(500) };
            let mut entries = list_audit(
                db,
                &AuditQuery {
                    limit: query_limit,
                    before_id,
                    ..AuditQuery::default()
                },
            )?;
            if c.is_reseller() {
                let owned_ids: HashSet<String> = params
                    .get("_ownedAccountIds")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                let owned_usernames: Vec<String> = params
                    .get("_ownedUsernames")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                entries.retain(|e| {
                    if e.target.starts_with("mailbox:") || e.action.starts_with("webmail.") {
                        return false;
                    }
                    if e.principal_id.as_deref() == Some(c.principal_id())
                        || e.actor.eq_ignore_ascii_case(c.username())
                        || e.detail.get("resellerId").and_then(Value::as_str)
                            == Some(c.principal_id())
                    {
                        return true;
                    }
                    if e.detail
                        .get("accountId")
                        .and_then(Value::as_str)
                        .is_some_and(|aid| owned_ids.contains(aid))
                        || e.detail
                            .get("entityId")
                            .and_then(Value::as_str)
                            .is_some_and(|eid| owned_ids.contains(eid))
                    {
                        return true;
                    }
                    owned_ids.iter().any(|aid| e.target.contains(aid))
                        || owned_usernames
                            .iter()
                            .any(|u| e.actor.eq_ignore_ascii_case(u) || e.target.contains(u))
                });
                entries.truncate(limit);
            } else if !c.is_root() {
                let aid = c.account_id().unwrap_or("");
                let acct_uname = params.get("_accountUsername").and_then(Value::as_str);
                entries.retain(|e| {
                    if e.principal_id.as_deref() == Some(c.principal_id())
                        || e.actor.eq_ignore_ascii_case(c.username())
                    {
                        return true;
                    }
                    if !aid.is_empty()
                        && (e.detail.get("accountId").and_then(Value::as_str) == Some(aid)
                            || e.detail.get("entityId").and_then(Value::as_str) == Some(aid)
                            || e.target.contains(aid))
                    {
                        return true;
                    }
                    acct_uname.is_some_and(|u| e.target.contains(u))
                });
                entries.truncate(limit);
            }
            let integrity = if c.is_root() {
                verify_audit_log_status(db).ok()
            } else {
                None
            };
            Ok(json!({ "entries": entries, "integrity": integrity }))
        }
        "audit.list" | "audit.list_scoped" | "panel_access.temporary.activity" => {
            if matches!(op, "audit.list" | "panel_access.temporary.activity")
                && !caller.is_some_and(|c| c.is_root())
            {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "root administrator access is required",
                ));
            }
            if op == "audit.list_scoped" {
                let Some(c) = caller else {
                    return Err(XpanelError::new(
                        ErrorCode::Unauthenticated,
                        "caller context is required",
                    ));
                };
                if c.is_mailbox || is_mailbox_principal_username(c.username()) {
                    return Err(XpanelError::new(
                        ErrorCode::Forbidden,
                        "mailbox accounts cannot view audit logs",
                    ));
                }
            }
            let qmap = parse_query_map(params.get("query").and_then(Value::as_str).unwrap_or(""));
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .or_else(|| qmap.get("limit").and_then(|s| s.parse::<u64>().ok()))
                .map(|n| n.clamp(1, 500) as usize);
            let before_id = params
                .get("beforeId")
                .and_then(Value::as_i64)
                .or_else(|| qmap.get("before").and_then(|s| s.parse::<i64>().ok()));
            let mentions = if caller.is_some_and(|c| c.is_root()) {
                opt_str_param(params, "mentions")
            } else if op == "audit.list_scoped" {
                caller.map(|c| c.username().to_owned())
            } else {
                None
            };
            let entries = list_audit(
                db,
                &AuditQuery {
                    limit,
                    before_id,
                    actor: if op == "panel_access.temporary.activity" {
                        Some("temporary:".to_owned())
                    } else {
                        qmap.get("actor").cloned()
                    },
                    target: qmap.get("target").cloned(),
                    action: qmap.get("action").cloned(),
                    mentions,
                    ..AuditQuery::default()
                },
            )?;
            let integrity = if caller.is_some_and(|c| c.is_root()) {
                verify_audit_log_status(db).ok()
            } else {
                None
            };
            Ok(json!({ "entries": entries, "integrity": integrity }))
        }
        "team.audit" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let qmap = parse_query_map(params.get("query").and_then(Value::as_str).unwrap_or(""));
            let before_id = qmap.get("before").and_then(|s| s.parse::<i64>().ok());
            let needle = qmap
                .get("q")
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            let owner_name = caller.map(|c| c.username()).unwrap_or("");
            let entries = list_audit(
                db,
                &AuditQuery {
                    limit: Some(500),
                    before_id,
                    mentions: if owner_name.is_empty() {
                        None
                    } else {
                        Some(owner_name.to_owned())
                    },
                    ..AuditQuery::default()
                },
            )?;
            let rows: Vec<Value> = entries
                .into_iter()
                .filter(|e| {
                    needle.is_empty()
                        || e.actor.to_ascii_lowercase().contains(&needle)
                        || e.action.to_ascii_lowercase().contains(&needle)
                        || e.target.to_ascii_lowercase().contains(&needle)
                })
                .take(50)
                .map(|e| {
                    let team_caller = e
                        .detail
                        .get("team")
                        .and_then(Value::as_str)
                        .unwrap_or(&e.actor);
                    let kind = if team_caller == owner_name {
                        "owner"
                    } else {
                        "team"
                    };
                    json!({
                        "id": e.id.to_string(),
                        "at": e.at,
                        "caller": team_caller,
                        "kind": kind,
                        "action": e.action,
                        "target": e.target,
                        "outcome": e.outcome,
                    })
                })
                .collect();
            Ok(json!({
                "context": { "accountId": aid },
                "rows": rows,
                "entries": rows,
            }))
        }
        "jobs.list" => {
            let qmap = parse_query_map(params.get("query").and_then(Value::as_str).unwrap_or(""));
            let aid = qmap.get("accountId").map(String::as_str);
            let status = qmap.get("status").and_then(|s| match s.as_str() {
                "queued" => Some(JobStatus::Queued),
                "running" => Some(JobStatus::Running),
                "succeeded" => Some(JobStatus::Succeeded),
                "failed" => Some(JobStatus::Failed),
                "cancelled" => Some(JobStatus::Cancelled),
                _ => None,
            });
            let limit = qmap.get("limit").and_then(|s| s.parse::<usize>().ok());
            Ok(json!({ "jobs": list_jobs(db, aid, status, limit)? }))
        }
        "jobs.get" | "accounts.operation.get" => {
            let id = req_str_param(params, "id", "job id is required")?;
            let job = get_job(db, id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "job not found"))?;
            Ok(json!({ "job": job, "operation": job }))
        }
        "generations.latest_active" => Ok(json!({ "generation": latest_active_generation(db)? })),
        "generations.previous" => Ok(json!({ "generation": previous_generation(db)? })),
        "generations.workspace" => Ok(json!({ "generations": list_generations(db, Some(25))? })),
        "metrics.host_performance" => {
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| n.clamp(1, 500) as usize);
            let page = list_metrics_history_page(db, MetricsScope::Host, None, None, limit, None)?;
            let cpu_percent: Vec<f64> = page.items.iter().map(|s| s.cpu_percent).collect();
            let memory_mb: Vec<f64> = page.items.iter().map(|s| s.memory_mb).collect();
            let from = page.items.first().map(|s| s.at.clone());
            let to = page.items.last().map(|s| s.at.clone());
            Ok(json!({
                "from": from,
                "to": to,
                "cpuPercent": cpu_percent,
                "memoryMb": memory_mb,
                "samples": page.items,
                "items": page.items,
                "nextCursor": page.next_cursor,
                "hasMore": page.has_more,
            }))
        }
        "sessions.list" | "sessions.list_for_principal" => {
            let pid = params
                .get("principalId")
                .and_then(Value::as_str)
                .or(caller_pid)
                .unwrap_or("");
            Ok(json!({ "sessions": list_sessions_for_principal(db, pid)? }))
        }
        "sessions.active_count" => {
            let pid = caller_pid.unwrap_or("");
            let count = if pid.is_empty() {
                0
            } else {
                list_sessions_for_principal(db, pid)?.len()
            };
            Ok(json!({ "count": count }))
        }
        "sessions.revoke_others" => {
            let pid = caller_pid.unwrap_or("");
            let sid = caller_sid.unwrap_or("");
            let revoked = if pid.is_empty() || sid.is_empty() {
                0
            } else {
                revoke_other_sessions_for_principal(db, pid, sid)?
            };
            Ok(json!({ "revoked": revoked }))
        }
        "api_tokens.active_count" | "owner_api_tokens.list" | "panel_api_tokens.list" => {
            let pid = params
                .get("principalId")
                .and_then(Value::as_str)
                .or(caller_pid)
                .unwrap_or("");
            let tokens = if pid.is_empty() {
                Vec::new()
            } else {
                list_api_tokens_for_principal(db, pid)?
            };
            if op == "api_tokens.active_count" {
                let active = tokens
                    .iter()
                    .filter(|t| token_state(t, &now_rfc3339) == "active")
                    .count();
                Ok(json!({ "count": active }))
            } else {
                let views: Vec<Value> = tokens
                    .iter()
                    .map(|t| token_public_view(t, &now_rfc3339))
                    .collect();
                Ok(json!({ "tokens": views, "usageRecorded": op == "owner_api_tokens.list" }))
            }
        }
        "owner_api_tokens.create" | "panel_api_tokens.create" => {
            let Some(c) = caller else {
                return Err(XpanelError::new(
                    ErrorCode::Unauthenticated,
                    "authentication required",
                ));
            };
            if c.session_id.is_none()
                || c.api_token_id.is_some()
                || c.team.is_some()
                || c.impersonator.is_some()
            {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "API token issuance requires an interactive owner session",
                ));
            }
            let is_panel = op == "panel_api_tokens.create";
            if is_panel && !c.is_root() {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "root administrator required",
                ));
            }
            let body = body_of(params);
            let name = req_str_param(body, "name", "token name is required")?;
            if !valid_token_name(name, is_panel) {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "invalid API token name format",
                ));
            }
            let scopes: Vec<String> = body
                .get("scopes")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .filter(|s: &Vec<String>| !s.is_empty())
                .ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "at least one scope is required")
                })?;
            if !is_panel
                && body.get("readOnly").and_then(Value::as_bool) == Some(true)
                && scopes.iter().any(|s| s.ends_with(":write"))
            {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "a read-only token cannot grant write scopes",
                ));
            }
            let days = body
                .get("expiresInDays")
                .and_then(Value::as_i64)
                .unwrap_or(90);
            if !(1..=365).contains(&days) {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "expiresInDays must be 1..=365",
                ));
            }
            let allowed_ips: Vec<String> = body
                .get("allowedIps")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            if allowed_ips.len() > 16 {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "at most 16 allowedIps are permitted",
                ));
            }
            let existing = list_api_tokens_for_principal(db, c.principal_id())?;
            if existing.iter().any(|t| t.name.eq_ignore_ascii_case(name)) {
                return Err(XpanelError::new(
                    ErrorCode::Conflict,
                    "this token name is already in use",
                ));
            }
            let active_count = existing
                .iter()
                .filter(|t| token_state(t, &now_rfc3339) == "active")
                .count();
            if active_count >= 50 {
                return Err(XpanelError::new(
                    ErrorCode::Conflict,
                    "at most 50 active API tokens are allowed",
                ));
            }
            let mut raw = [0u8; 32];
            rand::RngExt::fill(&mut rand::rng(), &mut raw);
            let secret = format!("xp_{}", URL_SAFE_NO_PAD.encode(raw));
            let token_hash = sha256_hex_bytes(secret.as_bytes());
            let expires_at = (OffsetDateTime::now_utc() + Duration::days(days))
                .format(&time::format_description::well_known::Rfc3339)
                .map_err(|e| XpanelError::new(ErrorCode::ServiceUnavailable, e.to_string()))?;
            let created = create_api_token(
                db,
                &NewApiToken {
                    principal_id: c.principal_id().to_owned(),
                    name: name.to_owned(),
                    token_hash,
                    scopes,
                    allowed_ips,
                    expires_at,
                },
            )?;
            Ok(json!({
                "token": token_public_view(&created, &now_rfc3339),
                "secret": secret,
            }))
        }
        "owner_api_tokens.update" => {
            let Some(c) = caller else {
                return Err(XpanelError::new(
                    ErrorCode::Unauthenticated,
                    "authentication required",
                ));
            };
            let id = req_str_param(params, "id", "token id is required")?;
            let body = body_of(params);
            let name = req_str_param(body, "name", "token name is required")?;
            if !valid_token_name(name, false) {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "invalid API token name format",
                ));
            }
            let updated = rename_api_token(db, id, c.principal_id(), name)?;
            Ok(json!({ "token": token_public_view(&updated, &now_rfc3339) }))
        }
        "owner_api_tokens.revoke" | "panel_api_tokens.revoke" => {
            let Some(c) = caller else {
                return Err(XpanelError::new(
                    ErrorCode::Unauthenticated,
                    "authentication required",
                ));
            };
            let body = body_of(params);
            if let Some(ids) = body.get("ids").and_then(Value::as_array) {
                let mut revoked = Vec::new();
                for v in ids {
                    if let Some(id) = v.as_str() {
                        revoke_api_token(db, id, Some(c.principal_id()))?;
                        revoked.push(id.to_owned());
                    }
                }
                let updated: Vec<Value> = list_api_tokens_for_principal(db, c.principal_id())?
                    .into_iter()
                    .filter(|t| revoked.contains(&t.id))
                    .map(|t| token_public_view(&t, &now_rfc3339))
                    .collect();
                return Ok(json!({ "tokens": updated }));
            }
            let id = req_str_param(params, "id", "token id is required")?;
            let before = list_api_tokens_for_principal(db, c.principal_id())?
                .into_iter()
                .find(|t| t.id == id)
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "API token not found"))?;
            if op == "panel_api_tokens.revoke" && token_state(&before, &now_rfc3339) != "active" {
                return Err(XpanelError::new(
                    ErrorCode::Conflict,
                    "API token is already revoked or expired",
                ));
            }
            revoke_api_token(db, id, Some(c.principal_id()))?;
            let after = list_api_tokens_for_principal(db, c.principal_id())?
                .into_iter()
                .find(|t| t.id == id)
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "API token not found"))?;
            Ok(json!({ "token": token_public_view(&after, &now_rfc3339) }))
        }
        "search.index" => {
            let q = params.get("q").and_then(Value::as_str).unwrap_or("");
            let kind = params
                .get("kind")
                .and_then(Value::as_str)
                .and_then(|k| match k {
                    "account" => Some(SearchEntityKind::Account),
                    "domain" => Some(SearchEntityKind::Domain),
                    "service-user" => Some(SearchEntityKind::ServiceUser),
                    "database" => Some(SearchEntityKind::Database),
                    "plan" => Some(SearchEntityKind::Plan),
                    "reseller" => Some(SearchEntityKind::Reseller),
                    _ => None,
                });
            let owner_id = caller.and_then(|c| match &c.principal {
                Principal::Reseller { id, .. } => Some(id.as_str()),
                _ => None,
            });
            let account_id = caller.and_then(|c| c.account_id());
            let hits = search_index(db, q, account_id, owner_id, kind, Some(25))?;
            Ok(json!({ "results": hits, "hits": hits }))
        }
        other => Err(XpanelError::new(
            ErrorCode::NotFound,
            format!("unsupported database operation: {other}"),
        )),
    }
}

// ---- Router, Security Headers & Multi-Listener Runner --------------------

fn apply_security_headers(resp: &mut Response) {
    let headers = resp.headers_mut();
    if !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    if !headers.contains_key(header::REFERRER_POLICY) {
        headers.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("same-origin"),
        );
    }
}

fn lifecycle_unavailable_response() -> Response {
    let mut resp = Response::builder()
        .status(StatusCode::SERVICE_UNAVAILABLE)
        .header(header::CONTENT_TYPE, "application/problem+json")
        .header(header::RETRY_AFTER, "5")
        .header(header::CACHE_CONTROL, "no-store")
        .body(axum::body::Body::from(
            r#"{"error":"Lifecycle maintenance requires attention before this request can run."}"#,
        ))
        .unwrap_or_else(|_| StatusCode::SERVICE_UNAVAILABLE.into_response());
    apply_security_headers(&mut resp);
    resp
}

async fn quarantined_request_handler(req: Request) -> Response {
    let is_health_check = req.method() == Method::GET
        && req.uri().path() == "/api/health"
        && req.uri().query().is_none_or(|q| q.is_empty());
    if is_health_check {
        let mut resp = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CACHE_CONTROL, "no-store")
            .body(axum::body::Body::from(
                r#"{"ok":true,"lifecycle":"quarantined","writable":false}"#,
            ))
            .unwrap_or_else(|_| StatusCode::OK.into_response());
        apply_security_headers(&mut resp);
        return resp;
    }
    lifecycle_unavailable_response()
}

pub fn build_quarantined_router() -> Router {
    Router::new().fallback(quarantined_request_handler)
}

async fn inject_meta_and_security_headers(
    axum::extract::State(state): axum::extract::State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let remote = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip());
    let method_str = req.method().as_str().to_owned();
    let path_str = req.uri().path().to_owned();
    let is_health_check = req.method() == Method::GET
        && path_str == "/api/health"
        && req.uri().query().is_none_or(|q| q.is_empty());

    let mut _writer_guard = None;
    if !is_health_check && state.admission.is_managed() {
        let adm_check = state.admission.clone();
        let allowed = tokio::task::spawn_blocking(move || adm_check.assert_writes_allowed())
            .await
            .map(|r| r.is_ok())
            .unwrap_or(false);
        if !allowed {
            return lifecycle_unavailable_response();
        }
        let adm_enter = state.admission.clone();
        match tokio::task::spawn_blocking(move || adm_enter.try_enter_writer()).await {
            Ok(Ok(guard)) => {
                _writer_guard = guard;
            }
            _ => {
                return lifecycle_unavailable_response();
            }
        }
    }

    let is_cli_peer = req
        .extensions()
        .get::<RequestMeta>()
        .and_then(|m| m.cli_peer.as_ref())
        .is_some();

    if !is_cli_peer
        && let Err(err) = is_trusted_proxy_source(
            req.headers(),
            state.ingress_secret(),
            state.config.trusted_local_only,
            remote,
            &state.trusted_proxies_set,
        )
    {
        let mut resp = ApiError::from_xpanel(err).into_response();
        apply_security_headers(&mut resp);
        return resp;
    }

    let is_tls = if is_cli_peer {
        true
    } else {
        state.is_verified_https_for_request(req.headers(), remote, false, false)
    };
    let client_ip = state.extract_client_ip_with_meta(req.headers(), remote);

    if let Some(existing) = req.extensions_mut().get_mut::<RequestMeta>() {
        if existing.method.is_none() {
            existing.method = Some(method_str.clone());
        }
        if existing.path.is_none() {
            existing.path = Some(path_str.clone());
        }
    } else {
        let trusted_ingress = state.is_valid_ingress_secret(req.headers());
        req.extensions_mut().insert(RequestMeta {
            remote_addr: remote,
            trusted_ingress,
            is_tls,
            cli_peer: None,
            method: Some(method_str.clone()),
            path: Some(path_str.clone()),
        });
    }

    if let Some(ep) = state.entry_point()
        && path_str != "/api/health"
        && path_str != "/api/internal/ingress-gate"
    {
        if path_str.starts_with("/api/")
            && !entry_point_allows_api_route(ep, &path_str, &method_str)
        {
            let mut resp = ApiError::unchanged(
                ErrorCode::NotFound,
                "route is unavailable on this entry point",
            )
            .into_response();
            apply_security_headers(&mut resp);
            return resp;
        }
        if state.config.require_secure_cookies && !is_tls && !is_cli_peer {
            let mut resp = ApiError::unchanged(
                ErrorCode::Forbidden,
                "verified HTTPS ingress is required for this entry point",
            )
            .into_response();
            apply_security_headers(&mut resp);
            return resp;
        }
        if !is_cli_peer
            && !crate::ingress_gate::sec_panel_access_admits(&state, client_ip.as_deref()).await
        {
            let mut resp = ApiError::unchanged(
                ErrorCode::Forbidden,
                "this address is not allowed on this entry point",
            )
            .into_response();
            apply_security_headers(&mut resp);
            return resp;
        }
    }

    let mut resp = next.run(req).await;
    apply_security_headers(&mut resp);
    let _ = HeaderName::from_static("x-xpanel-ingress-secret");
    resp
}

#[derive(Clone)]
struct EntryPointService<S> {
    inner: S,
    entry_point: EntryPoint,
}

impl<S, Req> tower::Service<Req> for EntryPointService<S>
where
    S: tower::Service<Req> + Clone + Send + 'static,
    S::Future: Send + 'static,
    Req: Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = std::pin::Pin<
        Box<
            dyn std::future::Future<Output = std::result::Result<Self::Response, Self::Error>>
                + Send,
        >,
    >;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::result::Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Req) -> Self::Future {
        let mut svc = self.inner.clone();
        std::mem::swap(&mut self.inner, &mut svc);
        let ep = self.entry_point;
        Box::pin(LISTENER_ENTRY_POINT.scope(ep, async move { svc.call(req).await }))
    }
}

#[derive(Clone)]
struct EntryPointMakeService<M> {
    inner: M,
    entry_point: EntryPoint,
}

impl<M, T> tower::Service<T> for EntryPointMakeService<M>
where
    M: tower::Service<T>,
    M::Future: Send + 'static,
    M::Response: Send + 'static,
    M::Error: Send + 'static,
{
    type Response = EntryPointService<M::Response>;
    type Error = M::Error;
    type Future = std::pin::Pin<
        Box<
            dyn std::future::Future<Output = std::result::Result<Self::Response, Self::Error>>
                + Send,
        >,
    >;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::result::Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, target: T) -> Self::Future {
        let fut = self.inner.call(target);
        let ep = self.entry_point;
        Box::pin(async move {
            let svc = fut.await?;
            Ok(EntryPointService {
                inner: svc,
                entry_point: ep,
            })
        })
    }
}

pub fn build_router(state: AppState) -> Router {
    let inner = routes::router().with_state(state.clone());
    Router::new()
        .fallback_service(inner)
        .layer(middleware::from_fn_with_state(
            state,
            inject_meta_and_security_headers,
        ))
        .layer(DefaultBodyLimit::max(MAX_API_BODY_BYTES))
}

pub async fn run(config: ApiConfig) -> xpanel_core::Result<()> {
    let admission = Arc::new(LifecycleAdmissionController::new());
    let is_systemd_api_unit = std::fs::read_to_string("/proc/self/cgroup")
        .map(|s| {
            s.lines()
                .any(|l| l.trim() == "0::/system.slice/xpanel-api.service")
        })
        .unwrap_or(false);
    let participant_handle = if admission.is_managed() && is_systemd_api_unit {
        Some(
            admission
                .start_participant("api", None)
                .map_err(|e| XpanelError::new(ErrorCode::PreconditionFailed, e.to_string()))?,
        )
    } else {
        None
    };

    let quarantined = if admission.is_managed() {
        let adm = admission.clone();
        tokio::task::spawn_blocking(move || adm.assert_writes_allowed().is_err())
            .await
            .unwrap_or(true)
    } else {
        false
    };

    if quarantined {
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let mut seen_ports = HashSet::new();
        let mut handles = Vec::new();
        for binding in &config.listeners {
            if !seen_ports.insert(binding.addr.port()) {
                return Err(XpanelError::new(
                    ErrorCode::PreconditionFailed,
                    "duplicate listener port in configuration",
                ));
            }
            let listener = tokio::net::TcpListener::bind(binding.addr)
                .await
                .map_err(|e| {
                    XpanelError::new(
                        ErrorCode::PreconditionFailed,
                        format!(
                            "failed to bind {} ({:?}): {e}",
                            binding.addr, binding.entry_point
                        ),
                    )
                })?;
            tracing::warn!(
                entry_point = ?binding.entry_point,
                addr = %binding.addr,
                "xpanel-api quarantined HTTP listener ready"
            );
            let router = build_quarantined_router();
            let mut rx = shutdown_rx.clone();
            handles.push(tokio::spawn(async move {
                let svc = router.into_make_service_with_connect_info::<SocketAddr>();
                let _ = axum::serve(listener, svc)
                    .with_graceful_shutdown(async move {
                        let _ = rx.changed().await;
                    })
                    .await;
            }));
        }

        #[cfg(unix)]
        {
            let mut sigterm =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .map_err(|e| XpanelError::new(ErrorCode::ServiceUnavailable, e.to_string()))?;
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = sigterm.recv() => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }

        let _ = shutdown_tx.send(true);
        for h in handles {
            let _ = h.await;
        }
        if let Some(participant) = participant_handle {
            let _ = participant.close();
        }
        return Ok(());
    }

    let server_secret = load_secret_from_opt_or_file(
        config.server_secret.as_deref(),
        &config.server_secret_file,
        "server secret",
    )?;
    let agent_token = load_secret_from_opt_or_file(
        config.agent_token.as_deref(),
        &config.agent_token_file,
        "agent token",
    )?;
    let ingress_secret = if config.require_ingress_secret
        || config.ingress_secret.is_some()
        || config.ingress_secret_file.exists()
    {
        Some(load_secret_from_opt_or_file(
            config.ingress_secret.as_deref(),
            &config.ingress_secret_file,
            "ingress secret",
        )?)
    } else {
        None
    };

    let db = Arc::new(Db::open_path(&config.db_path)?);
    db.migrate()?;
    xpanel_db::repos::official_references::initialize_operational_metadata(&db)?;
    db.mark_migrations_completed();
    let _ = db.with_conn(|conn| {
        let _ = conn.execute_batch("PRAGMA shrink_memory;");
        Ok(())
    });
    let store = Arc::new(StateStore::new(StateStoreConfig {
        root: config.state_root.clone(),
        state_gid: None,
    }));
    let dev_unprivileged = config.mfa_mode == MfaRuntimeMode::Disabled
        && unsafe { libc::geteuid() } != 0
        && std::env::var("XPANEL_ALLOW_DEV_OS").ok().as_deref() == Some("1");
    let agent = Arc::new(
        AgentClient::new(config.agent_socket_path.clone(), agent_token)?
            .with_strict_ownership(!dev_unprivileged),
    );
    let base_state = AppState::from_parts(
        config.clone(),
        None,
        Some(db),
        store,
        agent.clone(),
        server_secret,
        ingress_secret,
    )
    .with_admission(admission);

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    agent
        .clone()
        .spawn_event_subscriber(base_state.hub.clone(), shutdown_rx.clone());

    let shared_make_svc =
        build_router(base_state.clone()).into_make_service_with_connect_info::<SocketAddr>();
    let cli_svc = if config.enable_cli_sockets {
        use tower::ServiceExt as _;
        Some(
            match shared_make_svc
                .clone()
                .oneshot(SocketAddr::from(([127, 0, 0, 1], 0)))
                .await
            {
                Ok(svc) => svc,
                Err(infallible) => match infallible {},
            },
        )
    } else {
        None
    };
    let mut seen_ports = HashSet::new();
    let mut handles = Vec::new();
    for binding in &config.listeners {
        if !seen_ports.insert(binding.addr.port()) {
            return Err(XpanelError::new(
                ErrorCode::PreconditionFailed,
                "duplicate listener port in configuration",
            ));
        }

        if let Some(ref cli_router) = cli_svc
            && matches!(binding.entry_point, EntryPoint::Xpanel | EntryPoint::Xwhm)
        {
            let origin = binding
                .public_origin
                .clone()
                .unwrap_or_else(|| format!("http://{}", binding.addr));
            cli_socket::spawn_cli_socket_listener(
                binding.entry_point,
                config.cli_socket_dir.clone(),
                origin,
                cli_router.clone(),
                shutdown_rx.clone(),
            )
            .await?;
        }

        let listener = tokio::net::TcpListener::bind(binding.addr)
            .await
            .map_err(|e| {
                XpanelError::new(
                    ErrorCode::PreconditionFailed,
                    format!(
                        "failed to bind {} ({:?}): {e}",
                        binding.addr, binding.entry_point
                    ),
                )
            })?;
        tracing::info!(
            entry_point = ?binding.entry_point,
            addr = %binding.addr,
            "xpanel-api HTTP listener ready"
        );
        let make_svc = shared_make_svc.clone();
        let entry_point = binding.entry_point;
        let mut rx = shutdown_rx.clone();
        handles.push(tokio::spawn(async move {
            let svc = EntryPointMakeService {
                inner: make_svc,
                entry_point,
            };
            let _ = axum::serve(listener, svc)
                .with_graceful_shutdown(async move {
                    let _ = rx.changed().await;
                })
                .await;
        }));
    }
    drop(cli_svc);
    drop(shared_make_svc);

    // SAFETY: Return freed startup heap pages back to the OS promptly.
    unsafe {
        libc::malloc_trim(0);
    }
    let mut trim_rx = shutdown_rx.clone();
    handles.push(tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        loop {
            tokio::select! {
                _ = interval.tick() => {
                    // SAFETY: Periodically release idle allocator pages back to the OS.
                    unsafe {
                        libc::malloc_trim(0);
                    }
                }
                _ = trim_rx.changed() => {
                    if *trim_rx.borrow() {
                        break;
                    }
                }
            }
        }
    }));

    #[cfg(unix)]
    {
        let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .map_err(|e| XpanelError::new(ErrorCode::ServiceUnavailable, e.to_string()))?;
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }

    let _ = shutdown_tx.send(true);
    for h in handles {
        let _ = h.await;
    }
    if let Some(participant) = participant_handle {
        let _ = participant.close();
    }
    Ok(())
}

// Keep StatusCode import clean if used conditionally.
#[allow(dead_code)]
fn _status_code_check(s: StatusCode) -> u16 {
    s.as_u16()
}
