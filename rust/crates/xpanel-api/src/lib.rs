//! xPanel / xWHM / xMail HTTP, WebSocket, and CLI UNIX-socket API server.

mod account_enhancements;
mod account_git;
pub(crate) mod account_health;
mod account_mailx;
mod account_moves;
mod account_provision;
mod account_skeleton;
mod account_templates;
pub(crate) mod admin_home;
pub mod agent_client;
mod alerting;
mod announcements;
mod api_platform;
mod api_shell;
mod applications;
mod assistant;
mod audit_log;
pub mod auth;
mod billing;
pub mod cli_socket;
pub mod config;
mod config_as_code;
mod config_cluster;
pub(crate) mod cpanel_imports;
mod cpanel_settings;
pub mod csrf;
mod default_index;
mod demo_mode;
mod dns_cluster;
mod dns_mail_providers;
mod dns_tools;
mod domain_forwards;
mod domain_ops;
mod dynamic_dns;
mod edge_cache;
mod external_sign_in;
pub(crate) mod firewall_workspace;
mod ftp_anonymous;
pub mod handoff;
pub mod ingress_gate;
mod inplace_migration;
mod integrations;
pub(crate) mod ip_blocker;
mod key_change;
mod lifecycle_hooks;
mod live_transfer;
mod mail_domains;
mod mail_filters;
mod mail_import;
mod mail_marketing;
mod mail_outbound;
mod mail_policy;
mod mail_pull;
mod mail_quality;
mod mail_quarantine;
mod mail_reports;
mod mail_responders;
pub mod mail_routing;
mod mail_spam;
mod mailbox_access;
mod mailbox_security;
mod measured_usage;
mod migration_grants;
mod nginx_proxy;
mod ops_assistant;
mod passkeys;
mod portable_settings;
pub use cpanel_imports::inplace::rehearse as rehearse_inplace_imports;
pub use ops_assistant::ops_action_ids;
mod panel_branding;
mod panel_languages;
mod plugin_generator;
pub(crate) mod proxy_projects;
pub(crate) mod registered_apps;
mod reseller_limits;
mod root_password;
pub mod routes;
mod security_questions;
mod server_databases;
mod server_network;
mod server_nodes;
mod server_php;
mod server_settings;
mod server_ssh;
mod server_tuning;
pub mod session;
mod shared_bans;
pub(crate) mod site_copies;
mod site_sign_in;
mod standby;
mod startup;
pub mod temporary_sessions;
pub mod terminal_ws;
#[cfg(test)]
pub(crate) mod test_dir;
mod theme_packages;
mod token_access;
pub(crate) mod token_calls;
mod transfer_preflight;
pub(crate) mod transfer_runs;
mod transfer_sessions;
mod transfer_verify;
mod tweak_settings;
mod visitor_check;
pub(crate) mod web_stats;
pub(crate) mod workspace_views;
pub mod ws;

use std::collections::{BTreeMap, BTreeSet, HashSet};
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
    Account, AccountStatus, ApacheMpm, Engine, EntryPoint, ErrorCode, FpmMode, Limit, Locale,
    PhpHandler, PlanCaps, Principal, ResourceLimits, ShellAccess, SiteType, TeamPrincipal,
    TeamRole, XpanelError,
};
use xpanel_db::repos::{
    api_tokens::{
        ApiTokenRecord, NewApiToken, TokenSubject, create_api_token, find_active_api_token_by_hash,
        list_api_tokens_for_principal, record_api_token_use, rename_api_token, revoke_api_token,
    },
    audit::{AuditQuery, AuditWriteOptions, append_audit, list_audit, verify_audit_log_status},
    generations::{latest_active_generation, list_generations, previous_generation},
    jobs::{
        JobQuery, JobSearch, JobStatus, count_jobs, get_job, job_summary_messages, list_jobs,
        recorded_log,
    },
    mailbox_sessions::get_mailbox_session,
    principals::{
        CreatePrincipalInput, PrincipalKind, PrincipalRecord, create_reseller_principal,
        find_principal_by_account_id, find_principal_by_username, get_principal,
        revoke_account_sessions_and_tokens, set_password_hash, set_principal_disabled,
    },
    reindex::{SearchEntityKind, reindex_from_state, search_index},
    sessions::{
        SessionImpersonator, find_active_session_by_token_hash, list_sessions_for_principal,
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
use xpanel_state::paths::Preference;
use xpanel_state::update_policy::{self, UpdatePreferences};
use xpanel_state::validate::panel_config_revision;
use xpanel_state::{
    AccountLimits, AccountLogSettings, AccountPatch, BrandingAssetKind, CertificateSource,
    DatabaseGrant, DnsRecord, DnsRecordType, DnsTemplate, DnsTemplateRecord, DnsZoneState,
    DomainPatch, ExternalAuthEntryPoints, ExternalAuthFile, ExternalAuthProvider, FeatureList,
    FeatureListPatch, FpmSettings, IpOwnerKind, IpRole, Ipv6Range, MailIpConfig, MutationOptions,
    NewAccount, NewCertificate, NewDatabaseUser, NewDomain, NewDomainCustomConfig, NewFeatureList,
    NewPlan, NewReseller, NewServiceUser, PanelBrandingFields, PanelGatePolicy,
    PanelSettingsFields, PhpSettings, Plan, PlanPatch, ResellerAclList, ResellerOversell,
    ResellerPatch, SecPanelAccessPolicy, SecWafPolicy, SecWafSiteEntry, SecWafSites, ServerIpEntry,
    ServerSettings, ServiceUserPatch, ServiceUserServices, SignInPolicy, StateStore,
    StateStoreConfig, StoredCertificate, StoredServiceUser, TeamMember, TeamMemberStatus,
    WafException, WafLevel, now_iso_utc,
};

pub use agent_client::AgentClient;
use auth::{
    AuthRuntimeCache, confirm_own_password, consume_second_factor,
    handle_auth_op as dispatch_auth_op, hash_password_argon2id, preference_state_path,
    record_failed_prompt,
};
pub use config::{
    ApiConfig, ListenerBinding, MfaRuntimeMode, XMAIL_BACKEND_PORT, XPANEL_BACKEND_PORT,
    XWHM_BACKEND_PORT,
};
use config::{
    entry_point_admits_principal, entry_point_name, is_mailbox_principal_username,
    load_secret_from_opt_or_file,
};
use csrf::{
    extract_client_ip as extract_client_ip_raw, has_valid_ingress_secret, is_mutating_method,
    is_trusted_proxy_source, is_verified_https as is_verified_https_raw,
    validate_origin_and_sec_fetch_site,
};
use handoff::{is_temporary_login, verify_live_impersonation_authority};
use ingress_gate::{GateAnswer, GateRuntimeCache, handle_hook_op as dispatch_hook_op};
use routes::{ApiError, AuditScope, CallerContext, ImpersonatorInfo, MailboxContext, WsKind};
use session::{
    AuthCheckOptions, CookieIpMode, RequestMeta, SESSION_ABSOLUTE_TIMEOUT_MS,
    SESSION_IDLE_TIMEOUT_MS, SessionLimits, build_mailbox_context,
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
use xpanel_core::authz::{entry_point_allows_api_route, policy_for_request};

tokio::task_local! {
    pub static LISTENER_ENTRY_POINT: EntryPoint;
}

pub(crate) const MAX_API_BODY_BYTES: usize = 8 * 1024 * 1024;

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
    site_sign_ins: Arc<site_sign_in::SiteSignIns>,
    ops_lock: Arc<tokio::sync::Mutex<()>>,
    pub terminal_registry: Arc<TerminalRegistry>,
    pub auth_cache: Arc<AuthRuntimeCache>,
    pub gate_cache: Arc<GateRuntimeCache>,
    pub catalog: Arc<CatalogRegistry>,
    server_secret_val: Arc<String>,
    ingress_secret_val: Arc<Option<String>>,
    origins: Arc<OriginRegistry>,
    trusted_proxies_set: Arc<HashSet<String>>,
}

fn login_not_saved() -> ApiError {
    let mut err = ApiError::unchanged(
        ErrorCode::ServiceUnavailable,
        "the reseller was saved but its login was not; delete the reseller and add it again",
    );
    err.detail
        .insert("stateChanged".to_owned(), Value::Bool(true));
    err
}

/// Frees a login name for a new account or reseller: a deleted one leaves its disabled login
/// behind, and that goes. A login in use keeps its name.
fn release_login_name(db: &Db, store: &StateStore, name: &str) -> xpanel_core::Result<()> {
    let Some(login) = find_principal_by_username(db, name)? else {
        return Ok(());
    };
    let in_use = match login.kind {
        PrincipalKind::Root => true,
        PrincipalKind::Reseller => store.get_reseller(&login.id)?.is_some(),
        PrincipalKind::User => match login.account_id.as_deref() {
            Some(id) => store.get_account_by_id(id)?.is_some(),
            None => false,
        },
    };
    if in_use {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "the sign-in name is already taken",
        ));
    }
    xpanel_db::repos::principals::delete_principal(db, &login.id)
}

/// Closes a reseller's xWHM sessions and, when it has its own login, that login. The login of an
/// account with reseller access stays: it opens xPanel, and the reseller record alone decides
/// whether it opens xWHM.
fn suspend_reseller_login(
    db: &Db,
    login: &PrincipalRecord,
    suspend: bool,
) -> xpanel_core::Result<()> {
    if login.kind == PrincipalKind::Reseller {
        set_principal_disabled(db, &login.id, suspend)?;
    }
    if suspend {
        revoke_all_sessions_for_principal(db, &login.id)?;
    }
    Ok(())
}

/// The agent client that speaks for the callers of one listener.
fn speaking_for(agent: &AgentClient, entry_point: Option<EntryPoint>) -> Arc<AgentClient> {
    Arc::new(match entry_point {
        Some(ep) => agent.clone().for_entry_point(ep),
        None => agent.clone(),
    })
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
            agent: speaking_for(&agent, entry_point),
            hub: Arc::new(LiveEventHub::new(ws::WS_MAX_HISTORY_LEN)),
            admission: Arc::new(LifecycleAdmissionController::new()),
            terminal_tickets: Arc::new(TerminalTickets::default()),
            site_sign_ins: Arc::default(),
            ops_lock: Arc::default(),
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
            agent: speaking_for(&self.agent, Some(entry_point)),
            hub: self.hub.clone(),
            admission: self.admission.clone(),
            terminal_tickets: self.terminal_tickets.clone(),
            site_sign_ins: self.site_sign_ins.clone(),
            ops_lock: self.ops_lock.clone(),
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

    /// The addresses an identity provider sends people back to, for its registration form.
    fn external_redirects(&self) -> Value {
        let address = |ep| {
            self.origins
                .get(Some(ep))
                .public_origin
                .as_deref()
                .map(|origin| format!("{origin}/api/auth/oidc/callback"))
        };
        json!({ "xpanel": address(EntryPoint::Xpanel), "xwhm": address(EntryPoint::Xwhm) })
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

    /// The address browsers open a panel at, when the server has one.
    pub fn panel_origin(&self, ep: EntryPoint) -> Option<&str> {
        self.config
            .listeners
            .iter()
            .find(|l| l.entry_point == ep)
            .and_then(|l| l.public_origin.as_deref())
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
            .server_settings()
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

    /// Maintenance mode and its message. Settings that cannot be read keep the panels open.
    pub(crate) fn maintenance(&self) -> (bool, Option<String>) {
        match self
            .store
            .get_panel_settings()
            .map(|v| (v.state, v.settings))
        {
            Ok((state, Some(saved))) if state == "configured" => (
                saved.offline_mode,
                Some(saved.offline_message).filter(|m| !m.is_empty()),
            ),
            _ => (self.config.offline_mode, None),
        }
    }

    /// Refuses a browser's request from another site.
    pub(crate) fn assert_own_origin(
        &self,
        headers: &HeaderMap,
        uri: &Uri,
        is_tls: bool,
    ) -> std::result::Result<(), ApiError> {
        if !self.config.require_origin_header {
            return Ok(());
        }
        let secure = self.use_secure_cookies(headers, is_tls, false);
        let allowed = self.allowed_origins_slice();
        validate_origin_and_sec_fetch_site(headers, uri, allowed, true, true, secure).map_err(
            |_| ApiError::unchanged(ErrorCode::Forbidden, "request origin is not permitted"),
        )
    }

    /// Resolves the caller, then refuses everyone but root in maintenance mode and a change by a
    /// user of a demo-mode account.
    pub async fn authenticate_headers(
        &self,
        headers: &HeaderMap,
        method: &Method,
        uri: &Uri,
        meta: &RequestMeta,
        opts: AuthCheckOptions,
    ) -> std::result::Result<CallerContext, ApiError> {
        let mut caller = self
            .resolve_caller(headers, method, uri, meta, opts)
            .await?;
        caller.ip = self.extract_client_ip_with_meta(headers, meta.remote_addr);
        // Everyone keeps "who am I" and sign-out, so the page can say why it is closed.
        if !caller.is_root()
            && !matches!(uri.path(), "/api/auth/me" | "/api/auth/logout")
            && self.maintenance().0
        {
            return Err(ApiError::with_detail(
                ErrorCode::ServiceUnavailable,
                "the panel is offline for maintenance",
                [
                    ("reason".to_owned(), json!("panel_offline")),
                    ("stateChanged".to_owned(), json!(false)),
                ]
                .into(),
            ));
        }
        if let Some(reads) = demo_mode::request_reads(method, uri.path()) {
            self.assert_demo_mode_admits(&caller, uri.path(), reads)?;
        }
        // A token's privileges were checked with its scopes. The sign-in routes and the listener's
        // gate ask only who the caller is; they are the ones that allow an unverified second factor.
        if caller.is_reseller()
            && caller.api_token_id.is_none()
            && !opts.allow_unverified_mfa
            && let Ok(policy) = policy_for_request(uri.path(), method.as_str())
            && policy.acl.is_some()
        {
            self.assert_reseller_privilege(&caller.principal, policy.acl)
                .await?;
        }
        Ok(caller)
    }

    /// Demo mode refusal for one request; the files route calls it with the read of its operation.
    pub(crate) fn assert_demo_mode_admits(
        &self,
        caller: &CallerContext,
        path: &str,
        reads: bool,
    ) -> std::result::Result<(), ApiError> {
        demo_mode::admits(&self.store, caller, path, reads).map_err(ApiError::from_xpanel)
    }

    /// The active API token of an `Authorization` header and the principal it acts for. It checks who
    /// calls and from where; what the token may do is checked for each call.
    pub(crate) async fn token_holder(
        &self,
        authorization: &str,
        client_ip: Option<&str>,
    ) -> std::result::Result<(ApiTokenRecord, PrincipalRecord), ApiError> {
        let raw_tok = authorization
            .strip_prefix("Bearer ")
            .or_else(|| authorization.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ApiError::unchanged(ErrorCode::Unauthenticated, "invalid authorization header")
            })?;
        let db = self.require_db()?;
        let tok_hash = session::sha256_hex(raw_tok);
        let db_c = db.clone();
        let tok = tokio::task::spawn_blocking(move || {
            find_active_api_token_by_hash(&db_c, &tok_hash, None)
        })
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "token lookup failed"))?
        .map_err(ApiError::from_xpanel)?
        .ok_or_else(|| {
            ApiError::unchanged(ErrorCode::Unauthenticated, "invalid or expired API token")
        })?;
        if !is_client_ip_allowed(&tok.allowed_ips, client_ip) {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "API token is not allowed from this client address",
            ));
        }
        let pid = tok.principal_id.clone();
        let rec = tokio::task::spawn_blocking(move || get_principal(&db, &pid))
            .await
            .map_err(|_| {
                ApiError::unchanged(ErrorCode::ServiceUnavailable, "principal read failed")
            })?
            .map_err(ApiError::from_xpanel)?
            .filter(|p| !p.disabled)
            .ok_or_else(|| {
                ApiError::unchanged(ErrorCode::Unauthenticated, "principal unavailable")
            })?;
        let rec = self.admitted(rec).await?.ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::Forbidden,
                "principal not permitted on this entry point",
            )
        })?;
        Ok((tok, rec))
    }

    async fn resolve_caller(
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
        if is_mutating_method(method) && headers.contains_key(header::COOKIE) {
            self.assert_own_origin(headers, uri, meta.is_tls)?;
        }

        let db = self.require_db()?;
        let client_ip = self.extract_client_ip_with_meta(headers, meta.remote_addr);

        // 2. Bearer API token authentication, isolated from session credentials.
        if let Some(auth_hdr) = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
        {
            let is_basic = auth_hdr.to_ascii_lowercase().starts_with("basic ");
            if !is_basic {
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
                let (tok, rec) = self.token_holder(auth_hdr, client_ip.as_deref()).await?;
                let mut caller = CallerContext {
                    principal: principal_from_parts(
                        rec.kind.as_str(),
                        &rec.id,
                        &rec.username,
                        rec.account_id.as_deref(),
                    )?,
                    team: None,
                    session_id: None,
                    api_token_id: Some(tok.id.clone()),
                    token_accounts: tok.accounts.clone(),
                    token_domains: tok.domains.iter().map(|d| d.id.clone()).collect(),
                    mailbox_user_id: None,
                    scopes: tok.scopes.clone(),
                    mfa_verified: true,
                    force_password_change: rec.force_password_change,
                    totp_enabled: rec.totp_enabled,
                    is_mailbox: false,
                    mailbox: None,
                    impersonator: None,
                    cli_peer: false,
                    ip: None,
                };
                token_calls::admit(&tok.id)?;
                self.authorize_token_subject(&mut caller, &tok, path, method.as_str())
                    .await?;
                let db_c3 = db.clone();
                let tid = tok.id.clone();
                let ip_c = client_ip.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    record_api_token_use(&db_c3, &tid, ip_c.as_deref())
                })
                .await;
                // Record authentication separately from the outcome of the requested operation. A
                // monitor reads the metrics each minute: the first read from an address is
                // recorded here, and the last one on the key itself.
                if path != integrations::METRICS_PATH
                    || tok.last_used_at.is_none()
                    || tok.last_used_ip != client_ip
                {
                    self.emit_audit(
                        NewAuditEntry {
                            actor: caller.token_username().to_owned(),
                            action: "api.token_call".to_owned(),
                            target: format!("{method} {path}"),
                            // Only the grant UUID belongs in the audit. Names are free text.
                            detail: BTreeMap::from([("grantId".to_owned(), json!(tok.id))]),
                            outcome: xpanel_core::AuditOutcome::Ok,
                            principal_id: Some(rec.id.clone()),
                            ip: client_ip.clone(),
                        },
                        None,
                    )
                    .await?;
                }

                return Ok(caller);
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
            let rec = self.admitted(rec).await?.ok_or_else(|| {
                ApiError::unchanged(
                    ErrorCode::Forbidden,
                    "principal not permitted on this entry point",
                )
            })?;

            let impersonator = if let Some(ref imp_pid) = sess.impersonator_principal_id {
                let imp_login = sess.impersonator_login.clone().unwrap_or_default();
                let issuer = SessionImpersonator {
                    principal_id: imp_pid.clone(),
                    login: imp_login.clone(),
                    team_member_id: sess.impersonator_team_member_id.clone(),
                };
                if !verify_live_impersonation_authority(self, &db, &issuer, &rec).await {
                    let db_r = db.clone();
                    let sid_r = sess.id.clone();
                    let _ =
                        tokio::task::spawn_blocking(move || revoke_session(&db_r, &sid_r)).await;
                    return Err(ApiError::unchanged(
                        ErrorCode::Unauthenticated,
                        "impersonation authority revoked",
                    ));
                }
                if is_temporary_login(Some(&imp_login)) && !temporary_sessions::may(method, path) {
                    return Err(ApiError::unchanged(
                        ErrorCode::Forbidden,
                        "a temporary session cannot perform this operation",
                    ));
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
            let mailbox_user_id = mbx_rec.as_ref().map(|m| m.service_user_id.clone());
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
                token_accounts: Vec::new(),
                token_domains: Vec::new(),
                mailbox_user_id,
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
                ip: None,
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
                return Err(ApiError::with_detail(
                    ErrorCode::Forbidden,
                    "impersonated sessions cannot perform this account security action",
                    BTreeMap::from([
                        ("stateChanged".to_owned(), Value::Bool(false)),
                        ("reason".to_owned(), json!("impersonated_session")),
                    ]),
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
            .find(|m| m.id == mid && token_access::member_admitted(m))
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
            xpanel_core::authz::assert_team_request_allowed(&team, path, method.as_str())
                .map_err(ApiError::from_xpanel)?;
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
            token_accounts: Vec::new(),
            token_domains: Vec::new(),
            mailbox_user_id: None,
            scopes: vec!["*".to_owned()],
            mfa_verified: true,
            force_password_change: false,
            totp_enabled: false,
            is_mailbox: false,
            mailbox: None,
            impersonator: None,
            cli_peer: false,
            ip: None,
        })
    }

    /// The sign-in `rec` as this listener knows it; `None` when it may not use the listener. An
    /// account with reseller access keeps its one login: on xWHM it is the reseller whose record
    /// carries the login's id, on xPanel the account.
    pub(crate) async fn admitted(
        &self,
        mut rec: PrincipalRecord,
    ) -> std::result::Result<Option<PrincipalRecord>, ApiError> {
        let Some(ep) = self.entry_point() else {
            return Ok(Some(rec));
        };
        if ep == EntryPoint::Xwhm && self.resells(&rec).await? {
            rec.kind = PrincipalKind::Reseller;
        }
        Ok(entry_point_admits_principal(ep, rec.kind.as_str(), &rec.username).then_some(rec))
    }

    /// Whether the login of a hosting account has reseller access now.
    pub(crate) async fn resells(
        &self,
        rec: &PrincipalRecord,
    ) -> std::result::Result<bool, ApiError> {
        let Some(account_id) = rec.account_id.clone().filter(|_| {
            rec.kind == PrincipalKind::User && !is_mailbox_principal_username(&rec.username)
        }) else {
            return Ok(false);
        };
        let (store, login_id) = (self.store.clone(), rec.id.clone());
        tokio::task::spawn_blocking(move || store.reseller_of_login(&login_id, &account_id))
            .await
            .map_err(|_| {
                ApiError::unchanged(ErrorCode::ServiceUnavailable, "reseller lookup failed")
            })?
            .map(|reseller| reseller.is_some())
            .map_err(ApiError::from_xpanel)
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
                    token_accounts: Vec::new(),
                    token_domains: Vec::new(),
                    mailbox_user_id: None,
                    scopes: vec!["*".to_owned()],
                    mfa_verified: true,
                    force_password_change: false,
                    totp_enabled: user_rec.totp_enabled,
                    is_mailbox: false,
                    mailbox: None,
                    impersonator: None,
                    cli_peer: true,
                    ip: None,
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
                    let named = tokio::task::spawn_blocking(move || {
                        find_principal_by_username(&db_r, &rname)
                    })
                    .await
                    .map_err(|_| {
                        ApiError::unchanged(ErrorCode::ServiceUnavailable, "principal read failed")
                    })?
                    .map_err(ApiError::from_xpanel)?;
                    let named = match named {
                        Some(p) if !p.disabled => self.admitted(p).await?,
                        _ => None,
                    };
                    named
                        .filter(|p| p.kind == PrincipalKind::Reseller)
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
            token_accounts: Vec::new(),
            token_domains: Vec::new(),
            mailbox_user_id: None,
            scopes: vec!["*".to_owned()],
            mfa_verified: true,
            force_password_change: false,
            totp_enabled: rec.totp_enabled,
            is_mailbox: false,
            mailbox: None,
            impersonator,
            cli_peer: true,
            ip: None,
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
            let Some(member) = tf
                .members
                .into_iter()
                .find(|m| token_access::member_admitted(m) && m.username.eq_ignore_ascii_case(&mu))
            else {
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

    /// An account-limited token reaches only `/api/accounts/{account}/...` of its accounts.
    async fn assert_token_account_path(
        &self,
        accounts: &[String],
        path: &str,
    ) -> std::result::Result<(), ApiError> {
        let refused = || {
            ApiError::unchanged(
                ErrorCode::Forbidden,
                "this API token is limited to named accounts",
            )
        };
        let segment = path
            .strip_prefix("/api/accounts/")
            .and_then(|rest| rest.split('/').next())
            .filter(|s| !s.is_empty())
            .ok_or_else(refused)?;
        if accounts.iter().any(|id| id == segment) {
            return Ok(());
        }
        let store = self.store.clone();
        let name = segment.to_owned();
        let found = tokio::task::spawn_blocking(move || store.get_account(&name))
            .await
            .map_err(|_| {
                ApiError::unchanged(ErrorCode::ServiceUnavailable, "account lookup failed")
            })?
            .map_err(ApiError::from_xpanel)?;
        match found {
            Some(account) if accounts.contains(&account.id) => Ok(()),
            _ => Err(refused()),
        }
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
        if stored.trash.is_some() {
            return Err(ApiError::unchanged(
                ErrorCode::NotFound,
                "account not found",
            ));
        }
        let acct = Account::from(&stored);
        if !caller.token_accounts.is_empty() && !caller.token_accounts.contains(&acct.id) {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "this API token is limited to other accounts",
            ));
        }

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

    async fn disabled_plan_features(
        &self,
        plan_id: &str,
    ) -> std::result::Result<Vec<String>, ApiError> {
        let store = self.store.clone();
        let plan_id = plan_id.to_owned();
        tokio::task::spawn_blocking(move || disabled_plan_features(&store, &plan_id))
            .await
            .map_err(|_| {
                ApiError::unchanged(ErrorCode::ServiceUnavailable, "feature check failed")
            })?
            .map_err(ApiError::from_xpanel)
    }

    async fn account_policy(&self, aid: &str) -> std::result::Result<Vec<String>, ApiError> {
        let account = self.read_account_by_id(aid).await?.ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::Forbidden,
                "account feature policy is unavailable",
            )
        })?;
        self.disabled_plan_features(&account.plan_id).await
    }

    pub async fn assert_account_features(
        &self,
        caller: &CallerContext,
        account: &Account,
        tool_ids: &[&str],
    ) -> std::result::Result<(), ApiError> {
        // A plan switches off by name: one that names nothing would always pass.
        debug_assert!(
            tool_ids.iter().all(|id| {
                xpanel_core::catalog::is_account_feature(id)
                    || xpanel_core::Catalog::embedded().tool_by_id(id).is_some()
            }),
            "{tool_ids:?}"
        );
        if tool_ids.is_empty() || caller.is_root() {
            return Ok(());
        }
        let disabled = self.disabled_plan_features(&account.plan_id).await?;
        for id in tool_ids {
            if disabled.iter().any(|d| d == id) {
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
        if caller.account_id() != Some(&su.account_id)
            || caller.mailbox_user_id.as_deref() != Some(&su.id)
        {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "mailbox binding is unavailable",
            ));
        }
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
            if path == "passkeys" {
                let db = self.require_db()?;
                return tokio::task::spawn_blocking(move || passkeys::everybody(&db))
                    .await
                    .map_err(|_| {
                        ApiError::unchanged(ErrorCode::ServiceUnavailable, "passkey lookup failed")
                    })?
                    .map_err(ApiError::from_xpanel);
            }
            if path == "external-auth" {
                let store = self.store.clone();
                let db = self.db.clone();
                let redirects = self.external_redirects();
                return tokio::task::spawn_blocking(move || {
                    let auth = store.get_external_auth()?;
                    external_sign_in::settings_view(&auth, db.as_deref(), redirects)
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
                let expired =
                    !token_access::unexpired(obj.get("expiresAt").and_then(Value::as_str));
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

        if let Some(aid) = caller.account_id() {
            let disabled = self.account_policy(aid).await?;
            items.retain(|tool| {
                tool["featureKey"]
                    .as_str()
                    .is_none_or(|key| !disabled.iter().any(|d| d == key))
            });
        } else if caller.is_reseller() {
            items.retain(|t| !t.get("rootOnly").and_then(Value::as_bool).unwrap_or(false));
        }

        Ok(json!({ "tools": items }))
    }

    /// Installs pasted or stored certificate material on a domain of `account`. The agent checks
    /// the material and writes it under a new certificate id; the record and the domain binding
    /// are then saved and applied, so a failed apply is reported as an error.
    pub async fn install_domain_certificate(
        &self,
        caller: &CallerContext,
        account: &Account,
        mut body: Map<String, Value>,
    ) -> std::result::Result<Value, ApiError> {
        let expected = body
            .remove("expectedRevision")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| {
                ApiError::unchanged(
                    ErrorCode::Validation,
                    "expectedRevision must be the revision the page read",
                )
            })?;
        let current = self
            .store
            .authority()
            .map_err(ApiError::from_xpanel)?
            .revision;
        if current != expected {
            return Err(ApiError::unchanged(
                ErrorCode::Conflict,
                "the configuration changed; reload before installing",
            ));
        }
        let domain = body.get("domain").cloned().unwrap_or(Value::Null);
        let prepared = self
            .forward_agent_json(
                Some(caller),
                Method::POST,
                &format!("/accounts/{}/certificates/install", account.username),
                Some(Value::Object(body)),
            )
            .await?;
        self.store_mutate(
            caller,
            "certificates.install",
            json!({
                "accountId": account.id,
                "domain": domain,
                "certificate": prepared.get("certificate"),
                "expectedRevision": expected,
            }),
        )
        .await
    }

    /// Saves one desired-state mutation (and applies it to the host when it has a host effect),
    /// then tells the live event hub which accounts it changed.
    pub async fn store_mutate(
        &self,
        caller: &CallerContext,
        op: &str,
        params: Value,
    ) -> std::result::Result<Value, ApiError> {
        let mut account_ids: Vec<String> =
            [params.get("accountId"), body_of(&params).get("accountId")]
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
        reseller_limits::assert_real_use(self, caller, op, &params).await?;
        // Hooks that come before an account change may stop it; nothing is saved then.
        let hooks = lifecycle_hooks::AccountChange::before(self, caller, op, &params).await?;
        match self.save_store_mutation(caller, op, params).await {
            Ok(mut res) => {
                let mut applied = Value::Null;
                if let Some(obj) = res.as_object_mut() {
                    applied = obj.remove("_applied").unwrap_or_default();
                    if let Some(Value::String(aid)) = obj.remove("_accountId") {
                        account_ids.push(aid);
                    }
                    if let Some(Value::Array(ids)) = obj.remove("_changedAccountIds") {
                        account_ids.extend(ids.iter().filter_map(Value::as_str).map(str::to_owned));
                    }
                    if let Some(aid) = obj
                        .get("account")
                        .and_then(|a| a.get("id"))
                        .and_then(Value::as_str)
                    {
                        account_ids.push(aid.to_owned());
                    }
                }
                // A change of a plan is about every account on it.
                let plan = op.starts_with("plans.").then(|| res["plan"]["id"].clone());
                let warnings = self.host_warnings(op, applied, &account_ids, plan).await;
                if !warnings.is_empty() {
                    res["hostWarnings"] = json!(warnings);
                }
                let stopped: Vec<&str> = match op {
                    "accounts.suspend" | "accounts.trash" => {
                        res["account"]["username"].as_str().into_iter().collect()
                    }
                    "resellers.suspend" => {
                        let changed = res["changed"].as_array().into_iter().flatten();
                        changed.filter_map(Value::as_str).collect()
                    }
                    _ => Vec::new(),
                };
                let ends = futures::stream::iter(stopped);
                futures::StreamExt::for_each_concurrent(
                    ends,
                    ACCOUNTS_ENDED_AT_ONCE,
                    |username| async move {
                        if let Err(e) = live_transfer::end_account_processes(self, username).await {
                            tracing::warn!(
                                op,
                                username,
                                error = e.message,
                                "what runs as the account was not ended"
                            );
                        }
                    },
                )
                .await;
                self.publish_state_change(caller, op, &account_ids);
                if let Some(hooks) = hooks {
                    hooks.after(self, caller, &account_ids);
                }
                Ok(res)
            }
            Err(err) => {
                // A change saved on disk whose host apply failed is still a change.
                if err.detail.get("stateChanged") == Some(&Value::Bool(true)) {
                    self.publish_state_change(caller, op, &account_ids);
                }
                Err(err)
            }
        }
    }

    /// What the host left out of a change that was applied, for the accounts the change is about:
    /// the failures of other accounts are not theirs to read.
    async fn host_warnings(
        &self,
        op: &str,
        applied: Value,
        account_ids: &[String],
        plan: Option<Value>,
    ) -> Vec<Value> {
        let reported = |key: &str| applied[key].as_array().is_some_and(|l| !l.is_empty());
        if !reported("accountUnitFailures") && !(sets_disk_limit(op) && reported("diskLimitGaps")) {
            return Vec::new();
        }
        let (store, ids) = (self.store.clone(), account_ids.to_vec());
        let usernames = tokio::task::spawn_blocking(move || {
            let accounts = store.list_stored_accounts(None).unwrap_or_default();
            accounts
                .into_iter()
                .filter(|a| ids.contains(&a.id) || plan.as_ref().is_some_and(|p| *p == a.plan_id))
                .map(|a| a.username)
                .collect::<BTreeSet<_>>()
        })
        .await
        .unwrap_or_default();
        host_warnings_for(op, &applied, &usernames)
    }

    pub fn publish_state_change(&self, caller: &CallerContext, op: &str, account_ids: &[String]) {
        let actor = match (&caller.principal, caller.is_mailbox) {
            (Principal::Root { .. }, _) => ws::ChangeActor::Root,
            (Principal::Reseller { id, .. }, _) => ws::ChangeActor::Reseller { id },
            (Principal::User { account_id, .. }, is_mailbox) => ws::ChangeActor::User {
                account_id,
                mailbox: caller.mailbox.as_deref().filter(|_| is_mailbox),
            },
        };
        for event in ws::state_changed_events(actor, op, account_ids) {
            self.hub.broadcast(event);
        }
    }

    async fn save_store_mutation(
        &self,
        caller: &CallerContext,
        op: &str,
        params: Value,
    ) -> std::result::Result<Value, ApiError> {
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
                external_sign_in::check_new_issuers(self, body_of(&params)).await?;
                let store = self.store.clone();
                let db = self.db.clone();
                let redirects = self.external_redirects();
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
                    external_sign_in::settings_view(&saved, db.as_deref(), redirects)
                })
                .await
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "external auth save failed")
                })?
                .map_err(ApiError::from_xpanel);
            }
            if let Some(id) = path.strip_prefix("passkeys/") {
                let (db, id) = (self.require_db()?, id.to_owned());
                return tokio::task::spawn_blocking(move || {
                    xpanel_db::repos::passkeys::remove_passkey(&db, &id, None)?.ok_or_else(
                        || XpanelError::new(ErrorCode::NotFound, "passkey not found"),
                    )?;
                    passkeys::everybody(&db)
                })
                .await
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "passkey removal failed")
                })?
                .map_err(ApiError::from_xpanel);
            }
            if let Some(link_id) = path.strip_prefix("external-auth/links/") {
                let store = self.store.clone();
                let db = self.db.clone();
                let link_id_owned = link_id.to_owned();
                let redirects = self.external_redirects();
                return tokio::task::spawn_blocking(move || {
                    if let Some(ref db) = db {
                        let _ = xpanel_db::repos::identity_factors::unlink_external_identity(
                            db,
                            &link_id_owned,
                            None,
                        )?;
                    }
                    let auth = store.get_external_auth()?;
                    external_sign_in::settings_view(&auth, db.as_deref(), redirects)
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

        // An operation that covers several settings names the one it changed.
        let target = match params.get("path").and_then(Value::as_str) {
            Some(path) if op.ends_with(".dispatch") => format!("state:{op}:{path}"),
            _ => format!("state:{op}"),
        };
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
        let changed_account = prepared["accountId"].as_str().map(str::to_owned);
        let store = self.store.clone();
        let op_owned = op.to_owned();
        let caller_c = caller.clone();
        let (mut res, undo) = tokio::task::spawn_blocking(move || {
            // A proxy project change the host refuses is taken back, so nginx never keeps
            // a saved project it could not load.
            let undo = match prepared.get("accountId").and_then(Value::as_str) {
                Some(aid) if op_owned.starts_with("account.proxy_projects.") => Some(
                    StateUndo::Record(proxy_projects::Undo::projects(&store, aid)?),
                ),
                Some(aid) if op_owned.starts_with("account.proxy_rules.") => {
                    Some(StateUndo::Record(proxy_projects::Undo::before(
                        &store,
                        nginx_proxy::account_rules_rel(&store, aid)?,
                    )?))
                }
                _ if op_owned == "server.databases.phpmyadmin_access.put" => {
                    Some(StateUndo::Record(proxy_projects::Undo::before(
                        &store,
                        format!("server/{}", server_databases::PMA_FILE),
                    )?))
                }
                // MariaDB refuses a default collation or SQL mode it does not know.
                _ if op_owned == "server.tweak_settings.put" => {
                    Some(StateUndo::Record(proxy_projects::Undo::before(
                        &store,
                        format!("server/{}", tweak_settings::FILE),
                    )?))
                }
                _ if op_owned == "server.settings.put"
                    || op_owned == "transfers.cpanel_settings.apply" =>
                {
                    Some(StateUndo::Settings(Box::new(
                        server_settings::Undo::before(&store)?,
                    )))
                }
                _ => server_php::VersionUndo::before(&store, &op_owned, &prepared)?
                    .map(StateUndo::PhpVersion),
            };
            let res = dispatch_store_mutate(&store, &caller_c, &op_owned, &prepared)?;
            Ok((res, undo.map(|u| u.saved(&store)).transpose()?))
        })
        .await
        .map_err(|_| {
            ApiError::unchanged(ErrorCode::ServiceUnavailable, "store mutate worker failed")
        })?
        .map_err(ApiError::from_xpanel)?;

        self.finalize_store_mutation_in_db(caller, op, &res).await?;
        if let Some(obj) = res.as_object_mut() {
            obj.remove("_initialPasswordHash");
            obj.remove("_forcePasswordChange");
            obj.remove("_movedPasswordHash");
            obj.remove("_servicePasswordHash");
            obj.remove("_linkHash");
            obj.remove("_linkExpiresAt");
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
                    target,
                    detail,
                    outcome: xpanel_core::AuditOutcome::Ok,
                    principal_id: Some(caller.principal_id().to_owned()),
                    ip: caller.ip.clone(),
                },
                None,
            )
            .await;
        if mutation_applies_to_host(op) {
            // The saved state is only half the change: apply it to the host before answering.
            let transition = matches!(op, "accounts.trash" | "accounts.restore");
            let account_id = res["account"]["id"].as_str().unwrap_or_default().to_owned();
            let creation = if op == "accounts.create" {
                account_provision::begin(self, caller, &res["account"]).await
            } else {
                None
            };
            let sessions_closed = if transition {
                let db = self.require_db()?;
                let aid = account_id.clone();
                tokio::task::spawn_blocking(move || {
                    xpanel_db::repos::sessions::revoke_account_sessions(&db, &aid)
                })
                .await
                .is_ok_and(|r| r.is_ok())
            } else {
                true
            };
            let applied = if !sessions_closed && op == "accounts.restore" {
                Err(ApiError::unchanged(
                    ErrorCode::ServiceUnavailable,
                    "session revocation needs review",
                ))
            } else {
                let request = if op == "accounts.restore" {
                    json!({"restore":{"accountId":account_id, "revision":res["revision"]}})
                } else {
                    // The host refuses what does not work of the account's own change and goes
                    // past what does not work in any other account.
                    let owner = [&res["account"]["id"], &res["domain"]["accountId"]];
                    let owner = owner.into_iter().find_map(Value::as_str);
                    json!({ "accountId": owner.or(changed_account.as_deref()) })
                };
                self.forward_agent_json(Some(caller), Method::POST, "/state/apply", Some(request))
                    .await
            };
            let applied = applied.and_then(|outcome| {
                if transition
                    && (!sessions_closed
                        || !matches!(outcome["status"].as_str(), Some("applied" | "noop"))
                        || outcome["verificationRequired"] == true
                        || outcome["rolledBack"] == true)
                {
                    return Err(ApiError::unchanged(
                        ErrorCode::ServiceUnavailable,
                        "the host did not verify account access",
                    ));
                }
                if let Some(why) = untaken_databases(op, &outcome) {
                    return Err(ApiError::unchanged(ErrorCode::ServiceUnavailable, why));
                }
                Ok(outcome)
            });
            if op == "accounts.restore" {
                let store = self.store.clone();
                let confirmed = applied.is_ok();
                let revision = res["revision"].as_u64().unwrap_or_default();
                let finished = tokio::task::spawn_blocking(move || {
                    store.finish_account_restore(&account_id, revision, confirmed)
                })
                .await;
                let Ok(Ok(account)) = finished else {
                    let mut err = ApiError::unchanged(
                        ErrorCode::ServiceUnavailable,
                        "verify the pending account restore",
                    );
                    err.detail
                        .insert("stateChanged".to_owned(), Value::Bool(true));
                    return Err(err);
                };
                if !confirmed {
                    let recovery = self
                        .forward_agent_json(
                            Some(caller),
                            Method::POST,
                            "/state/apply",
                            Some(json!({})),
                        )
                        .await;
                    let verified = recovery.is_ok_and(|result| {
                        matches!(result["status"].as_str(), Some("applied" | "noop"))
                            && result["rolledBack"] != true
                            && result["verificationRequired"] != true
                    });
                    let mut err = ApiError::unchanged(
                        ErrorCode::ServiceUnavailable,
                        if verified {
                            "restoration failed and the account remains in the trash"
                        } else {
                            "restoration failed, verify account isolation on the host"
                        },
                    );
                    err.detail
                        .insert("verificationRequired".to_owned(), Value::Bool(!verified));
                    return Err(err);
                }
                res["account"]["status"] = json!(account.status);
            }
            if let (Ok(outcome), Some(obj)) = (&applied, res.as_object_mut()) {
                obj.insert("_applied".to_owned(), outcome.clone());
            }
            if let Err(mut err) = applied {
                let store = self.store.clone();
                let restored = match undo {
                    Some(undo) => tokio::task::spawn_blocking(move || undo.restore(&store))
                        .await
                        .is_ok_and(|r| r.is_ok_and(|done| done)),
                    None => false,
                };
                if restored {
                    // Its health names a refused change until it took what is saved now.
                    let _ = self
                        .forward_agent_json(
                            Some(caller),
                            Method::POST,
                            "/state/apply",
                            Some(json!({})),
                        )
                        .await;
                    err.message = format!(
                        "Applying the change to the server failed, so it was not saved: {}",
                        err.message
                    );
                } else {
                    err.message = format!(
                        "The change was saved but applying it to the server failed: {}",
                        err.message
                    );
                }
                err.detail
                    .insert("stateChanged".to_owned(), Value::Bool(!restored));
                if let Some(job) = creation {
                    account_provision::step_done(self, &job, "host", Some(&err)).await;
                    err.detail.insert("operationId".to_owned(), json!(job));
                }
                return Err(err);
            }
            if let Some(job) = creation {
                account_provision::step_done(self, &job, "host", None).await;
                res["operationId"] = json!(job);
            }
            if matches!(op, "accounts.trash" | "accounts.restore") {
                res["reconcile"] = json!("applied");
            }
            // The account sites were rendered with the new cache settings.
            if op == "server.nginx_proxy.cache"
                && res.get("changed").and_then(Value::as_u64).unwrap_or(0) > 0
            {
                res["reconcile"] = json!("applied");
            }
            if op == "server.hostname.set"
                && let Some(obj) = res.as_object_mut()
            {
                let kernel = server_settings::kernel_hostname();
                let applied = kernel.as_deref() == obj.get("hostname").and_then(Value::as_str);
                obj.insert(
                    "application".to_owned(),
                    json!({ "nativeApplied": applied, "kernelHostname": kernel }),
                );
            }
            if (matches!(
                op,
                "server.settings.put"
                    | "server.hostname.set"
                    | "certificates.install"
                    | "certificates.delete"
                    | "certificate_workspace.delete"
                    | "server.ssl.service_certificate"
            ) || op.starts_with("account.proxy_projects.")
                || op.starts_with("account.proxy_rules."))
                && let Some(obj) = res.as_object_mut()
            {
                obj.insert("reconcile".to_owned(), json!({ "status": "applied" }));
            }
            if op == "server.ftp.settings.put"
                && let Some(obj) = res.as_object_mut()
            {
                obj.insert("application".to_owned(), json!({ "status": "applied" }));
            }
            // The agent rendered the saved index order into the vhost and applied it.
            if op.starts_with("server.default_index.")
                && let Some(obj) = res.as_object_mut()
            {
                obj.insert(
                    "application".to_owned(),
                    json!({ "status": "global_configuration_applied", "targetVerified": false }),
                );
            }
            // Mail filters and autoresponders report the host state; the agent just applied it.
            if [
                "mail.filters.",
                "mail.vacation.",
                "mail.autoresponders.",
                "webmail.spam_preferences.",
                "webmail.forwarders.",
            ]
            .iter()
            .any(|p| op.starts_with(p))
                && let Some(obj) = res.as_object_mut()
            {
                obj.insert(
                    "application".to_owned(),
                    json!({ "state": "applied", "reason": null }),
                );
            }
        }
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
        if matches!(op, "accounts.create" | "domains.create" | "domains.update") {
            crate::server_php::refuse_gone_handler(&body)?;
        }
        // A request that names a site's PHP version is checked against what this host runs.
        if matches!(op, "accounts.create" | "domains.create" | "domains.update")
            && body.get("php").is_some_and(|p| p.get("version").is_some())
            && let Some(obj) = params.as_object_mut()
        {
            let installed = crate::server_php::installed_versions(self).await;
            obj.insert("_installedPhp".to_owned(), json!(installed));
        }
        // Settings that name no default PHP take one this host runs.
        if op == "server.settings.put"
            && let Some(obj) = params.as_object_mut()
        {
            let installed = crate::server_php::installed_versions(self).await;
            obj.insert("_installedPhp".to_owned(), json!(installed));
        }
        if op == "domains.create" {
            let text = |key: &str| {
                let given = params.get(key).or_else(|| body.get(key));
                given.and_then(Value::as_str).unwrap_or_default().to_owned()
            };
            domain_ops::require_proof(self, caller, &text("accountId"), &text("name")).await?;
        }
        if matches!(
            op,
            "account.proxy_projects.create" | "account.proxy_projects.put"
        ) {
            let of = |key: &str| params[key].as_str().map(str::to_owned);
            let (account, project) = (of("accountId").unwrap_or_default(), of("id"));
            let (store, aid, asked) = (self.store.clone(), account.clone(), body.clone());
            let names = domain_ops::blocking(move || {
                proxy_projects::new_names(&store, &aid, project.as_deref(), &asked)
            })
            .await?;
            for name in names {
                domain_ops::require_proof(self, caller, &account, &name).await?;
            }
        }
        match op {
            "account.preferences.update" => {
                // The login's password is its owner's alone: nobody else may try answers here.
                if !caller.in_person() {
                    return Err(ApiError::unchanged(
                        ErrorCode::Forbidden,
                        "principal owner session required",
                    ));
                }
                let current = body.get("currentPassword").and_then(Value::as_str);
                confirm_own_password(self, caller, current, "bad_preferences_password").await?;
            }
            "server.php.dispatch"
                if matches!(
                    params.get("path").and_then(Value::as_str),
                    Some("assign" | "default-version")
                ) =>
            {
                // A version is assigned only when the host has PHP-FPM for it.
                let observed = self
                    .forward_agent_json(Some(caller), Method::GET, "/host/php/manage", None)
                    .await?;
                if let Some(obj) = params.as_object_mut() {
                    obj.insert("_observedPhp".to_owned(), observed);
                }
            }
            "server.databases.ownership" => {
                // The host reports which databases exist and each user's stored hash and grants;
                // the plan is then checked against the saved state before any change.
                let (username, databases, users) =
                    server_databases::map_request(&body).map_err(ApiError::from_xpanel)?;
                let inspected = self
                    .forward_agent_json(
                        Some(caller),
                        Method::POST,
                        "/host/databases/ownership/inspect",
                        Some(
                            json!({ "username": username, "databases": databases, "users": users }),
                        ),
                    )
                    .await?;
                if let Some(obj) = params.as_object_mut() {
                    obj.insert(
                        "_observedDatabases".to_owned(),
                        inspected["databases"].clone(),
                    );
                    obj.insert("_adoptedUsers".to_owned(), inspected["users"].clone());
                }
            }
            "server.databases.postgresql.roles" => {
                let pg = self
                    .forward_agent_json(
                        Some(caller),
                        Method::GET,
                        "/host/databases/postgresql",
                        None,
                    )
                    .await?;
                if pg["installed"] != json!(true) || pg["running"] != json!(true) {
                    return Err(ApiError::unchanged(
                        ErrorCode::PreconditionFailed,
                        "PostgreSQL is not running on this server; nothing was changed",
                    ));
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
                    let p = find_principal_by_account_id(&db, &aid)?.ok_or_else(|| {
                        XpanelError::new(ErrorCode::NotFound, "account sign-in principal not found")
                    })?;
                    set_password_hash(&db, &p.id, &hashed, false, true, None)
                })
                .await
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "password update failed")
                })?
                .map_err(ApiError::from_xpanel)?;
                self.terminal_registry
                    .revoke(&crate::terminal_ws::TerminalRevocation {
                        account_id: Some(target_id.to_owned()),
                        ..Default::default()
                    });
                if let Some(obj) = params.as_object_mut() {
                    obj.insert("_passwordUpdated".to_owned(), Value::Bool(true));
                }
            }
            "resellers.create" if body.get("accountId").is_some() => {
                let (id, username) = self.account_login_to_promote(&body).await?;
                if let Some(target) = params.get_mut("body").and_then(Value::as_object_mut) {
                    target.remove("accountId");
                    target.insert("id".to_owned(), Value::String(id));
                    target.insert("username".to_owned(), Value::String(username));
                }
            }
            "accounts.create" | "resellers.create" | "resellers.update" => {
                if op == "resellers.create" && body.get("id").is_some() {
                    return Err(ApiError::unchanged(
                        ErrorCode::Validation,
                        "the reseller id is set by the server",
                    ));
                }
                if op == "resellers.update"
                    && body.get("password").is_some()
                    && let Some(id) = params.get("id").and_then(Value::as_str)
                {
                    let (db, store, id) = (self.require_db()?, self.store.clone(), id.to_owned());
                    tokio::task::spawn_blocking(move || match get_principal(&db, &id)? {
                        Some(login) if login.kind == PrincipalKind::User => Err(XpanelError::new(
                            ErrorCode::Conflict,
                            "this reseller signs in with its account's password; change it on the account",
                        )),
                        Some(_) => Ok(()),
                        // Its first login takes the reseller's name.
                        None => match store.get_reseller(&id)? {
                            Some(reseller) => release_login_name(&db, &store, &reseller.username),
                            None => Ok(()),
                        },
                    })
                    .await
                    .map_err(|_| {
                        ApiError::unchanged(
                            ErrorCode::ServiceUnavailable,
                            "principal lookup failed",
                        )
                    })?
                    .map_err(ApiError::from_xpanel)?;
                }
                let pw = body
                    .get("password")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                // The sign-in is made only from this password: without one the login could never be set.
                if op != "resellers.update"
                    && pw.is_none_or(|p| {
                        p.chars().count() < xpanel_core::authz::ACCOUNT_SELF_PASSWORD_MIN_LENGTH
                    })
                {
                    return Err(XpanelError::with_detail(
                        ErrorCode::Validation,
                        "password must be at least 8 characters",
                        [("stateChanged".to_owned(), json!(false))].into(),
                    )
                    .on_field("password")
                    .into());
                }
                // A name already in use is refused before anything is saved.
                if op != "resellers.update"
                    && let Some(name) = body.get("username").and_then(Value::as_str)
                    && let Some(db) = self.db.clone()
                {
                    let (store, name) = (self.store.clone(), name.trim().to_owned());
                    let new_reseller = op == "resellers.create";
                    tokio::task::spawn_blocking(move || {
                        match store.get_account(&name)? {
                            Some(_) if new_reseller => Err(XpanelError::new(
                                ErrorCode::Conflict,
                                "a hosting account uses this name; give that account reseller access instead",
                            )),
                            // Creating the account answers that it exists.
                            Some(_) => Ok(()),
                            None => release_login_name(&db, &store, &name),
                        }
                    })
                    .await
                    .map_err(|_| {
                        ApiError::unchanged(
                            ErrorCode::ServiceUnavailable,
                            "principal lookup failed",
                        )
                    })?
                    .map_err(ApiError::from_xpanel)?;
                }
                if let Some(pw) = pw {
                    let hashed = hash_password_argon2id(pw).await?;
                    if let Some(obj) = params.as_object_mut() {
                        obj.insert("_initialPasswordHash".to_owned(), Value::String(hashed));
                    }
                }
            }
            "transfers.accounts.import" => {
                // Nobody knows this password: it stands in for one the source did not send.
                let hashed = hash_password_argon2id(&crate::auth::random_token_b64url(32)).await?;
                // A site whose PHP version this host lacks runs on the nearest installed one;
                // with the host unread each site keeps the version its source ran.
                let observed = server_php::versions_now(self).await.unwrap_or(Value::Null);
                let held = self.mariadb_names(caller).await;
                if let Some(obj) = params.as_object_mut() {
                    obj.insert("_initialPasswordHash".to_owned(), Value::String(hashed));
                    obj.insert("_observedPhp".to_owned(), observed);
                    obj.insert("_mariadbNames".to_owned(), held);
                }
            }
            "transfers.cpanel_imports.import" | "transfers.inplace_imports.import" => {
                // Nobody knows this password: it stands in for the account and the mailboxes whose
                // cPanel hash the archive does not hold, and the owner sets new ones for them.
                let unknown = crate::auth::random_token_b64url(32);
                let hashed = hash_password_argon2id(&unknown).await?;
                if let Some(obj) = params.as_object_mut() {
                    obj.insert(
                        "_servicePasswordHash".to_owned(),
                        Value::String(xpanel_os::service_password::hash(&unknown)),
                    );
                    obj.insert("_initialPasswordHash".to_owned(), Value::String(hashed));
                }
                // Each domain keeps its PHP version when this host runs PHP-FPM for it.
                let observed = server_php::versions_now(self).await?;
                if let Some(obj) = params.as_object_mut() {
                    obj.insert("_observedPhp".to_owned(), observed);
                }
                // An adopted account's databases are on this server already.
                if op == "transfers.cpanel_imports.import" {
                    let held = self.mariadb_names(caller).await;
                    if let Some(obj) = params.as_object_mut() {
                        obj.insert("_mariadbNames".to_owned(), held);
                    }
                }
            }
            "service_users.create" | "service_users.update" => {
                if let Some(pw) = body
                    .get("password")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let hashed = xpanel_os::service_password::hash(pw);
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

    /// The login of the hosting account that gets reseller access: the reseller takes the login's
    /// id and name, so the account signs in to xWHM with the password and second factor it has.
    async fn account_login_to_promote(
        &self,
        body: &Value,
    ) -> std::result::Result<(String, String), ApiError> {
        if ["username", "password", "id"]
            .iter()
            .any(|key| body.get(key).is_some())
        {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "an account with reseller access keeps its own username and password",
            ));
        }
        let account_id = body["accountId"].as_str().unwrap_or_default();
        let account = self
            .read_account_by_id(account_id)
            .await?
            .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "account not found"))?;
        if account.status != AccountStatus::Active {
            return Err(ApiError::unchanged(
                ErrorCode::Conflict,
                "the account is not active",
            ));
        }
        let (db, username) = (self.require_db()?, account.username.clone());
        let login = tokio::task::spawn_blocking(move || find_principal_by_username(&db, &username))
            .await
            .map_err(|_| {
                ApiError::unchanged(ErrorCode::ServiceUnavailable, "principal lookup failed")
            })?
            .map_err(ApiError::from_xpanel)?
            .filter(|p| !p.disabled && p.account_id.as_deref() == Some(account.id.as_str()))
            .ok_or_else(|| {
                ApiError::unchanged(
                    ErrorCode::PreconditionFailed,
                    "the account has no xPanel login",
                )
            })?;
        if account.owner_id.as_deref().is_some_and(|o| o != login.id) {
            return Err(ApiError::unchanged(
                ErrorCode::Conflict,
                "the account belongs to another reseller, who can set its password; take it over first",
            ));
        }
        Ok((login.id, account.username))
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
            "accounts.create"
            | "transfers.cpanel_imports.import"
            | "transfers.inplace_imports.import"
            | "transfers.accounts.import" => {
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
                    let force = res.get("_forcePasswordChange").and_then(Value::as_bool);
                    let moved = res
                        .get("_movedPasswordHash")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let keeps_password = moved.is_some()
                        || op == "transfers.accounts.import" && force == Some(false);
                    let store = self.store.clone();
                    let made = tokio::task::spawn_blocking(move || {
                        if find_principal_by_username(&db, &uname)?
                            .is_some_and(|p| p.account_id.as_deref() == Some(aid.as_str()))
                        {
                            return Ok(());
                        }
                        release_login_name(&db, &store, &uname)?;
                        xpanel_db::repos::principals::create_principal(
                            &db,
                            &CreatePrincipalInput {
                                id: None,
                                kind: PrincipalKind::User,
                                username: uname,
                                password_hash: ph,
                                force_password_change: Some(force == Some(true)),
                                account_id: Some(aid),
                                disabled: false,
                                moved_password_hash: moved,
                            },
                        )
                        .map(|_| ())
                    })
                    .await;
                    match made {
                        Ok(Ok(())) => {}
                        // The review promised the old password, and without its login nobody
                        // signs in: the import fails, and the route removes the partial account.
                        _ if keeps_password => {
                            let mut err = ApiError::unchanged(
                                ErrorCode::ServiceUnavailable,
                                "the account's panel login was not saved",
                            );
                            err.detail
                                .insert("stateChanged".to_owned(), Value::Bool(true));
                            return Err(err);
                        }
                        Ok(Err(e)) => {
                            tracing::warn!(op, error = %e.message, "the account's panel login was not saved");
                        }
                        Err(_) => {
                            tracing::warn!(op, "the account's panel login was not saved");
                        }
                    }
                }
            }
            "accounts.delete" | "accounts.trash.delete" => {
                if let Some(aid) = res
                    .get("accountId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                {
                    self.terminal_registry
                        .revoke(&crate::terminal_ws::TerminalRevocation {
                            account_id: Some(aid.clone()),
                            ..Default::default()
                        });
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
            // The account goes back to the panel it came from: so does its login.
            "transfers.inplace_imports.forget" => {
                if let Some(aid) = res
                    .get("accountId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                {
                    self.terminal_registry
                        .revoke(&crate::terminal_ws::TerminalRevocation {
                            account_id: Some(aid.clone()),
                            ..Default::default()
                        });
                    let removed = tokio::task::spawn_blocking(move || {
                        revoke_account_sessions_and_tokens(&db, &aid)?;
                        if let Some(p) = find_principal_by_account_id(&db, &aid)? {
                            xpanel_db::repos::principals::delete_principal(&db, &p.id)?;
                        }
                        Ok::<_, XpanelError>(())
                    })
                    .await;
                    if !matches!(removed, Ok(Ok(()))) {
                        tracing::warn!(op, "the account's panel login was not removed");
                    }
                }
            }
            "accounts.suspend" | "transfers.live.freeze" => {
                if let Some(aid) = res
                    .get("account")
                    .and_then(|v| v.get("id"))
                    .or_else(|| res.get("_accountId"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                {
                    self.terminal_registry
                        .revoke(&crate::terminal_ws::TerminalRevocation {
                            account_id: Some(aid.clone()),
                            ..Default::default()
                        });
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = revoke_account_sessions_and_tokens(&db, &aid);
                    })
                    .await;
                }
            }
            // The Trash keeps the account's tokens and second factor for its return, and has ended
            // its sessions by now.
            "accounts.update" | "accounts.trash" => {
                if let Some(acct) = res.get("account")
                    && let Some(aid) = acct.get("id").and_then(Value::as_str)
                    && (op == "accounts.trash"
                        || acct.get("shell").and_then(Value::as_str) != Some("jailed")
                        || acct.get("status").and_then(Value::as_str) != Some("active"))
                {
                    self.terminal_registry
                        .revoke(&crate::terminal_ws::TerminalRevocation {
                            account_id: Some(aid.to_owned()),
                            ..Default::default()
                        });
                }
            }
            "resellers.create" => {
                // An account given reseller access has its login already.
                if let (Some(rid), Some(username), Some(pw_hash)) = (
                    res["reseller"]["id"].as_str().map(str::to_owned),
                    res["reseller"]["username"].as_str().map(str::to_owned),
                    res["_initialPasswordHash"].as_str().map(str::to_owned),
                ) {
                    let disabled = res["reseller"]["suspended"] == json!(true);
                    tokio::task::spawn_blocking(move || {
                        create_reseller_principal(
                            &db,
                            Some(rid),
                            &username,
                            &pw_hash,
                            Some(false),
                            disabled,
                        )
                    })
                    .await
                    .map_err(|_| login_not_saved())?
                    .map_err(|e| {
                        tracing::warn!(op, error = %e.message, "the reseller's login was not saved");
                        login_not_saved()
                    })?;
                }
            }
            "resellers.update" => {
                if let Some(rid) = res["reseller"]["id"].as_str().map(str::to_owned) {
                    let username = res["reseller"]["username"].as_str().map(str::to_owned);
                    let pw_hash = res["_initialPasswordHash"].as_str().map(str::to_owned);
                    let suspended = res["reseller"]["suspended"] == json!(true);
                    let _ = tokio::task::spawn_blocking(move || {
                        match (get_principal(&db, &rid)?, pw_hash, username) {
                            (Some(login), hash, _) => {
                                if let Some(hash) = hash {
                                    set_password_hash(&db, &login.id, &hash, false, true, None)?;
                                }
                                suspend_reseller_login(&db, &login, suspended)?;
                            }
                            (None, Some(hash), Some(username)) => {
                                create_reseller_principal(
                                    &db,
                                    Some(rid),
                                    &username,
                                    &hash,
                                    Some(false),
                                    suspended,
                                )?;
                            }
                            (None, ..) => {}
                        }
                        Ok::<_, XpanelError>(())
                    })
                    .await;
                }
            }
            "resellers.suspend" | "resellers.unsuspend" => {
                if let Some(rid) = res["reseller"]["id"].as_str().map(str::to_owned) {
                    let suspend = op == "resellers.suspend";
                    let accounts: Vec<String> = res["_changedAccountIds"]
                        .as_array()
                        .filter(|_| suspend)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect();
                    if suspend {
                        self.terminal_registry
                            .revoke(&crate::terminal_ws::TerminalRevocation {
                                principal_id: Some(rid.clone()),
                                ..Default::default()
                            });
                        for aid in &accounts {
                            self.terminal_registry.revoke(
                                &crate::terminal_ws::TerminalRevocation {
                                    account_id: Some(aid.clone()),
                                    ..Default::default()
                                },
                            );
                        }
                    }
                    let _ = tokio::task::spawn_blocking(move || {
                        if let Ok(Some(login)) = get_principal(&db, &rid) {
                            let _ = suspend_reseller_login(&db, &login, suspend);
                        }
                        for aid in accounts {
                            let _ = revoke_account_sessions_and_tokens(&db, &aid);
                        }
                    })
                    .await;
                }
            }
            "resellers.delete" => {
                if let Some(rid) = res["deletedId"].as_str().map(str::to_owned) {
                    self.terminal_registry
                        .revoke(&crate::terminal_ws::TerminalRevocation {
                            principal_id: Some(rid.clone()),
                            ..Default::default()
                        });
                    let _ = tokio::task::spawn_blocking(move || {
                        let Some(login) = get_principal(&db, &rid)? else {
                            return Ok(());
                        };
                        suspend_reseller_login(&db, &login, true)?;
                        for token in list_api_tokens_for_principal(&db, &rid)? {
                            if login.kind == PrincipalKind::Reseller
                                || token.subject == (TokenSubject::Principal { reseller: true })
                            {
                                revoke_api_token(&db, &token.id, Some(&rid))?;
                            }
                        }
                        Ok::<_, XpanelError>(())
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
                    "ticket": { "ticket": token, "expiresAt": expires_at },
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
                let password = body.get("password").and_then(Value::as_str);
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
                // The route already took the passkey of this session as the proof.
                if params.get("confirmed") != Some(&Value::Bool(true)) {
                    let rec =
                        confirm_own_password(self, c, password, "bad_terminal_password").await?;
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
                        let sealed = rec.totp_secret_enc.as_deref().unwrap_or_default();
                        let db = self.require_db()?;
                        if !consume_second_factor(self, &db, &rec.id, sealed, Some(code), None)
                            .await?
                        {
                            record_failed_prompt(self, c, "bad_terminal_totp").await;
                            return Err(ApiError::with_detail(
                                ErrorCode::Unauthenticated,
                                "the two-factor code is incorrect or already used",
                                BTreeMap::from([
                                    ("stateChanged".to_owned(), Value::Bool(false)),
                                    ("secondFactor".to_owned(), json!("invalid")),
                                ]),
                            ));
                        }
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
                    "ticket": { "ticket": token, "expiresAt": expires_at },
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
                    let snapshot = store.live().read_snapshot()?;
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
            "owner_api_tokens.create" | "owner_api_tokens.update" | "owner_api_tokens.revoke"
        ) && let Some(c) = caller
        {
            let action = match op {
                "owner_api_tokens.create" => "auth.account_api_token.created",
                "owner_api_tokens.update" => "auth.account_api_token.renamed",
                "owner_api_tokens.revoke" => "auth.account_api_token.revoked",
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
                        actor: c.token_username().to_owned(),
                        action: action.to_owned(),
                        target,
                        detail: BTreeMap::new(),
                        outcome: xpanel_core::AuditOutcome::Ok,
                        principal_id: Some(c.principal_id().to_owned()),
                        ip: c.ip.clone(),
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

    /// The schema and user names MariaDB on this host holds, for the names an import or a
    /// transfer saves; `Null` when the host did not answer, which refuses every such name
    /// (`server_databases::assert_kept_name_free`).
    async fn mariadb_names(&self, caller: &CallerContext) -> Value {
        self.forward_agent_json(Some(caller), Method::GET, "/host/databases/names", None)
            .await
            .unwrap_or(Value::Null)
    }

    pub async fn forward_agent_json(
        &self,
        caller: Option<&CallerContext>,
        method: Method,
        agent_path: &str,
        body: Option<Value>,
    ) -> std::result::Result<Value, ApiError> {
        assert_in_person_change(caller, &method, agent_path)?;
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
        assert_in_person_change(caller, &method, agent_path)?;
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

/// The outcome of an audited change. A failure records the code, message and reason the client
/// was answered with, never the request, so the entry says why the change did not happen.
pub(crate) fn audit_outcome<T>(
    res: &std::result::Result<T, ApiError>,
    detail: &mut BTreeMap<String, Value>,
) -> xpanel_core::AuditOutcome {
    match res {
        Ok(_) => xpanel_core::AuditOutcome::Ok,
        Err(e) => {
            detail.insert("error".to_owned(), audit_error(e));
            xpanel_core::AuditOutcome::Failed
        }
    }
}

/// The public part of an error, as the client receives it, for a failed audit entry.
pub(crate) fn audit_error(e: &ApiError) -> Value {
    let mut error = json!({ "code": e.code, "message": e.message });
    if let Some(reason) = e.detail.get("reason") {
        error["reason"] = reason.clone();
    }
    error
}

// ---- Dispatch Helpers for Store & Database Ops ----------------------------

/// The domain a store operation names, refused like a missing one when the route scoped the
/// operation to an account (`params.accountId`) that does not own it.
fn scoped_domain(
    store: &StateStore,
    params: &Value,
    did: &str,
) -> xpanel_core::Result<xpanel_state::Domain> {
    let scope = params.get("accountId").and_then(Value::as_str);
    store
        .get_domain_by_id(did)?
        .filter(|d| scope.is_none_or(|aid| d.account_id == aid))
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))
}

fn body_of(params: &Value) -> &Value {
    params.get("body").unwrap_or(params)
}

/// The decoded query parameters a route passes as an object under `query`.
fn query_object(params: &Value) -> Map<String, Value> {
    params
        .get("query")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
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

/// The accounts a list without an account shows: a reseller's own, and `None` for the server's
/// administrator, who sees all. With an account the caller was checked for it, and the list has only
/// that one.
fn accounts_in_scope(
    store: &StateStore,
    account_id: Option<&str>,
    caller: Option<&CallerContext>,
) -> Result<Option<HashSet<String>>, XpanelError> {
    match caller.map(|c| &c.principal) {
        _ if account_id.is_some() => Ok(None),
        Some(Principal::Root { .. }) => Ok(None),
        Some(Principal::Reseller { id, .. }) => Ok(Some(
            store
                .list_stored_accounts(None)?
                .into_iter()
                .filter(|a| a.owner_id.as_deref() == Some(id.as_str()))
                .map(|a| a.id)
                .collect(),
        )),
        _ => Err(XpanelError::new(
            ErrorCode::Validation,
            "accountId is required",
        )),
    }
}

/// The job as the jobs pages read it: the stored record plus the step states, log size,
/// failure class and verification the host job runner keeps in its detail.
/// A job as its reader sees it, its summary in the reader's language.
fn job_view(job: &xpanel_db::repos::jobs::JobRecord, locale: Locale) -> Value {
    let mut view = serde_json::to_value(job).unwrap_or_else(|_| json!({}));
    let (summary, summary_values) = job.summary_in(locale);
    view["summary"] = json!(summary);
    view["summaryValues"] = json!(summary_values);
    // The reason a job failed, in the reader's language where the catalog has it.
    let translated = |reason: Option<&str>| {
        reason
            .filter(|_| locale != Locale::En)
            .and_then(|r| xpanel_core::translator(locale).translation(r))
    };
    if let Some(text) = translated(job.error.as_deref()) {
        view["error"] = json!(text);
    }
    let detail = &job.detail;
    let mut steps = detail.get("steps").cloned().unwrap_or_else(|| json!([]));
    // A step keeps the message behind its title; a record written before that keeps its title.
    for step in steps.as_array_mut().into_iter().flatten() {
        if let Some(message) = step
            .get("titleMessage")
            .and_then(|m| serde_json::from_value::<xpanel_core::StoredMessage>(m.clone()).ok())
        {
            step["title"] = json!(message.render(locale));
        }
    }
    view["steps"] = steps;
    // A job that captured no output has the log its record makes: its steps and its error.
    view["logBytes"] = match detail.get("logBytes").and_then(Value::as_u64) {
        Some(bytes) if bytes > 0 => json!(bytes),
        _ => json!(recorded_log(&json!(detail), job.error.as_deref(), locale).len()),
    };
    view["failureClass"] = detail.get("failureClass").cloned().unwrap_or(Value::Null);
    view["verification"] = detail.get("verification").cloned().unwrap_or(Value::Null);
    view["cancelRequested"] = json!(
        detail
            .get("cancelRequested")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    );
    // The live progress of a backup or restore job, its reply and its error, as the agent saved them.
    view["cancellable"] = json!(
        detail
            .get("cancellable")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    );
    let mut lifted = Vec::new();
    if let Some(d) = view["detail"].as_object_mut() {
        d.remove("log");
        for key in ["meter", "result", "failure"] {
            lifted.push((key, d.remove(key).unwrap_or(Value::Null)));
        }
    }
    for (key, value) in lifted {
        view[key] = value;
    }
    routes::translate_texts(&mut view["result"], &["message"], locale);
    if let Some(text) = translated(view["failure"]["message"].as_str()) {
        view["failure"]["message"] = json!(text);
    }
    view
}

/// The reader's language a route passed to a database operation; English when none was passed.
fn reader_locale_param(params: &Value) -> Locale {
    params
        .get("locale")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or(Locale::En)
}

/// The query string's values, percent-decoded; the last of a repeated key wins.
fn parse_query_map(query: &str) -> BTreeMap<String, String> {
    routes::parse_query_pairs(Some(query.trim_start_matches('?')))
        .into_iter()
        .collect()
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

fn mutation_opts_from(caller: &CallerContext, params: &Value) -> MutationOptions {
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
        by_administrator: caller.is_root(),
    }
}

/// A zone's revision: the digest of its saved form, or `null` when it does not exist.
fn zone_revision(zone: Option<&DnsZoneState>) -> Value {
    zone.map_or(Value::Null, |z| {
        json!(xpanel_state::server_settings::revision_of(&json!(z)))
    })
}

/// `expectedZoneRevision`, when sent, is the zone's current revision; `null` means it must not exist.
fn check_zone_revision(body: &Value, zone: Option<&DnsZoneState>) -> xpanel_core::Result<()> {
    match body.get("expectedZoneRevision") {
        Some(expected) if *expected != zone_revision(zone) => Err(XpanelError::new(
            ErrorCode::Conflict,
            "the zone changed; reload it before saving",
        )),
        _ => Ok(()),
    }
}

/// The DNS templates WHM ships: `standard`, `simple` and `virtualftp`, with `{{ipv4}}` and
/// `{{domain}}` placeholders. A saved template of the same name replaces one of these.
fn builtin_dns_template(name: &str) -> Option<Vec<xpanel_state::DnsTemplateRecord>> {
    let rows: &[(&str, &str, &str, Option<u16>)] = match name {
        "standard" => &[
            ("@", "A", "{{ipv4}}", None),
            ("www", "CNAME", "{{domain}}", None),
            ("mail", "A", "{{ipv4}}", None),
            ("webmail", "A", "{{ipv4}}", None),
            ("@", "MX", "mail.{{domain}}", Some(10)),
            ("@", "TXT", "v=spf1 a mx ip4:{{ipv4}} ~all", None),
        ],
        "simple" => &[
            ("@", "A", "{{ipv4}}", None),
            ("www", "CNAME", "{{domain}}", None),
        ],
        "virtualftp" => &[
            ("@", "A", "{{ipv4}}", None),
            ("www", "CNAME", "{{domain}}", None),
            ("ftp", "A", "{{ipv4}}", None),
            ("mail", "A", "{{ipv4}}", None),
            ("@", "MX", "mail.{{domain}}", Some(10)),
        ],
        _ => return None,
    };
    Some(
        rows.iter()
            .map(
                |(name, kind, content, priority)| xpanel_state::DnsTemplateRecord {
                    r#type: (*kind).to_owned(),
                    name: (*name).to_owned(),
                    ttl: 14400,
                    content: (*content).to_owned(),
                    priority: *priority,
                },
            )
            .collect(),
    )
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
        "system": "whmcs",
        "whmcsUrl": "",
        "allowedAddresses": [],
        "planMap": {},
    })
}

fn build_whmcs_response(
    store: &StateStore,
    secret_opt: Option<String>,
) -> xpanel_core::Result<Value> {
    let existing = store
        .server_settings()
        .read_value_if_exists("panel/whmcs.json")?;
    let state_label = if existing.is_some() {
        "saved"
    } else {
        "default"
    };
    let raw = existing.unwrap_or_else(|| json!({}));
    let default_settings = default_whmcs_settings_json();
    let settings_val = raw.get("settings").unwrap_or(&default_settings);
    let settings = json!({
        "enabled": settings_val.get("enabled").and_then(Value::as_bool).unwrap_or(false),
        "system": settings_val.get("system").and_then(Value::as_str).unwrap_or("whmcs"),
        "whmcsUrl": settings_val.get("whmcsUrl").and_then(Value::as_str).unwrap_or(""),
        "allowedAddresses": settings_val.get("allowedAddresses").cloned().unwrap_or_else(|| json!([])),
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
    let accounts = store.live().list_stored_accounts(None)?;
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
        "apiIdentifier": "xpanel-billing",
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
    let mut out = format_sec_record_view("waf", store.get_sec_waf()?, SecWafPolicy::default);
    out["clientMaxBodyMb"] = json!(server_settings::largest_upload_mb(store)?);
    Ok(out)
}

fn build_sec_waf_sites_response(store: &StateStore) -> xpanel_core::Result<Value> {
    let sites = store.get_sec_waf_sites()?;
    let mut view = format_sec_record_view("waf-sites", sites, SecWafSites::default);
    view["aiCrawlers"] = xpanel_os::ai_crawlers::listed();
    Ok(view)
}

/// One change to how a site is protected: its level, its cookies, whether AI crawlers read it, or
/// one rule it does without.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WafSiteChange {
    /// Every site without a choice of its own, where it is not given.
    site: Option<String>,
    /// `server` follows the mode of the server again.
    level: Option<String>,
    /// `on`, `off`, or `server`.
    cookies: Option<String>,
    /// `block`, `allow`, or `server`.
    ai_crawlers: Option<String>,
    rule: Option<u32>,
    /// The paths of the site the rule is off for; the whole site without them.
    path: Option<OneOrMore>,
    /// The part of the request the rule no longer reads, as in `ARGS:text`; all of it without it.
    field: Option<String>,
    /// Puts the rule back.
    #[serde(default)]
    remove: bool,
    #[serde(rename = "expectedRevision")]
    _expected_revision: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum OneOrMore {
    One(String),
    More(Vec<String>),
}

impl OneOrMore {
    fn list(self) -> Vec<String> {
        match self {
            Self::One(one) => vec![one],
            Self::More(more) => more,
        }
    }
}

fn change_waf_site(store: &StateStore, change: WafSiteChange) -> xpanel_core::Result<()> {
    let policy = store
        .get_sec_waf_sites()?
        .map(|r| r.policy)
        .unwrap_or_default();
    let owner = match &change.site {
        None => None,
        Some(site) => Some(
            store
                .list_domains(None)?
                .into_iter()
                .find(|d| d.name == *site)
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?
                .account_id,
        ),
    };
    store.save_sec_waf_sites(&waf_sites_after(policy, change, owner)?)?;
    Ok(())
}

/// The choices of all sites with one of them changed; `owner` is the account that has the site.
fn waf_sites_after(
    mut policy: SecWafSites,
    change: WafSiteChange,
    owner: Option<String>,
) -> xpanel_core::Result<SecWafSites> {
    let invalid = |m: &str| XpanelError::new(ErrorCode::Validation, m);
    let on = |value: &str| match value {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err(invalid("cookies must be on or off, or server for one site")),
    };
    let blocks = |value: &str| match value {
        "block" => Ok(true),
        "allow" => Ok(false),
        _ => Err(invalid(
            "aiCrawlers must be block or allow, or server for one site",
        )),
    };
    let (Some(site), Some(owner)) = (change.site, owner) else {
        match (
            change.level.as_deref(),
            change.cookies.as_deref(),
            change.ai_crawlers.as_deref(),
            change.rule,
        ) {
            (Some("adaptive"), None, None, None) => policy.adaptive = true,
            (Some("server"), None, None, None) => policy.adaptive = false,
            (None, Some(cookies), None, None) => policy.cookies = on(cookies)?,
            (None, None, Some(crawlers), None) => policy.block_ai_crawlers = blocks(crawlers)?,
            _ => {
                return Err(invalid(
                    "for every site give level adaptive or server, cookies on or off, or aiCrawlers block or allow",
                ));
            }
        }
        return Ok(policy);
    };
    // An entry of the account that had the name before says nothing about this one.
    let own = policy.of(&site, &owner).cloned();
    let mut entry = own.unwrap_or_else(|| SecWafSiteEntry::as_server(owner));
    match (
        change.level.as_deref(),
        change.cookies.as_deref(),
        change.ai_crawlers.as_deref(),
        change.rule,
    ) {
        (Some("server"), None, None, None) => {
            entry.level = None;
            entry.modsecurity = true;
        }
        (Some(level), None, None, None) => {
            let level: WafLevel = serde_json::from_value(json!(level)).map_err(|_| {
                invalid("level must be server, off, watch, adaptive, normal or strict")
            })?;
            entry.modsecurity = level != WafLevel::Off;
            entry.level = Some(level);
        }
        (None, Some("server"), None, None) => entry.cookies = None,
        (None, Some(cookies), None, None) => entry.cookies = Some(on(cookies)?),
        (None, None, Some("server"), None) => entry.block_ai_crawlers = None,
        (None, None, Some(crawlers), None) => entry.block_ai_crawlers = Some(blocks(crawlers)?),
        (None, None, None, Some(rule)) => {
            let paths = change.path.map_or_else(
                || vec![None],
                |path| path.list().into_iter().map(Some).collect(),
            );
            for path in paths {
                let exception = WafException {
                    rule,
                    path,
                    field: change.field.clone(),
                };
                entry.exceptions.retain(|e| *e != exception);
                if !change.remove {
                    entry.exceptions.push(exception);
                }
            }
        }
        _ => {
            return Err(invalid(
                "give one change: the level of the site, its cookies, its AI crawlers, or one rule",
            ));
        }
    }
    if entry.follows_server() {
        policy.sites.remove(&site);
    } else {
        policy.sites.insert(site, entry);
    }
    Ok(policy)
}

fn build_sec_panel_access_response(
    store: &StateStore,
    client_addr: Value,
) -> xpanel_core::Result<Value> {
    let exists = store
        .server_settings()
        .read_value_if_exists("sec-panel-access.json")?
        .is_some();
    let rec = store.get_sec_panel_access()?;
    let admits = |entries: &[_]| ingress_gate::listener_admits(entries, client_addr.as_str());
    let admitted = json!({
        "xpanel": admits(&rec.policy.listeners.xpanel),
        "xwhm": admits(&rec.policy.listeners.xwhm),
        "xmail": admits(&rec.policy.listeners.xmail),
    });
    let policy_val = serde_json::to_value(&rec.policy).unwrap_or(Value::Null);
    let rev = panel_config_revision("panel-access", &policy_val);
    Ok(json!({
        "state": if exists { "saved" } else { "default" },
        "revision": rev,
        "policy": policy_val,
        "client": {
            "listener": "xwhm",
            "address": client_addr,
            "admitted": admitted,
        },
        "enforcement": "api_listener",
    }))
}

/// What root runs by itself later, and who may become root, is decided by a person at their own
/// session: a borrowed or token session would outlive its own end through them. Checked on the
/// host path, so every route that leads there asks the same.
fn assert_in_person_change(
    caller: Option<&CallerContext>,
    method: &Method,
    agent_path: &str,
) -> std::result::Result<(), ApiError> {
    const IN_PERSON: [&str; 10] = [
        "/host/backup-recovery",
        "/host/daemons",
        "/host/hooks",
        "/host/identity/root-password",
        "/host/saved-commands",
        "/host/scripts",
        "/host/security-tools/admin-group",
        "/host/server-restore",
        "/host/tasks",
        "/host/triggers",
    ];
    let path = agent_path.split(['?', '#']).next().unwrap_or_default();
    let guarded = IN_PERSON.iter().any(|family| {
        path.strip_prefix(family)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    });
    if method == Method::GET || !guarded || caller.is_none_or(CallerContext::in_person) {
        return Ok(());
    }
    Err(ApiError::unchanged(
        ErrorCode::Forbidden,
        "a signed-in session or the server's command line is required",
    ))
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
    let policy = json!({ "verifiedIpSignIn": security_questions::policy_enabled(store) });
    let revision = panel_config_revision("security-questions", &policy);
    Ok(json!({
        "revision": revision,
        "policy": policy,
    }))
}

/// The cron job named by `id`, only when it belongs to `accountId`: job ids are global.
fn owned_cron_job_id<'a>(store: &StateStore, params: &'a Value) -> xpanel_core::Result<&'a str> {
    let id = req_str_param(params, "id", "cron job id is required")?;
    let account_id = req_str_param(params, "accountId", "accountId is required")?;
    match store.get_cron_job(id)? {
        Some(job) if job.account_id == account_id => Ok(id),
        _ => Err(XpanelError::new(ErrorCode::NotFound, "cron job not found")),
    }
}

/// The address cron mails an account's job output to: one email address, or null for none.
pub(crate) fn cron_mailto_value(v: Option<&Value>) -> xpanel_core::Result<Value> {
    let invalid = |msg: &str| XpanelError::new(ErrorCode::Validation, msg);
    match v {
        None | Some(Value::Null) => Ok(Value::Null),
        Some(Value::String(m)) if m.trim().is_empty() => Ok(Value::Null),
        Some(Value::String(m)) => {
            let m = m.trim();
            let ok = m.len() <= 254
                && m.split_once('@').is_some_and(|(l, d)| {
                    !l.is_empty()
                        && !d.contains('@')
                        && d.contains('.')
                        && !m.chars().any(|c| c.is_whitespace() || c.is_control())
                });
            if !ok {
                return Err(invalid("mailto must be a valid single email address"));
            }
            Ok(json!(m))
        }
        Some(_) => Err(invalid("mailto must be an email address or null")),
    }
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

/// A structured value of a request, refused by its name when it does not read as one.
fn opt_typed_param<T: serde::de::DeserializeOwned>(
    body: &Value,
    name: &str,
) -> xpanel_core::Result<Option<T>> {
    let value = body.get(name).filter(|v| !v.is_null());
    let read = value.map(|v| serde_json::from_value(v.clone())).transpose();
    read.map_err(|_| {
        XpanelError::new(ErrorCode::Validation, format!("{name}: invalid value")).on_field(name)
    })
}

/// The share links one account can have open at a time.
const ACCOUNT_SHARE_LINKS: usize = 50;
/// How many accounts of a suspended reseller have their processes ended side by side.
const ACCOUNTS_ENDED_AT_ONCE: usize = 16;

/// The date a team member's access ends, in the form every reader compares; empty is no end.
fn team_end_date(body: &Value) -> xpanel_core::Result<Option<String>> {
    opt_str_param(body, "expiresAt")
        .filter(|date| !date.is_empty())
        .map(|date| xpanel_state::parse_iso_utc(&date, "expiresAt"))
        .transpose()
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
        disabled_functions: Vec::new(),
        slow_log_seconds: None,
    }
}

pub(crate) fn default_resource_limits() -> ResourceLimits {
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

pub(crate) fn default_plan_caps() -> PlanCaps {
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
        backend_port: 8080,
        backend_tls_port: 8443,
        default_site: None,
        default_php_version: Some("8.3".to_owned()),
        php_function_exceptions: None,
        php_ini: None,
        php_pool_defaults: None,
        web: None,
        ftp: None,
        ssh: None,
        default_ttl: Some(3600),
        host_tuning: None,
    }
}

fn parse_reseller_id_or_none(caller: Option<&CallerContext>) -> Option<String> {
    caller.and_then(|c| match &c.principal {
        Principal::Reseller { id, .. } => Some(id.clone()),
        _ => None,
    })
}

/// What a sign-in saved for its panel, or the default of each choice it did not make.
fn personal_preferences(saved: Option<&Value>) -> Value {
    let saved = saved.unwrap_or(&Value::Null);
    json!({
        "locale": saved["locale"],
        "notifications": { "announcements": saved["notifications"]["announcements"] != false },
        "timeZone": saved["timeZone"],
    })
}

fn personal_preferences_view(store: &StateStore, raw: Option<Value>) -> xpanel_core::Result<Value> {
    let (offered, server_locale) = panel_languages::offered(store)?;
    let locales: Vec<&Value> = offered.iter().map(|l| &l["tag"]).collect();
    let rev = sha256_hex_bytes(
        serde_json::to_string(&json!({ "exists": raw.is_some(), "raw": raw }))
            .unwrap_or_default()
            .as_bytes(),
    );
    let prefs = personal_preferences(raw.as_ref());
    Ok(json!({
        "state": if raw.is_some() { "saved" } else { "default" },
        "locale": prefs["locale"],
        "notifications": prefs["notifications"],
        "timeZone": prefs["timeZone"],
        // Without a saved choice the panels speak the server's default language.
        "inheritedLocale": server_locale,
        "choices": {
            "locales": locales,
            "timeZones": ["UTC", "local", "Africa/Cairo", "Asia/Amman", "Asia/Gaza", "Asia/Riyadh", "Asia/Dubai", "Europe/London", "Europe/Berlin", "America/New_York", "America/Chicago", "America/Los_Angeles", "Asia/Tokyo", "Australia/Sydney"],
        },
        "revision": rev,
        "updatedAt": raw.as_ref().map_or(&Value::Null, |saved| &saved["updatedAt"]),
    }))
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

fn disabled_plan_features(store: &StateStore, plan_id: &str) -> xpanel_core::Result<Vec<String>> {
    let unavailable = || {
        XpanelError::new(
            ErrorCode::Forbidden,
            "account feature policy is unavailable",
        )
    };
    let plan = store.get_plan(plan_id)?.ok_or_else(unavailable)?;
    let fl = store
        .get_feature_list(&plan.feature_list_id)?
        .ok_or_else(unavailable)?;
    Ok(fl.disabled)
}

// A service login has one password for all enabled services. A disabled service must not
// become manageable via the shared user manager or by patching a different service.
fn service_user_allowed(services: &ServiceUserServices, disabled: &[String]) -> bool {
    !disabled.iter().any(|id| match id.as_str() {
        "email-accounts" => services.email,
        "ftp-accounts" => services.ftp,
        "web-disk" => services.webdisk,
        _ => false,
    })
}

fn check_service_user_features(
    store: &StateStore,
    caller: &CallerContext,
    account_id: &str,
    services: &[ServiceUserServices],
) -> xpanel_core::Result<()> {
    if caller.is_user() {
        let account = store
            .get_account_by_id(account_id)?
            .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
        let disabled = disabled_plan_features(store, &account.plan_id)?;
        if services.iter().any(|s| !service_user_allowed(s, &disabled)) {
            return Err(XpanelError::new(
                ErrorCode::Forbidden,
                "this feature is disabled by the account plan",
            ));
        }
    }
    Ok(())
}

fn feature_list_disabled(body: &Value) -> xpanel_core::Result<Option<Vec<String>>> {
    body.get("disabled")
        .map(|v| {
            serde_json::from_value(v.clone()).map_err(|_| {
                XpanelError::new(
                    ErrorCode::Validation,
                    "disabled must be an array of feature keys",
                )
            })
        })
        .transpose()
}

/// Reads leave the accounts in the Trash and what they own out. `held` still has them, for the
/// reads that report the names, addresses and plans they hold.
fn dispatch_store_read(held: &StateStore, op: &str, params: &Value) -> xpanel_core::Result<Value> {
    let store = &held.live();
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
            let rel = preference_state_path(store, c, Preference::Ui)?;
            ui_preferences_view(store, store.read_json_value(&rel)?.as_ref())?
        }
        "personal_preferences.get" => {
            let Some(ref c) = caller else {
                return Err(XpanelError::new(
                    ErrorCode::Unauthenticated,
                    "caller required",
                ));
            };
            let rel = preference_state_path(store, c, Preference::Personal)?;
            let raw = store.read_json_value(&rel)?;
            personal_preferences_view(store, raw)?
        }
        "admin_preferences.get" => {
            let Some(ref c) = caller else {
                return Err(XpanelError::new(
                    ErrorCode::Unauthenticated,
                    "caller required",
                ));
            };
            let pid = c.principal_id().to_ascii_lowercase();
            let raw =
                store.read_json_value(&preference_state_path(store, c, Preference::Admin)?)?;
            admin_preferences_view(raw, &pid)
        }
        "admin_favorites.get" => {
            let saved = match caller {
                Some(ref c) => store.read_json_value(&preference_state_path(
                    store,
                    c,
                    Preference::Favorites,
                )?)?,
                None => None,
            };
            admin_home::favorites_view(saved)
        }
        "admin_notifications.marks" => {
            let saved = match caller {
                Some(ref c) => store.read_json_value(&preference_state_path(
                    store,
                    c,
                    Preference::Notifications,
                )?)?,
                None => None,
            };
            saved.unwrap_or(Value::Null)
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
                "revision": rev,
            })
        }
        "account.databases" | "databases.list_scoped" => {
            let owned = accounts_in_scope(store, aid_param, caller.as_ref())?;
            let shown = |account_id: &String| owned.as_ref().is_none_or(|o| o.contains(account_id));
            let include_trashed = params
                .get("includeTrashed")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut databases = store.list_databases(aid_param)?;
            databases
                .retain(|d| shown(&d.account_id) && (include_trashed || d.trashed_at.is_none()));
            let mut database_users = store.list_database_users(aid_param)?;
            database_users.retain(|u| shown(&u.account_id));
            json!({ "databases": databases, "databaseUsers": database_users })
        }
        "database_users.list" => {
            let owned = accounts_in_scope(store, aid_param, caller.as_ref())?;
            let mut users = store.list_database_users(aid_param)?;
            users.retain(|u| owned.as_ref().is_none_or(|o| o.contains(&u.account_id)));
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
                "customConfig": store.get_domain_custom_config(did)?,
            })
        }
        "domains.reverse_proxy.get" => {
            let did = req_str_param(params, "domainId", "domainId is required")?;
            let dom = store
                .get_domain_by_id(did)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
            json!({ "domain": dom, "upstream": dom.upstream, "proxy": dom.proxy })
        }
        "accounts.list_scoped" => {
            let caller = caller.as_ref().filter(|c| !c.is_mailbox).ok_or_else(|| {
                XpanelError::new(ErrorCode::Forbidden, "hosting account access is required")
            })?;
            let revision = store.authority()?.revision;
            let accounts = match &caller.principal {
                Principal::User { account_id, .. } => {
                    let account = store
                        .get_account_by_id(account_id)?
                        .filter(|a| a.status == AccountStatus::Active)
                        .ok_or_else(|| {
                            XpanelError::new(
                                ErrorCode::Forbidden,
                                "active hosting account access is required",
                            )
                        })?;
                    vec![account]
                }
                Principal::Reseller { id, .. } => {
                    store.list_stored_accounts(Some(&xpanel_state::AccountFilter {
                        owner_id: Some(Some(id.clone())),
                        ..Default::default()
                    }))?
                }
                Principal::Root { .. } => store.list_stored_accounts(None)?,
            };
            json!({ "accounts": accounts, "revision": revision })
        }
        "accounts.trash.list" => {
            if !caller
                .as_ref()
                .is_some_and(|c| c.is_root() && c.in_person())
            {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "a direct root session is required",
                ));
            }
            let revision = store.authority()?.revision;
            let imports = cpanel_imports::retained(held)?;
            let accounts: Vec<_> = held.list_stored_accounts(None)?.into_iter().filter_map(|a|{
                let trash = a.trash?;
                let count = imports.get(&a.id).copied().unwrap_or_default();
                Some(json!({"id": a.id, "username": a.username, "primaryDomain": a.primary_domain,
                            "movedAt": trash.moved_at, "wasSuspended": trash.was_suspended, "retainedImports": count, "restorePending": trash.restoring_revision.is_some()}))
            }).collect();
            json!({ "accounts": accounts, "revision": revision })
        }
        "accounts.admin.get" => {
            json!({ "accounts": store.list_stored_accounts(None)?, "revision": store.authority()?.revision })
        }
        "accounts.disk_quotas" => {
            let filter = reseller_id.as_ref().map(|rid| xpanel_state::AccountFilter {
                owner_id: Some(Some(rid.clone())),
                ..Default::default()
            });
            let accounts = store.list_stored_accounts(filter.as_ref())?;
            let quota_state = store.server_settings().get_quota_state()?;
            json!({ "accounts": accounts, "quotaState": quota_state })
        }
        "accounts.health" => {
            let q = params.get("query").and_then(Value::as_str).unwrap_or("");
            let names = account_health::requested_usernames(q)?;
            account_health::state_report(
                store,
                reseller_id.as_deref(),
                names.as_deref(),
                time::OffsetDateTime::now_utc(),
            )?
        }
        "accounts.preflight" => {
            let q = parse_query_map(params.get("query").and_then(Value::as_str).unwrap_or(""));
            workspace_views::build_accounts_preflight(held, caller.as_ref(), &q)?
        }
        "accounts.skeleton.get" => account_skeleton::view(store, reseller_id.as_deref())?,
        "accounts.web_templates.get" => {
            workspace_views::build_accounts_web_templates(store, reseller_id.as_deref())?
        }
        "accounts.enhancements.list" | "server.account_enhancements.get" => {
            account_enhancements::view(store, reseller_id.as_deref())?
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
            // The accounts in the Trash that keep a plan from being deleted; no list shows them.
            let trashed: Vec<_> = held
                .list_stored_accounts(None)?
                .into_iter()
                .filter(|a| {
                    a.trash.is_some() && (reseller_id.is_none() || a.owner_id == reseller_id)
                })
                .collect();
            let plans: Vec<Value> = scoped
                .iter()
                .map(|plan| {
                    let mut row = json!(plan);
                    row["trashedAccounts"] = trashed
                        .iter()
                        .filter(|a| a.plan_id == plan.id)
                        .map(|a| a.username.as_str())
                        .collect();
                    row
                })
                .collect();
            json!({ "plans": plans })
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
        "resellers.acl_lists.get" => json!({ "aclLists": store.list_reseller_acl_lists()? }),
        "resellers.web_stats.get" => {
            let rid = reseller_id.as_deref().ok_or_else(|| {
                XpanelError::new(ErrorCode::Forbidden, "a reseller caller is required")
            })?;
            web_stats::reseller_view(store, rid)?
        }
        "service_users.list" | "service_users.list_scoped" => {
            let mut users = store.list_service_users(aid_param)?;
            if let Some(aid) = aid_param
                && caller.as_ref().is_some_and(CallerContext::is_user)
            {
                let account = store
                    .get_account_by_id(aid)?
                    .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
                let disabled = disabled_plan_features(store, &account.plan_id)?;
                users.retain(|u| service_user_allowed(&u.services, &disabled));
                if let Some(team) = caller.as_ref().and_then(|c| c.team.as_ref())
                    && !team.roles.contains(&xpanel_core::TeamRole::Administrator)
                {
                    let holds = |role| team.roles.contains(&role);
                    let (mail, web) = (
                        holds(xpanel_core::TeamRole::Email),
                        holds(xpanel_core::TeamRole::Web),
                    );
                    users.retain(|u| {
                        (mail && u.services.email)
                            || (web && (u.services.ftp || u.services.webdisk))
                    });
                }
            }
            json!({ "serviceUsers": users })
        }
        "dns.zones.list" => {
            let zones: Vec<Value> = store
                .list_zones(aid_param)?
                .into_iter()
                .map(|z| {
                    let mut row = json!(z);
                    row["revision"] = json!(zone_revision(Some(&z)));
                    row
                })
                .collect();
            json!({ "zones": zones })
        }
        // Whose zone a name is: an account in the Trash still holds its zones, so no other
        // account takes one over.
        "dns.zones.holder" => {
            let zone = held.get_zone(req_str_param(params, "zone", "zone name is required")?)?;
            json!({ "saved": zone.is_some(), "accountId": zone.and_then(|z| z.account_id) })
        }
        "dns.dnssec.get" => {
            let zone = req_str_param(params, "zone", "zone name is required")?;
            let rollovers = dns_tools::read_rollovers(store, zone)?;
            dns_tools::dnssec_view(params["reply"]["view"].clone(), &rollovers)
        }
        "dns.dnssec.request" => {
            let zone = req_str_param(params, "zone", "zone name is required")?;
            dns_tools::dnssec_request(store, zone, body_of(params))?
        }
        "dns.zone_file.get" => dns_tools::zone_file(
            store,
            req_str_param(params, "zone", "zone name is required")?,
        )?,
        "dns.zone_file.preview" => dns_tools::zone_file_preview(
            store,
            req_str_param(params, "zone", "zone name is required")?,
            body_of(params),
        )?,
        "dns.mail_provider.preview" => dns_mail_providers::preview(
            store,
            req_str_param(params, "zone", "zone name is required")?,
            body_of(params),
        )?,
        "dns.templates.get" => {
            json!({ "templates": store.server_settings().list_dns_templates()? })
        }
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
            let saved = store.server_settings().read_or_default(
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
        "cron.preview" => {
            workspace_views::cron_preview(params.get("body").unwrap_or(&Value::Null))?
        }
        "dynamic_dns.list" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            dynamic_dns::view(store, aid)?
        }
        "backups.destinations.list" => {
            json!({ "destinations": store.server_settings().list_backup_destinations()? })
        }
        "backups.schedule.get" => workspace_views::backup_schedule_view(store)?,
        "backups.files.list" => {
            let reseller = match caller.as_ref().map(|c| &c.principal) {
                Some(Principal::Root { .. }) => None,
                Some(Principal::Reseller { id, .. }) => Some(id.clone()),
                _ => {
                    return Err(XpanelError::new(
                        ErrorCode::Forbidden,
                        "root or reseller role is required",
                    ));
                }
            };
            let accounts: Vec<Value> = store
                .list_stored_accounts(None)?
                .into_iter()
                .filter(|a| reseller.is_none() || a.owner_id == reseller)
                .map(|a| json!({ "username": a.username, "primaryDomain": a.primary_domain }))
                .collect();
            json!({ "accounts": accounts })
        }
        "backups.snapshots.accounts" => {
            // The accounts whose archives the caller may list; the agent lists the archives.
            let accounts: Vec<Value> = store
                .list_stored_accounts(None)?
                .into_iter()
                .filter(|a| match caller.as_ref().map(|c| &c.principal) {
                    Some(Principal::Root { .. }) => aid_param.is_none_or(|id| id == a.id),
                    Some(Principal::Reseller { id: rid, .. }) => {
                        a.owner_id.as_deref() == Some(rid.as_str())
                            && aid_param.is_none_or(|id| id == a.id)
                    }
                    Some(Principal::User { account_id, .. }) => &a.id == account_id,
                    _ => false,
                })
                .map(|a| json!({ "id": a.id, "username": a.username }))
                .collect();
            json!({ "accounts": accounts })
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
            let observed = params.get("_observedRuns").filter(|v| !v.is_null());
            let profiles = params
                .get("_profiles")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            workspace_views::build_backups_workspace(store, sub, observed, &profiles)?
        }
        "transfers.convert_addon.get" => account_moves::read_view(store)?,
        "transfers.convert_addon.preview" => account_moves::preview(
            held,
            params
                .get("body")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "a JSON object is required")
                })?,
        )?,
        "transfers.credentials.list" => workspace_views::build_transfers_credentials(store)?,
        // It leaves out the imports of the accounts in the Trash, so it must know them.
        "transfers.sessions.list" => workspace_views::build_transfers_sessions(held)?,
        "transfers.cpanel_imports.report" => cpanel_imports::report(store, params)?,
        "transfers.source.inventory" => {
            transfer_sessions::source_inventory(store, params.get("disk").unwrap_or(&Value::Null))?
        }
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
        "ips.list" => json!({
            "ips": match params["resellerId"].as_str() {
                None => store.get_ip_pool()?,
                Some(id) => workspace_views::reseller_ip_pool(store, id)?,
            }
        }),
        "ips.allocation" => held.account_ip_allocation(
            req_str_param(params, "planId", "planId is required")?,
            params.get("ownerId").and_then(Value::as_str),
        )?,
        "ips.usage" => workspace_views::build_ips_usage(held, params)?,
        "server.ips.overview" => workspace_views::build_server_ips_overview(store)?,
        "ips.ranges.get" => json!({ "ranges": store.get_ipv6_ranges()? }),
        "mail.ips.get" => serde_json::to_value(store.get_mail_ip_config()?).unwrap_or(Value::Null),
        "mail.domain_forwarders.list" | "mail.forwarders.list" | "mail.default_addresses.get" => {
            let c = caller.as_ref().ok_or_else(|| {
                XpanelError::new(ErrorCode::Unauthenticated, "authentication required")
            })?;
            match op {
                "mail.forwarders.list" => mail_routing::forwarders_list(store, c)?,
                "mail.domain_forwarders.list" => mail_routing::domain_forwarders_list(store, c)?,
                _ => mail_routing::default_addresses_get(store, c)?,
            }
        }
        "server.mailing_lists.list" => mail_routing::lists_admin_view(store)?,
        "mail.mailing_lists.list" | "mail.mailing_lists.moderation.get" => {
            let c = caller.as_ref().ok_or_else(|| {
                XpanelError::new(ErrorCode::Unauthenticated, "authentication required")
            })?;
            if op == "mail.mailing_lists.list" {
                mail_routing::lists_list(store, c)?
            } else {
                let id = req_str_param(params, "id", "mailing list id is required")?;
                mail_routing::lists_moderation_get(store, c, id)?
            }
        }
        "mail.filters.list"
        | "mail.filters.test"
        | "mail.vacation.get"
        | "mail.autoresponders.get" => {
            let c = caller.as_ref().ok_or_else(|| {
                XpanelError::new(ErrorCode::Unauthenticated, "authentication required")
            })?;
            let query = query_object(params);
            match op {
                "mail.filters.list" => mail_filters::list(store, c, &query)?,
                "mail.filters.test" => mail_filters::test(store, c, &query, body_of(params))?,
                "mail.vacation.get" => mail_responders::vacation_get(store, c)?,
                _ => mail_responders::autoresponders_get(store, c, &query)?,
            }
        }
        "webmail.mailing_lists.read" | "webmail.mailing_lists.admin_secret" => {
            let c = caller.as_ref().ok_or_else(|| {
                XpanelError::new(ErrorCode::Unauthenticated, "authentication required")
            })?;
            if op == "webmail.mailing_lists.read" {
                mail_routing::mailbox_lists_view(store, c)?
            } else {
                let list = req_str_param(params, "list", "the list address is required")?;
                mail_routing::mailbox_list_admin_secret(store, c, list)?
            }
        }
        "webmail.forwarders.read" => {
            let c = caller.as_ref().ok_or_else(|| {
                XpanelError::new(ErrorCode::Unauthenticated, "authentication required")
            })?;
            mail_routing::mailbox_forwarders_get(store, c)?
        }
        "mail.spam_settings.get" | "webmail.spam_preferences.read" => {
            let c = caller.as_ref().ok_or_else(|| {
                XpanelError::new(ErrorCode::Unauthenticated, "authentication required")
            })?;
            if op == "mail.spam_settings.get" {
                mail_spam::account_get(store, c, params)?
            } else {
                mail_spam::mailbox_get(store, c)?
            }
        }
        "mail.quarantine.context" => {
            let c = caller.as_ref().ok_or_else(|| {
                XpanelError::new(ErrorCode::Unauthenticated, "authentication required")
            })?;
            mail_quarantine::context(store, c, params)?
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
            let username = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?
                .username;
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
                    let domain = mbx.rsplit_once('@').map_or("", |(_, d)| d);
                    let enabled = store
                        .read_json_value(&xpanel_state::paths::account_mailbox_boxtrapper(
                            &username, domain, &mbx,
                        ))
                        .ok()
                        .flatten()
                        .and_then(|v| v.get("enabled").and_then(Value::as_bool))
                        .unwrap_or(false);
                    json!({ "mailbox": mbx, "enabled": enabled })
                })
                .collect();
            json!({ "mailboxes": mailboxes })
        }
        "account.mailx.archive.get"
        | "account.mailx.archive.retention"
        | "account.mailx.greylisting.get"
        | "account.mailx.routing.get"
        | "account.mailx.deliverability.get"
        | "account.mailx.deliverability.targets"
        | "account.mailx.domains.get"
        | "account.mailx.tools.get"
        | "account.mailx.lists.get"
        | "account.mailx.learn.check" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let body = &params["body"];
            match op {
                "account.mailx.archive.get" => account_mailx::archive_view(store, aid)?,
                "account.mailx.archive.retention" => {
                    json!({ "domain": account_mailx::retention_check(store, aid, body)? })
                }
                "account.mailx.greylisting.get" => account_mailx::greylist_view(store, aid)?,
                "account.mailx.routing.get" => account_mailx::routing_view(store, aid)?,
                "account.mailx.deliverability.get" => {
                    account_mailx::deliverability_view(store, aid)?
                }
                "account.mailx.deliverability.targets" => {
                    account_mailx::deliverability_targets(store, aid, body)?
                }
                "account.mailx.domains.get" => mail_domains::view(store, aid)?,
                "account.mailx.tools.get" => account_mailx::tools_view(store, aid)?,
                "account.mailx.lists.get" => account_mailx::lists_view(store, aid)?,
                _ => account_mailx::learn_check(store, aid, body)?,
            }
        }
        "mail.import_csv.preview" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let rows = params
                .get("rows")
                .and_then(Value::as_array)
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "rows are required"))?;
            mail_import::run(store, aid, rows, true, &MutationOptions::default())?
        }
        "server.mail_marketing.get" => mail_marketing::view(store)?,
        "server.mail_marketing.scan_domains" => json!(mail_marketing::scan_domains(store)?),
        "server.mail_marketing.starts_sending" => json!(mail_marketing::starts_sending(
            store,
            params["op"].as_str().unwrap_or(""),
            &params["body"],
        )?),
        "server.mail_marketing.message" => {
            mail_marketing::message(store, params["op"].as_str().unwrap_or(""), &params["body"])?
        }
        "server.mail_log.domains" => {
            let Some(Principal::Reseller { id: rid, .. }) = caller.as_ref().map(|c| &c.principal)
            else {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "administrator access is required",
                ));
            };
            let owned: HashSet<String> = store
                .list_stored_accounts(None)?
                .into_iter()
                .filter(|a| a.owner_id.as_deref() == Some(rid.as_str()))
                .map(|a| a.id)
                .collect();
            let domains: Vec<String> = store
                .list_domains(None)?
                .into_iter()
                .filter(|d| owned.contains(&d.account_id))
                .map(|d| d.name.to_ascii_lowercase())
                .collect();
            json!({ "domains": domains })
        }
        "server.mail_quality.get" => mail_quality::overview(store)?,
        "server.mail_quality.check" => mail_quality::targets(store, &params["body"])?,
        "server.mail_reports.send_limits.get" => mail_policy::send_limits_get(store)?,
        "server.mail_server.routing" => workspace_views::build_mail_routing_domains(store)?,
        "server.mailx.get" => mail_policy::view(held, params)?,
        "server.mailx.preview" => mail_policy::preview(held, params)?,
        "server.mailx.backups.list" => mail_policy::backups_list(store)?,
        "server.mailx.backups.get" => mail_policy::backup_get(store, params)?,
        "team.list" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            team_view(store, aid)?
        }
        "announcements.for_account" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            announcements::for_account(store, aid)?
        }
        "server.announcements.list" => announcements::view(store)?,
        "server.themes.list" => theme_packages::view(store)?,
        "server.themes.package" => {
            theme_packages::package(store, req_str_param(params, "id", "theme id is required")?)?
        }
        "ui.theme_stylesheet" => {
            theme_packages::stylesheet(store, req_str_param(params, "id", "theme id is required")?)?
        }
        "server.plan_features.plugins" => plugin_generator::plan_features(store)?,
        "plugins.for_account" | "plugins.icon" => {
            let aid = caller
                .as_ref()
                .and_then(CallerContext::account_id)
                .ok_or_else(|| {
                    XpanelError::new(
                        ErrorCode::Forbidden,
                        "hosting account owner access is required",
                    )
                })?;
            let account = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            let disabled = disabled_plan_features(store, &account.plan_id)?;
            if op == "plugins.icon" {
                plugin_generator::account_icon(
                    store,
                    &disabled,
                    req_str_param(params, "plugin", "plugin name is required")?,
                    req_str_param(params, "item", "plugin item is required")?,
                )?
            } else {
                plugin_generator::account_items(store, &disabled)?
            }
        }
        "server.plugins.package" => plugin_generator::package(
            store,
            req_str_param(params, "name", "plugin name is required")?,
        )?,
        "server.plugins.list" => store
            .server_settings()
            .read_or_default("plugins/installed.json", json!({ "plugins": [] }))?,
        "autossl.scheduler" => workspace_views::build_autossl_scheduler(store)?,
        "applications.list" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            applications::list(store, aid)?
        }
        "site_copies.list" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            site_copies::list(store, aid)?
        }
        "cache.project" | "account.edge_cache.get" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            edge_cache::view(store, aid)?
        }
        "account.waf.get" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            workspace_views::build_account_waf(store, aid)?
        }
        "account.ip_blocker.get" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            ip_blocker::view(store, aid)?
        }
        "account.php_ini.get" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let query = params["query"].as_str().unwrap_or("");
            let domain_id = query
                .split('&')
                .find_map(|pair| pair.strip_prefix("domainId="))
                .filter(|id| !id.is_empty());
            server_php::account_ini_get(store, aid, domain_id)?
        }
        "account.php_ini.preview" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            server_php::account_ini_preview(store, aid, body_of(params))?
        }
        "account.proxy_projects.list" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            proxy_projects::view(store, aid, &proxy_projects::runtime_ports_of(params))?
        }
        "account.proxy_projects.get" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let id = req_str_param(params, "id", "project id is required")?;
            proxy_projects::get(store, aid, id, &proxy_projects::runtime_ports_of(params))?
        }
        "account.proxy_rules.list" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            nginx_proxy::account_view(
                store,
                aid,
                &proxy_projects::runtime_ports_of(params),
                params.get("target").and_then(Value::as_str),
            )?
        }
        "account.web_disk" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            workspace_views::build_account_web_disk(store, aid)?
        }
        "ftp.anonymous.get" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            ftp_anonymous::view(store, aid)?
        }
        "logs.settings.get" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let acc = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            let defaults = log_archive_defaults(store)?;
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
        "dav.connection_info" => {
            let aid = aid_param.unwrap_or("global");
            workspace_views::build_dav_connection_info(store, aid)?
        }
        "developer.account.get" => workspace_views::build_developer_surface("xpanel")?,
        "developer.admin.get" => workspace_views::build_developer_surface("xwhm")?,
        "developer.functions" => {
            let surface = params
                .get("surface")
                .and_then(Value::as_str)
                .unwrap_or("xpanel");
            workspace_views::build_developer_surface(surface)?
        }
        "panel.branding.get" => {
            serde_json::to_value(store.get_panel_branding()?).unwrap_or(Value::Null)
        }
        "panel.settings.get" => {
            serde_json::to_value(store.get_panel_settings()?).unwrap_or(Value::Null)
        }
        "panel.languages.list" => panel_languages::view(store)?,
        "panel.languages.catalog_read" => {
            panel_languages::catalog_read(store, params["tag"].as_str().unwrap_or_default())?
        }
        "panel.whmcs.get" => build_whmcs_response(store, None)?,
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
        "snapshot.overview" => {
            let snap = store.read_snapshot()?;
            json!({
                "checksum": held.read_snapshot()?.checksum,
                "revision": snap.revision,
                "accounts": snap.accounts.len(),
                "resellers": snap.resellers.len(),
                "plans": snap.plans.len(),
                "domains": snap.domains.len(),
                "zones": snap.zones.len(),
                "certificates": snap.certificates.len(),
            })
        }
        "server.settings.get" => server_settings::get(store)?,
        "server.tweak_settings.get" => tweak_settings::view(store)?,
        "server.settings_index" => {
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
        "server.ftp.settings.get" => server_settings::ftp_get(store)?,
        "server.ssh.get" => workspace_views::build_server_ssh(store)?,
        "server.dns_cluster.get" => dns_cluster::view(store)?,
        "server.account_templates.list" => account_templates::view(store)?,
        "server.config_as_code.export" => config_as_code::export(store)?,
        "server.plugins.generate" => plugin_generator::generate(
            store,
            body_of(params).as_object().ok_or_else(|| {
                XpanelError::new(ErrorCode::Validation, "a JSON object is required")
            })?,
        )?,
        "server.config_as_code.preview" => config_as_code::preview(store, body_of(params))?,
        "server.default_index.get" => default_index::list(store)?,
        "server.default_index.sub" => default_index::detail(store, params)?,
        "server.default_index.preview" => default_index::preview(store, params)?,
        "server.demo_mode.get" => demo_mode::view(store)?,
        "server.dns_tools.get" => dns_tools::overview(store)?,
        "server.dns_tools.ttl_preview" => dns_tools::ttl_preview(store, body_of(params))?,
        "server.dns_ops.mail_auth.get" => store
            .server_settings()
            .read_or_default(dns_tools::MAIL_AUTH_FILE, json!({ "job": null }))?,
        "server.dns.nameserver_report" => dns_tools::nameserver_report(store)?,
        "server.error_reporting.get" => integrations::error_reporting_view(store)?,
        "server.file_sharing.get" => workspace_views::build_server_file_sharing(store)?,
        "server.file_sharing.links.list" => {
            let doc = store
                .server_settings()
                .read_or_default("file-sharing/links.json", json!({ "links": [] }))?;
            let revision = panel_config_revision("file-share-links", &doc);
            let now_iso = now_iso_utc();
            let trashed: HashSet<String> = held
                .list_stored_accounts(None)?
                .into_iter()
                .filter(|a| a.trash.is_some())
                .map(|a| a.id)
                .collect();
            let raw_links = doc
                .get("links")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let links: Vec<Value> = raw_links
                .into_iter()
                .filter(|row| match (aid_param, row["accountId"].as_str()) {
                    (Some(aid), account) => account == Some(aid),
                    (None, account) => !account.is_some_and(|id| trashed.contains(id)),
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
        "server.hooks.list" => lifecycle_hooks::view(store)?,
        "server.integrations.get" => integrations::webhooks_view(store)?,
        "server.metrics_export.get" => integrations::metrics_export_view(store)?,
        "server.nginx_proxy.get" => workspace_views::build_server_nginx_proxy(store)?,
        "server.nginx_proxy.domain.get" => nginx_proxy::domain_view(
            store,
            req_str_param(params, "domain", "domain is required")?,
        )?,
        "server.notification_templates.get" => xpanel_state::notification_templates::view(store)?,
        "server.notification_templates.preview" => {
            xpanel_state::notification_templates::preview(store, params)?
        }
        "server.ops.domain_forwards.list" => domain_forwards::list_view(store)?,
        "server.ops.maintenance_schedule.get" => server_network::maintenance_view(store)?,
        "server.ops.panel_tls.get" => server_network::panel_tls_view(store)?,
        "server.ops.resolvers.get" => dns_tools::resolvers_view(store)?,
        "server.ops.role_profile.get" | "server.ops.service_selection.get" => {
            server_network::roles_view(store)?
        }
        "server.ops.system_mail.get" => mail_policy::system_mail_get(store)?,
        "server.ops.update_preferences.get" => {
            update_preferences_view(&UpdatePreferences::from_saved(
                store
                    .server_settings()
                    .read_value_if_exists(update_policy::PREFERENCES_FILE)?
                    .as_ref(),
            ))
        }
        "server.registered_apps.list" => registered_apps::list(store)?,
        "server.registered_apps.visible" => {
            match reseller_id.as_deref() {
                None => registered_apps::visible(store, None)?,
                // A reseller without a saved record holds no privilege.
                Some(id) => match store.get_reseller(id)? {
                    Some(reseller) => registered_apps::visible(store, Some(&reseller))?,
                    None => json!([]),
                },
            }
        }
        "server.remote_service_ips.get" => server_network::remote_ips_view(store)?,
        "server.applications.get" => applications::withheld(store)?,
        "server.support.contact" => workspace_views::support_contact(store)?,
        "server.web_stats.get" => web_stats::server_view(store)?,
        "server.sec.dispatch" => {
            let path = params.get("path").and_then(Value::as_str).unwrap_or("");
            let client_addr = params.get("clientAddr").cloned().unwrap_or(Value::Null);
            match path {
                "waf" => build_sec_waf_response(store)?,
                "waf/sites" => build_sec_waf_sites_response(store)?,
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
                "fpm-summary" => server_php::fpm_summary(store)?,
                "pool-defaults" => server_php::pool_defaults_get(store)?,
                "ini" => server_php::ini_get(
                    store,
                    params["query"]
                        .as_str()
                        .unwrap_or("")
                        .split('&')
                        .find_map(|pair| pair.strip_prefix("version=")),
                )?,
                "ini/preview" => server_php::ini_preview(store, body_of(params))?,
                "manage" => server_php::manage_view(store, &params["_observedPhp"])?,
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
        "server.databases.access_hosts.get" => server_databases::access_hosts_get(store)?,
        "server.databases.settings.get" => server_databases::settings_get(store)?,
        "server.databases.phpmyadmin_access.get" => {
            server_databases::phpmyadmin_access_get(store, &params["host"])?
        }
        "server.databases.postgresql.without_role" => json!(
            store
                .accounts_without_postgresql_role()?
                .into_iter()
                .map(|a| a.username)
                .collect::<Vec<_>>()
        ),
        other => {
            return Err(XpanelError::new(
                ErrorCode::NotFound,
                format!("unsupported store read operation: {other}"),
            ));
        }
    };
    Ok(val)
}

/// Creates the primary domain's zone with the standard web and mail records, as cPanel does,
/// unless a zone of that name already exists. Without configured nameservers no zone can be
/// valid, so none is made and the reply says why.
/// The spf, dkim and dmarc creation options: each 0 or 1, on by default; DMARC needs both others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MailAuthOptions {
    spf: bool,
    dmarc: bool,
}

fn parse_mail_auth_options(body: &Value) -> xpanel_core::Result<MailAuthOptions> {
    let flag = |key: &str| match body.get(key) {
        None | Some(Value::Null) => Ok(true),
        Some(v) if v.as_u64() == Some(1) => Ok(true),
        Some(v) if v.as_u64() == Some(0) => Ok(false),
        Some(_) => Err(XpanelError::new(
            ErrorCode::Validation,
            "spf, dkim and dmarc must be 0 or 1",
        )),
    };
    let (spf, dkim, dmarc) = (flag("spf")?, flag("dkim")?, flag("dmarc")?);
    if dmarc && !(spf && dkim) {
        let mut err = XpanelError::new(ErrorCode::Validation, "DMARC requires SPF and DKIM");
        err.detail
            .insert("reason".to_owned(), json!("dmarc_requires_spf_dkim"));
        return Err(err);
    }
    Ok(MailAuthOptions { spf, dmarc })
}

/// The IPv4 of a new account: a literal `ipv4`, or the `ipAssignment` mode (`shared`, or
/// `dedicated` with an optional pool entry), checked by the account address rules. Without
/// either the store gives the server default.
fn resolve_create_ipv4(
    store: &StateStore,
    body: &Value,
    owner_id: Option<&str>,
    plan_id: &str,
) -> xpanel_core::Result<Option<String>> {
    use xpanel_state::account_moves::{IpAssignment, IpRequest};
    let invalid = || XpanelError::new(ErrorCode::Validation, "invalid IP assignment request");
    let assignment = match body.get("ipAssignment") {
        None | Some(Value::Null) => None,
        Some(Value::String(mode)) => match mode.as_str() {
            "shared" => Some(IpAssignment::Shared),
            "dedicated:auto" => Some(IpAssignment::Dedicated(None)),
            _ => return Err(invalid()),
        },
        Some(Value::Object(m)) => {
            let mode = m.get("mode").and_then(Value::as_str);
            if m.keys()
                .any(|k| k != "mode" && !(k == "poolId" && mode == Some("dedicated")))
            {
                return Err(invalid());
            }
            match (mode, m.get("poolId")) {
                (Some("shared"), None) => Some(IpAssignment::Shared),
                (Some("dedicated"), None) => Some(IpAssignment::Dedicated(None)),
                (Some("dedicated"), Some(Value::String(id))) if routes::is_canonical_uuid(id) => {
                    Some(IpAssignment::Dedicated(Some(id.clone())))
                }
                _ => return Err(invalid()),
            }
        }
        Some(_) => return Err(invalid()),
    };
    let ipv4 = opt_str_param(body, "ipv4");
    if assignment.is_none() && ipv4.is_none() {
        return Ok(None);
    }
    let request = IpRequest {
        assignment,
        ipv4,
        ..IpRequest::default()
    };
    Ok(Some(
        store
            .resolve_new_account_ips(owner_id, plan_id, &request)?
            .ipv4,
    ))
}

/// The new account's zone: the default records, plus the records of its plan's account template
/// (`template`, from `account_templates::records_for_new_account`).
fn provision_default_zone(
    store: &StateStore,
    account: &xpanel_state::StoredAccount,
    mail_auth: MailAuthOptions,
    template: Option<&[Value]>,
) -> xpanel_core::Result<Value> {
    if store.get_zone(&account.primary_domain)?.is_some() {
        if template.is_some() {
            return Err(XpanelError::new(
                ErrorCode::Conflict,
                "a DNS zone for this domain already exists, so the plan template cannot add its records",
            ));
        }
        return Ok(json!({ "state": "existing" }));
    }
    let server = store.get_server_settings()?.map(|s| s.settings);
    // Like cPanel, a reseller's accounts use the reseller's own nameservers when it has them.
    let reseller_ns = match &account.owner_id {
        Some(owner) => store
            .get_reseller(owner)?
            .map(|r| r.nameservers)
            .unwrap_or_default(),
        None => Vec::new(),
    };
    let nameservers = if reseller_ns.is_empty() {
        server
            .as_ref()
            .map(|s| s.nameservers.clone())
            .unwrap_or_default()
    } else {
        reseller_ns
    };
    // A plan template always gets its zone: without nameservers it names the domain's own, as
    // its preview does.
    let nameservers = match (nameservers.is_empty(), template) {
        (true, None) => {
            return Ok(json!({ "state": "skipped", "reason": "no nameservers are configured" }));
        }
        (true, Some(_)) => vec![
            format!("ns1.{}", account.primary_domain),
            format!("ns2.{}", account.primary_domain),
        ],
        (false, _) => nameservers,
    };
    let hostmaster = server
        .as_ref()
        .map(|s| s.admin_email.clone())
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| account.contact_email.clone());
    let records = xpanel_os::dns::default_zone_records(&xpanel_os::dns::DefaultZoneOptions {
        zone: account.primary_domain.clone(),
        ipv4: account.ipv4.clone(),
        ipv6: account.ipv6.clone(),
        nameservers,
        hostmaster,
        serial: None,
        mx_host: None,
        with_mail: true,
        spf_extra: None,
    })?;
    let mut records = records;
    if let Some(template) = template {
        let defaults = records.len();
        let mut inputs: Vec<xpanel_os::types::RecordInput> = records
            .iter()
            .map(|r| xpanel_os::types::RecordInput {
                zone: r.zone.clone(),
                name: r.name.clone(),
                record_type: r.record_type.as_str().to_owned(),
                ttl: r.ttl,
                content: r.content.clone(),
                priority: r.priority,
            })
            .collect();
        inputs.extend(account_templates::account_records(
            template,
            &account.primary_domain,
            &account.ipv4,
            account.ipv6.as_deref(),
        ));
        let checked = xpanel_os::dns::validate_zone(&inputs).map_err(|e| {
            XpanelError::with_detail(
                ErrorCode::PreconditionFailed,
                "the account exists but its plan template records do not form a valid zone",
                BTreeMap::from([
                    ("stateChanged".to_owned(), json!(true)),
                    ("cause".to_owned(), json!(e.message)),
                ]),
            )
        })?;
        records.extend(checked.into_iter().skip(defaults));
    }
    let mut serial = 0;
    let mut out = Vec::new();
    for r in records {
        // The creation request turned these mail records off for the new zone.
        let txt = r.record_type == xpanel_os::ZoneRecordType::Txt;
        if txt
            && ((!mail_auth.spf && r.content.contains("v=spf1"))
                || (!mail_auth.dmarc && r.content.contains("v=DMARC1")))
        {
            continue;
        }
        if r.record_type == xpanel_os::ZoneRecordType::Soa {
            serial = r
                .content
                .split_whitespace()
                .nth(2)
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            continue;
        }
        let r#type = serde_json::from_value(Value::String(r.record_type.as_str().to_owned()))
            .map_err(|_| {
                XpanelError::new(ErrorCode::Validation, "unsupported default record type")
            })?;
        out.push(xpanel_state::DnsRecord {
            id: Uuid::new_v4().to_string(),
            zone: account.primary_domain.clone(),
            name: r.name,
            r#type,
            ttl: r.ttl,
            content: r.content,
            priority: r.priority,
        });
    }
    store.upsert_zone(
        &xpanel_state::DnsZoneState {
            id: Uuid::new_v4().to_string(),
            account_id: Some(account.id.clone()),
            name: account.primary_domain.clone(),
            serial,
            records: out,
            replica: None,
        },
        &MutationOptions::default(),
    )?;
    Ok(json!({ "state": "created" }))
}

/// `GET /api/auth/ui-preferences`: the caller's saved theme choice, the built-in themes and every
/// valid installed theme package, and the stylesheet the interface loads for the choice (none for
/// a built-in theme). No choice, or a saved package that was deleted or no longer validates
/// (`invalid`), falls back to the default theme, `tools-grid`.
fn ui_preferences_view(store: &StateStore, raw: Option<&Value>) -> xpanel_core::Result<Value> {
    let choices = theme_packages::choices(store)?;
    let saved = raw
        .and_then(|r| r.get("uiTheme"))
        .and_then(Value::as_str)
        .and_then(|t| choices.iter().find(|c| c.id == t));
    let active = saved.unwrap_or(&choices[0]);
    Ok(json!({
        "state": match (raw, saved) {
            (None, _) => "default",
            (Some(_), Some(_)) => "saved",
            (Some(_), None) => "invalid",
        },
        "uiTheme": active.id,
        "stylesheet": active.stylesheet,
        "choices": choices
            .iter()
            .map(|c| match &c.label {
                Some(label) => json!({ "id": c.id, "label": label }),
                None => json!({ "id": c.id }),
            })
            .collect::<Vec<_>>(),
        "revision": panel_config_revision("ui-preferences", raw.unwrap_or(&Value::Null)),
        "updatedAt": raw.and_then(|r| r.get("updatedAt")).cloned().unwrap_or(Value::Null),
    }))
}

/// The saved state a mutation replaced, put back when applying it to the host fails.
enum StateUndo {
    Record(proxy_projects::Undo),
    Settings(Box<server_settings::Undo>),
    PhpVersion(server_php::VersionUndo),
}

impl StateUndo {
    fn saved(self, store: &StateStore) -> xpanel_core::Result<Self> {
        Ok(match self {
            Self::Record(u) => Self::Record(u.saved(store)?),
            Self::Settings(u) => Self::Settings(Box::new(u.saved(store)?)),
            Self::PhpVersion(u) => Self::PhpVersion(u.saved(store)?),
        })
    }

    fn restore(&self, store: &StateStore) -> xpanel_core::Result<bool> {
        match self {
            Self::Record(u) => u.restore(store),
            Self::Settings(u) => u.restore(store),
            Self::PhpVersion(u) => u.restore(store),
        }
    }
}

/// The changes that say when a disk limit is not in force: any other one would only repeat it.
fn sets_disk_limit(op: &str) -> bool {
    op.starts_with("accounts.") || op.starts_with("plans.")
}

fn host_warnings_for(op: &str, applied: &Value, usernames: &BTreeSet<String>) -> Vec<Value> {
    let of_change = |key: &str| {
        applied[key].as_array().into_iter().flatten().filter(|f| {
            f["username"]
                .as_str()
                .is_some_and(|u| usernames.contains(u))
        })
    };
    let mut warnings: Vec<Value> = of_change("accountUnitFailures")
        .map(|f| json!({ "code": "account_part_failed", "unit": f["unit"], "message": f["message"] }))
        .collect();
    if sets_disk_limit(op) {
        let mut gaps: BTreeMap<(&str, Option<&str>), Vec<&str>> = BTreeMap::new();
        for gap in of_change("diskLimitGaps") {
            let why = (
                gap["reason"].as_str().unwrap_or_default(),
                gap["message"].as_str(),
            );
            gaps.entry(why)
                .or_default()
                .extend(gap["username"].as_str());
        }
        warnings.extend(gaps.into_iter().map(|((reason, message), usernames)| {
            json!({ "code": "disk_limit_not_in_force", "reason": reason, "message": message, "usernames": usernames })
        }));
    }
    warnings
}

/// Why the change of a database, a database user or its remote hosts is not in MariaDB. Moving an
/// account to the trash or out of it takes and gives rights there too. For every other change what
/// waits there is not its own and does not fail it.
fn untaken_databases<'a>(op: &str, outcome: &'a Value) -> Option<&'a str> {
    let of_databases = op.starts_with("databases.")
        || op.starts_with("database_users.")
        || matches!(
            op,
            "accounts.trash" | "accounts.restore" | "applications.add"
        );
    if !of_databases {
        return None;
    }
    outcome["databasesWaiting"].as_str()
}

/// False for mutations of panel-only data (branding, preferences, team, audit settings…) that
/// the host never reads; every other mutation is applied to the host before the request answers.
fn mutation_applies_to_host(op: &str) -> bool {
    // The firewall never refuses an address that is admitted to xWHM.
    if op == "panel_access.put" {
        return true;
    }
    const PANEL_ONLY_PREFIXES: &[&str] = &[
        "panel.",
        "panel_access.",
        "team.",
        "setup.",
        "logs.",
        "ui_preferences.",
        "server.themes.",
        "server.plugins.",
        "server.registered_apps.",
        "personal_preferences.",
        "admin_preferences.",
        "admin_notifications.",
        "feature_lists.create",
        "feature_lists.delete",
        "admin_favorites.",
        "announcements.",
        "server.announcements.",
        "account.pg.",
        "dynamic_dns.",
        // The cluster file names members; zones move through the host agent's own passes.
        "server.dns_cluster.",
        "backups.",
        "transfers.sessions.",
        // One request applies all that an in-place run saved or took out.
        "transfers.inplace_imports.",
        "accounts.skeleton.",
        "mail.marketing.",
        "account.git.",
    ];
    const PANEL_ONLY_OPS: &[&str] = &[
        "account.preferences.update",
        "resellers.acl_lists.put",
        "resellers.acl_lists.delete",
        "resellers.acl_lists.apply",
        "mail.mailing_lists.password",
        "server.mailing_lists.password",
        "webmail.mailing_lists.admin_signin",
        "server.databases.access_hosts.put",
        "server.demo_mode.put",
        "server.file_sharing.put",
        "server.notification_templates.save",
        "server.notification_templates.reset",
        "server.integrations.put",
        "server.metrics_export.put",
        "server.error_reporting.put",
        "server.applications.put",
        "dns.dnssec.post",
        "server.ops.resolvers.put",
        "server.mail_reports.send_limits.put",
        "server.account_enhancements.put",
        "accounts.enhancements.set",
        "site_copies.record",
        "applications.job",
        "server.mailx.backups.create",
        "transfers.cpanel_imports.create",
        "transfers.cpanel_imports.fetch",
        "transfers.cpanel_imports.account",
        "transfers.cpanel_imports.put",
        "transfers.cpanel_imports.discard",
        "transfers.cpanel_imports.stop",
        "transfers.cpanel_imports.sync",
        "transfers.cpanel_imports.complete",
    ];
    !PANEL_ONLY_PREFIXES.iter().any(|p| op.starts_with(p)) && !PANEL_ONLY_OPS.contains(&op)
}

/// Records certificate material the agent checked and wrote under `certificate.id`, read from
/// the paths the web and mail configuration use. An upload is never renewed; one an ACME issuer
/// signed at the source keeps renewing here, as AutoSSL renews an ACME lineage in place.
/// Records the certificate the agent wrote for `domain_name` and has the site serve it.
fn bind_certificate(
    store: &StateStore,
    account_id: &str,
    domain_name: &str,
    params: &Value,
    acme: bool,
    opts: &MutationOptions,
) -> xpanel_core::Result<StoredCertificate> {
    let domain = store
        .list_domains(Some(account_id))?
        .into_iter()
        .find(|d| d.name.eq_ignore_ascii_case(domain_name))
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
    let saved = save_uploaded_certificate(store, Some(account_id), params, acme, opts)?;
    store.update_domain(
        &domain.id,
        &DomainPatch {
            certificate_id: Some(Some(saved.id.clone())),
            ..DomainPatch::default()
        },
        &MutationOptions::default(),
    )?;
    Ok(saved)
}

fn save_uploaded_certificate(
    store: &StateStore,
    account_id: Option<&str>,
    params: &Value,
    acme: bool,
    opts: &MutationOptions,
) -> xpanel_core::Result<StoredCertificate> {
    let missing = || {
        XpanelError::new(
            ErrorCode::ServiceUnavailable,
            "the agent did not report the certificate",
        )
    };
    let cert = params
        .get("certificate")
        .filter(|c| c.is_object())
        .ok_or_else(missing)?;
    let id = cert.get("id").and_then(Value::as_str).ok_or_else(missing)?;
    let names: Vec<String> = cert
        .get("names")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .ok_or_else(missing)?;
    let (cert_path, key_path) = xpanel_os::web::cert_paths(id)?;
    store.upsert_certificate(
        &NewCertificate {
            id: Some(id.to_owned()),
            account_id: account_id.map(str::to_owned),
            source: if acme {
                CertificateSource::Acme
            } else {
                CertificateSource::Upload
            },
            // A wildcard name is issued only over DNS.
            challenge: acme.then(|| {
                if names.iter().any(|n| n.starts_with("*.")) {
                    xpanel_state::AcmeChallenge::Dns01
                } else {
                    xpanel_state::AcmeChallenge::Http01
                }
            }),
            names,
            not_before: opt_str_param(cert, "notBefore"),
            not_after: req_str_param(cert, "notAfter", "the agent did not report the expiry")?
                .to_owned(),
            auto_renew: acme,
            cert_path,
            key_path,
            chain_path: None,
            fingerprint_sha256: opt_str_param(cert, "fingerprintSha256"),
        },
        opts,
    )
}

/// Unbinds a certificate from its domains, then removes its record. The files stay on disk and
/// nothing is revoked at the issuer.
fn remove_certificate(
    store: &StateStore,
    id: &str,
    opts: &MutationOptions,
) -> xpanel_core::Result<Value> {
    // The caller's revision guards the first write; later writes follow from it.
    let mut opts = opts.clone();
    let mut unbound = Vec::new();
    for domain in store
        .list_domains(None)?
        .into_iter()
        .filter(|d| d.certificate_id.as_deref() == Some(id))
    {
        store.update_domain(
            &domain.id,
            &DomainPatch {
                certificate_id: Some(None),
                ..DomainPatch::default()
            },
            &opts,
        )?;
        opts = MutationOptions::default();
        unbound.push(domain.name);
    }
    store.delete_certificate(id, &opts)?;
    Ok(json!({
        "ok": true,
        "removedCertificateId": id,
        "unboundDomains": unbound,
        "application": {
            "scope": "stored_configuration",
            "servedTlsVerified": false,
            "revocationPerformed": false,
        },
    }))
}

/// The account's own limits after `body`. Only the keys sent change: a value sets the override,
/// null clears it.
fn merged_account_limits(
    account: &xpanel_state::StoredAccount,
    body: &Value,
) -> xpanel_core::Result<Option<AccountLimits>> {
    let patch: AccountLimits = serde_json::from_value(body.clone()).map_err(|e| {
        XpanelError::new(
            ErrorCode::Validation,
            format!("invalid account limits: {e}"),
        )
    })?;
    xpanel_state::validate::validate_account_limits(&patch)?;
    let mut merged = account.limits.clone().unwrap_or_default();
    for (current, sent) in [
        (&mut merged.resources, patch.resources),
        (&mut merged.caps, patch.caps),
    ] {
        let Some(sent) = sent else { continue };
        let map = current.get_or_insert_with(Default::default);
        for (key, value) in sent {
            match value {
                Some(limit) => map.insert(key, Some(limit)),
                None => map.remove(&key),
            };
        }
    }
    xpanel_state::validate::validate_account_limits(&merged)
}

/// A reseller record lives by the login of its account, so the access goes before the account.
fn assert_no_reseller_access(store: &StateStore, account_id: &str) -> xpanel_core::Result<()> {
    if let Some(account) = store.get_account_by_id(account_id)?
        && store.get_reseller_by_username(&account.username)?.is_some()
    {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "the account has reseller access; remove it on the Resellers page first",
        ));
    }
    Ok(())
}

fn dispatch_store_mutate(
    store: &StateStore,
    caller: &CallerContext,
    op: &str,
    params: &Value,
) -> xpanel_core::Result<Value> {
    let body = body_of(params);
    let opts = mutation_opts_from(caller, params);

    match op {
        "ui_preferences.put" => {
            let rel = preference_state_path(store, caller, Preference::Ui)?;
            let current = ui_preferences_view(store, store.read_json_value(&rel)?.as_ref())?;
            let obj = body
                .as_object()
                .filter(|o| o.len() == 2 && o.contains_key("expectedRevision"))
                .ok_or_else(|| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        "exactly uiTheme and expectedRevision are required",
                    )
                })?;
            if obj.get("expectedRevision") != current.get("revision") {
                return Err(XpanelError::new(
                    ErrorCode::Conflict,
                    "UI preferences changed; reload before saving",
                ));
            }
            let choices = theme_packages::choices(store)?;
            let theme = obj
                .get("uiTheme")
                .and_then(Value::as_str)
                .filter(|t| choices.iter().any(|c| c.id == *t))
                .ok_or_else(|| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        "uiTheme must be a registered UI theme",
                    )
                })?;
            store.write_json(
                &rel,
                &json!({ "uiTheme": theme, "updatedAt": now_iso_utc() }),
                0o640,
                &opts,
            )?;
            ui_preferences_view(store, store.read_json_value(&rel)?.as_ref())
        }
        "personal_preferences.put" => {
            let rel = preference_state_path(store, caller, Preference::Personal)?;
            let existing = store.read_json_value(&rel)?;
            let current_view = personal_preferences_view(store, existing.clone())?;
            let current_rev = current_view
                .get("revision")
                .and_then(Value::as_str)
                .unwrap_or("");
            check_cas_hex(
                params,
                current_rev,
                "preferences changed; reload before saving",
            )?;
            const FIELDS: [&str; 3] = ["locale", "notifications", "timeZone"];
            let sent = body.as_object().cloned().unwrap_or_default();
            if let Some(unknown) = sent
                .keys()
                .find(|k| !FIELDS.contains(&k.as_str()) && *k != "expectedRevision")
            {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    format!("unknown preference {unknown}"),
                ));
            }
            let mut saved_obj = existing
                .as_ref()
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            saved_obj.extend(sent);
            saved_obj.retain(|k, _| FIELDS.contains(&k.as_str()));
            saved_obj.insert("updatedAt".to_owned(), Value::String(now_iso_utc()));
            let next = Value::Object(saved_obj);
            store.write_json(&rel, &next, 0o640, &opts)?;
            personal_preferences_view(store, Some(next))
        }
        "admin_preferences.put" => {
            let pid = caller.principal_id().to_ascii_lowercase();
            let rel = preference_state_path(store, caller, Preference::Admin)?;
            let existing = store.read_json_value(&rel)?;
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
            store.write_setting_json(&rel, &record, 0o600)?;
            Ok(admin_preferences_view(Some(record), &pid))
        }
        "admin_favorites.put" => {
            let rel = preference_state_path(store, caller, Preference::Favorites)?;
            let saved = admin_home::favorites(body)?;
            store.write_setting_json(&rel, &saved, 0o600)?;
            Ok(saved)
        }
        "admin_notifications.read" => {
            let rel = preference_state_path(store, caller, Preference::Notifications)?;
            let marks = admin_home::mark_read(store.read_json_value(&rel)?.as_ref(), body)?;
            store.write_setting_json(&rel, &marks, 0o600)?;
            Ok(json!({ "read": body["ids"] }))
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
                "context": { "accountId": acc.id },
                "preferences": { "contactEmail": acc.contact_email },
                "revision": next_rev,
            }))
        }
        "transfers.cpanel_imports.create" => cpanel_imports::create(store, caller, body),
        "transfers.cpanel_imports.fetch" => cpanel_imports::fetch_create(store, caller, body),
        "transfers.cpanel_imports.account" => cpanel_imports::account_create(store, caller, body),
        "transfers.cpanel_imports.put" => cpanel_imports::put(store, params),
        "transfers.cpanel_imports.discard" => cpanel_imports::discard(store, params),
        "transfers.cpanel_imports.stop" => cpanel_imports::server_move::stop_queue(store, body),
        "transfers.cpanel_imports.sync" => cpanel_imports::sync_start(store, params),
        "transfers.cpanel_imports.switch" => cpanel_imports::switch(store, params, &opts),
        "transfers.cpanel_imports.import" => cpanel_imports::import(store, params),
        "transfers.inplace_imports.import" => {
            cpanel_imports::inplace::import(store, caller.username(), params)
        }
        "transfers.inplace_imports.certificates" => cpanel_imports::certificates(store, params),
        "transfers.inplace_imports.settle" => cpanel_imports::inplace::settle(store, params),
        "transfers.inplace_imports.forget" => cpanel_imports::inplace::forget(store, params),
        "transfers.cpanel_packages.import" => cpanel_imports::import_packages(store, params),
        "transfers.cpanel_settings.apply" => cpanel_settings::apply(store, params, &opts),
        "transfers.accounts.import" => transfer_runs::import_account(store, params),
        "transfers.accounts.certificates" => transfer_runs::bind_certificates(store, params),
        "transfers.accounts.tasks" => transfer_runs::switch_tasks(store, params, &opts),
        "transfers.live.freeze" => live_transfer::freeze(store, params, &opts),
        "transfers.live.cutover" => live_transfer::cutover(store, params, &opts),
        "transfers.live.revert" => live_transfer::revert(store, params, &opts),
        "standby.open" => standby::open(store, params, &opts),
        "standby.close" => standby::close(store, params, &opts),
        "transfers.cpanel_imports.certificates" => cpanel_imports::certificates(store, params),
        "transfers.cpanel_imports.complete" => cpanel_imports::complete(store, params),
        "accounts.create" => {
            let username = req_str_param(body, "username", "username is required")?.to_owned();
            let primary_domain =
                req_str_param(body, "primaryDomain", "primaryDomain is required")?.to_owned();
            let plan_id = req_str_param(body, "planId", "planId is required")?.to_owned();
            let contact_email = opt_str_param(body, "contactEmail")
                .unwrap_or_else(|| format!("{username}@{primary_domain}"));
            let owner_id =
                opt_str_param(body, "ownerId").or_else(|| parse_reseller_id_or_none(Some(caller)));
            if let Some(plan) = store.get_plan(&plan_id)? {
                reseller_limits::assert_limited(
                    store,
                    caller,
                    None,
                    (&plan.resources, &plan.caps),
                )?;
            }
            let mail_auth = parse_mail_auth_options(body)?;
            let ipv4 = resolve_create_ipv4(store, body, owner_id.as_deref(), &plan_id)?;
            let shell = body
                .get("shell")
                .and_then(|v| serde_json::from_value::<ShellAccess>(v.clone()).ok())
                .unwrap_or(ShellAccess::None);
            let php = server_php::named_settings(store, body, &params["_installedPhp"])?
                .unwrap_or_else(|| default_php_settings(store));
            let input = NewAccount {
                username,
                primary_domain,
                plan_id,
                owner_id,
                contact_email,
                ipv4,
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
            let template = account_templates::records_for_new_account(
                store,
                &input.plan_id,
                &input.primary_domain,
            )?;
            if template.is_some() && store.get_zone(&input.primary_domain)?.is_some() {
                return Err(XpanelError::with_detail(
                    ErrorCode::Conflict,
                    "a DNS zone for this domain already exists, so the plan template cannot add its records",
                    BTreeMap::from([("stateChanged".to_owned(), json!(false))]),
                ));
            }
            let (account, domain) = store.create_account(&input, &opts)?;
            let dns_zone = provision_default_zone(store, &account, mail_auth, template.as_deref())?;
            let mut out = json!({
                "account": Account::from(&account),
                "storedAccount": account,
                "domain": domain,
                "dnsZone": dns_zone,
                "revision": store.authority()?.revision,
            });
            if let Some(ph) = params.get("_initialPasswordHash").cloned()
                && let Some(obj) = out.as_object_mut()
            {
                obj.insert("_initialPasswordHash".to_owned(), ph);
                obj.insert(
                    "_forcePasswordChange".to_owned(),
                    json!(body.get("forcePasswordChange").and_then(Value::as_bool) == Some(true)),
                );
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
                if let Principal::Reseller { id, .. } = &caller.principal
                    && !store
                        .get_reseller(id)?
                        .is_some_and(|r| r.holds(xpanel_core::authz::ResellerAcl::ChangePlan))
                {
                    return Err(XpanelError::new(
                        ErrorCode::Forbidden,
                        "your reseller privileges do not include changing plans",
                    ));
                }
                store.assert_reseller_account_quota_for_change(
                    &existing,
                    existing.owner_id.as_deref(),
                    plan_id,
                    existing.limits.as_ref(),
                )?;
            }
            // Shell access is part of the plan: an account follows its plan's shell when the plan
            // changes, and asks for a jailed shell only on a plan that has one.
            let plan = store
                .get_plan(next_plan_id.as_deref().unwrap_or(&existing.plan_id))?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "plan not found"))?;
            let asked: Option<ShellAccess> = body
                .get("shell")
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            if plan.id != existing.plan_id {
                reseller_limits::assert_limited(
                    store,
                    caller,
                    None,
                    (&plan.resources, &plan.caps),
                )?;
            }
            if asked == Some(ShellAccess::Jailed) && plan.shell != ShellAccess::Jailed {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    format!("the plan {} has no shell access", plan.name),
                ));
            }
            let patch = AccountPatch {
                contact_email: opt_str_param(body, "contactEmail"),
                shell: asked.or_else(|| {
                    next_plan_id
                        .as_ref()
                        .filter(|id| **id != existing.plan_id)
                        .map(|_| plan.shell)
                }),
            };
            let mut updated = store.update_account(aid, &patch, &opts)?;
            if let Some(plan_id) = next_plan_id {
                updated.plan_id = plan_id;
                store.write_json(
                    &xpanel_state::paths::account_file(&updated.username),
                    &updated,
                    0o600,
                    &opts,
                )?;
            }
            Ok(json!({ "account": Account::from(&updated), "storedAccount": updated }))
        }
        "accounts.owner" => {
            if !caller.is_root() {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "only root can reassign account ownership",
                ));
            }
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let mut acc = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            let owner_id = opt_str_param(body, "ownerId");
            store.assert_reseller_account_quota_for_change(
                &acc,
                owner_id.as_deref(),
                &acc.plan_id,
                acc.limits.as_ref(),
            )?;
            acc.owner_id = owner_id;
            store.write_json(
                &xpanel_state::paths::account_file(&acc.username),
                &acc,
                0o600,
                &opts,
            )?;
            Ok(json!({ "account": Account::from(&acc) }))
        }
        "accounts.trash" | "accounts.restore" => {
            if !caller.is_root() || !caller.in_person() {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "a direct root session is required",
                ));
            }
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let restore = op == "accounts.restore";
            let account = cpanel_imports::with_idle_account(store, aid, || {
                live_transfer::ensure_idle(store, aid)?;
                store.set_account_trash(aid, restore, &opts)
            })?;
            Ok(
                json!({ "account": {"id": account.id, "status": account.status}, "trashed": !restore, "revision": opts.expected_revision }),
            )
        }
        "accounts.trash.delete" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            assert_no_reseller_access(store, aid)?;
            store.purge_account(aid, &opts)?;
            Ok(json!({ "ok": true, "accountId": aid }))
        }
        "accounts.delete" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            if store
                .get_account_by_id(aid)?
                .is_some_and(|a| a.trash.is_some())
            {
                return Err(XpanelError::new(
                    ErrorCode::Conflict,
                    "account is in the trash",
                ));
            }
            let made = params.get("takeBack");
            if made.is_none() {
                assert_no_reseller_access(store, aid)?;
            }
            live_transfer::forget(store, aid)?;
            store.delete_account(aid, &opts)?;
            if let Some(made) = made {
                cpanel_imports::Made::take_back(store, made);
            }
            Ok(json!({ "ok": true, "accountId": aid }))
        }
        "accounts.suspend" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let reason = body
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("suspended by administrator");
            let lock = body.get("lock").and_then(Value::as_bool);
            if lock.is_some() && !opts.by_administrator {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "only the server administrator locks a suspension",
                ));
            }
            let mut acc = store.suspend_account(aid, reason, &opts)?;
            if let Some(lock) = lock {
                acc.suspend_locked = Some(lock);
                store.write_json(
                    &xpanel_state::paths::account_file(&acc.username),
                    &acc,
                    0o600,
                    &opts,
                )?;
            }
            Ok(json!({ "account": Account::from(&acc), "storedAccount": acc }))
        }
        "accounts.unsuspend" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let acc = store.unsuspend_account(aid, &opts)?;
            live_transfer::unsuspended(store, aid)?;
            Ok(json!({ "account": Account::from(&acc), "storedAccount": acc }))
        }
        "accounts.password" => Ok(json!({ "ok": true, "passwordChanged": true })),
        "accounts.ip" => account_moves::change_ip(
            store,
            req_str_param(params, "accountId", "accountId is required")?,
            body,
            &opts,
        ),
        "ips.change_many" => account_moves::change_many(store, body, &opts),
        "ips.migrate" => account_moves::migrate(store, body, &opts),
        "accounts.ipv6" => account_moves::assign_ipv6(
            store,
            req_str_param(params, "accountId", "accountId is required")?,
            body,
            &opts,
        ),
        "accounts.limits" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let mut acc = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            let limits = merged_account_limits(&acc, body)?;
            let plan = store
                .get_plan(&acc.plan_id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "plan not found"))?;
            let effective = |limits: &Option<AccountLimits>| {
                let mut account = acc.clone();
                account.limits.clone_from(limits);
                xpanel_state::validate::effective_plan(&plan, &account)
            };
            let after = effective(&limits);
            reseller_limits::assert_limited(
                store,
                caller,
                Some(&effective(&acc.limits)),
                (&after.resources, &after.caps),
            )?;
            store.assert_reseller_account_quota_for_change(
                &acc,
                acc.owner_id.as_deref(),
                &acc.plan_id,
                Some(&limits.clone().unwrap_or_default()),
            )?;
            acc.limits = limits;
            store.write_json(
                &xpanel_state::paths::account_file(&acc.username),
                &acc,
                0o600,
                &opts,
            )?;
            Ok(json!({ "account": Account::from(&acc), "limits": acc.limits }))
        }
        "accounts.bandwidth.relief" | "accounts.bandwidth.reset" => {
            let reset = op == "accounts.bandwidth.reset";
            let ids = body
                .get("accounts")
                .and_then(Value::as_array)
                .filter(|a| {
                    (1..=100).contains(&a.len()) && body.as_object().is_some_and(|o| o.len() == 1)
                })
                .ok_or_else(|| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        "accounts is a list of 1 to 100 account ids",
                    )
                })?;
            let mut accounts = Vec::with_capacity(ids.len());
            for id in ids {
                let id = id
                    .as_str()
                    .filter(|s| crate::routes::is_canonical_uuid(s))
                    .ok_or_else(|| {
                        XpanelError::new(ErrorCode::Validation, "accounts holds account ids")
                    })?;
                if accounts
                    .iter()
                    .any(|a: &xpanel_state::StoredAccount| a.id == id)
                {
                    return Err(XpanelError::new(
                        ErrorCode::Validation,
                        "accounts holds each account once",
                    ));
                }
                let acc = store
                    .get_account_by_id(id)?
                    .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
                let applies = if reset {
                    acc.limits
                        .as_ref()
                        .and_then(|l| l.resources.as_ref())
                        .is_some_and(|r| r.contains_key("bandwidthMbMonth"))
                } else {
                    acc.bandwidth_limited_month.is_some()
                };
                if !applies {
                    let (message, reason) = if reset {
                        (
                            "the account has no custom bandwidth limit",
                            "bandwidth_limit_not_custom",
                        )
                    } else {
                        (
                            "the account is not over its bandwidth limit",
                            "bandwidth_not_limited",
                        )
                    };
                    return Err(XpanelError::with_detail(
                        ErrorCode::Conflict,
                        format!("{}: {message}", acc.username),
                        [
                            ("reason".to_owned(), json!(reason)),
                            ("account".to_owned(), json!(acc.username)),
                        ]
                        .into(),
                    ));
                }
                accounts.push(acc);
            }
            let day = now_iso_utc()[..10].to_owned();
            let mut out = Vec::with_capacity(accounts.len());
            for mut acc in accounts {
                if reset {
                    let mut limits = acc.limits.take().unwrap_or_default();
                    if let Some(resources) = limits.resources.as_mut() {
                        resources.remove("bandwidthMbMonth");
                    }
                    acc.limits = xpanel_state::validate::validate_account_limits(&limits)?;
                } else {
                    acc.bandwidth_limited_month = None;
                    acc.bandwidth_relief_date = Some(day.clone());
                }
                store.write_json(
                    &xpanel_state::paths::account_file(&acc.username),
                    &acc,
                    0o600,
                    &opts,
                )?;
                out.push(Account::from(&acc));
            }
            Ok(if reset {
                json!({ "accounts": out, "enforcement": "next_collection" })
            } else {
                json!({ "accounts": out, "reliefThrough": day })
            })
        }
        "server.account_enhancements.put" => account_enhancements::put_document(store, body),
        "accounts.enhancements.set" => account_enhancements::assign(
            store,
            parse_reseller_id_or_none(Some(caller)).as_deref(),
            req_str_param(params, "accountId", "accountId is required")?,
            body,
        ),
        "accounts.skeleton.put" | "accounts.skeleton.delete" => account_skeleton::change(
            store,
            parse_reseller_id_or_none(Some(caller)).as_deref(),
            body.as_object().ok_or_else(|| {
                XpanelError::new(ErrorCode::Validation, "a JSON object is required")
            })?,
            op == "accounts.skeleton.put",
        ),
        "accounts.web_templates.put" | "accounts.web_templates.delete" => {
            let kind = req_str_param(params, "kind", "template kind is required")?;
            let expected = req_str_param(body, "expectedRevision", "expectedRevision is required")?;
            let html =
                if op == "accounts.web_templates.put" {
                    Some(body.get("html").and_then(Value::as_str).ok_or_else(|| {
                        XpanelError::new(ErrorCode::Validation, "html is required")
                    })?)
                } else {
                    None
                };
            workspace_views::change_accounts_web_template(
                store,
                parse_reseller_id_or_none(Some(caller)).as_deref(),
                kind,
                html,
                expected,
                caller.username(),
            )
        }
        "feature_lists.create" => {
            let name = req_str_param(body, "name", "feature list name is required")?.to_owned();
            let owner_id =
                opt_str_param(body, "ownerId").or_else(|| parse_reseller_id_or_none(Some(caller)));
            let disabled = feature_list_disabled(body)?.unwrap_or_default();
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
                disabled: feature_list_disabled(body)?,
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
            reseller_limits::assert_limited(store, caller, None, (&resources, &caps))?;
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
            let next = store.patched_plan(id, &patch)?;
            reseller_limits::assert_limited(
                store,
                caller,
                Some(&existing),
                (&next.resources, &next.caps),
            )?;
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
        "resellers.suspend" | "resellers.unsuspend" => {
            let id = req_str_param(params, "id", "reseller id is required")?;
            let suspend = op == "resellers.suspend";
            let reseller = store
                .get_reseller(id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "reseller not found"))?;
            if (reseller.suspended == Some(true)) == suspend {
                return Err(XpanelError::new(
                    ErrorCode::Conflict,
                    if suspend {
                        "the reseller is already suspended"
                    } else {
                        "the reseller is not suspended"
                    },
                ));
            }
            let fields = body.as_object().map(|o| o.len()).unwrap_or(0);
            let only_reason = body.get("reason").is_some() && fields == 1;
            if fields > 0 && !(suspend && only_reason) {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "only a suspension reason is accepted",
                ));
            }
            let note = match body.get("reason") {
                Some(v) => {
                    let text = v.as_str().ok_or_else(|| {
                        XpanelError::new(ErrorCode::Validation, "suspend reason must be text")
                    })?;
                    format!(
                        ": {}",
                        xpanel_core::validation::assert_line(text, 400, "suspend reason", false)?
                    )
                }
                None => String::new(),
            };
            // Marks the accounts this action suspended, so an unsuspend never lifts another suspension.
            let marker = format!("Reseller {} is suspended", reseller.username);
            let updated = store.update_reseller(
                id,
                &ResellerPatch {
                    suspended: Some(suspend),
                    ..Default::default()
                },
                &opts,
            )?;
            let targets: Vec<_> = store
                .live()
                .list_stored_accounts(None)?
                .into_iter()
                .filter(|a| a.owner_id.as_deref() == Some(id))
                .filter(|a| {
                    if suspend {
                        a.status == AccountStatus::Active
                    } else {
                        a.status == AccountStatus::Suspended
                            && a.suspend_reason
                                .as_deref()
                                .is_some_and(|r| r.starts_with(&marker))
                    }
                })
                .collect();
            let (mut changed, mut changed_ids, mut failed) = (Vec::new(), Vec::new(), Vec::new());
            for account in targets {
                let outcome = if suspend {
                    store.suspend_account(&account.id, &format!("{marker}{note}"), &opts)
                } else {
                    store.unsuspend_account(&account.id, &opts)
                };
                match outcome {
                    Ok(_) => {
                        changed.push(account.username);
                        changed_ids.push(account.id);
                    }
                    Err(_) => failed.push(account.username),
                }
            }
            Ok(json!({
                "reseller": updated,
                "changed": changed,
                "failed": failed,
                "_changedAccountIds": changed_ids,
                "stateChanged": true,
            }))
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
            let rid = parse_reseller_id_or_none(Some(caller)).ok_or_else(|| {
                XpanelError::new(ErrorCode::Forbidden, "a reseller caller is required")
            })?;
            web_stats::put_locks(store, &rid, body)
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
            let kind = opt_typed_param(body, "kind")?.unwrap_or(xpanel_core::DomainKind::Addon);
            let doc_root =
                opt_str_param(body, "docRoot").unwrap_or_else(|| format!("{}/{}", acc.home, name));
            let site_type = opt_typed_param(body, "siteType")?.unwrap_or(SiteType::Php);
            let upstream = opt_str_param(body, "upstream");
            if let Some(u) = &upstream {
                domain_ops::check_site_upstream(store, &acc.id, u)?;
            }
            let php = server_php::named_settings(store, body, &params["_installedPhp"])?
                .unwrap_or_else(|| default_php_settings(store));
            let dom = store.create_domain(
                &NewDomain {
                    account_id: acc.id,
                    name,
                    kind,
                    parent_id: opt_str_param(body, "parentId"),
                    doc_root,
                    site_type,
                    upstream,
                    redirect: opt_typed_param(body, "redirect")?,
                    php,
                    wildcard: body
                        .get("wildcard")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    wildcard_doc_root: opt_str_param(body, "wildcardDocRoot"),
                    certificate_id: opt_str_param(body, "certificateId"),
                    suspended: body
                        .get("suspended")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    expires_at: opt_str_param(body, "expiresAt"),
                    path_quota_mb: opt_typed_param(body, "pathQuotaMb")?
                        .unwrap_or(Limit::Unlimited),
                    index_files: opt_typed_param(body, "indexFiles")?,
                    ipv4: opt_str_param(body, "ipv4"),
                    ipv6: opt_str_param(body, "ipv6"),
                    proxy: opt_typed_param(body, "proxy")?,
                    force_https: body.get("forceHttps").and_then(Value::as_bool),
                    site: opt_typed_param(body, "site")?,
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
            let mut patch = if caller.is_user() {
                domain_ops::owner_domain_patch(&current, body)?
            } else {
                domain_ops::domain_patch(&current, body)?
            };
            // What the old server kept from the site ends by an exception for its account alone.
            if let Some(php) = &mut patch.php {
                php.disabled_functions
                    .clone_from(&current.php.disabled_functions);
            }
            if let Some(Some(u)) = &patch.upstream {
                domain_ops::check_site_upstream(store, &current.account_id, u)?;
            }
            // Saving other PHP settings of a site whose version was removed since stays possible.
            if let Some(php) = &patch.php
                && php.version != current.php.version
            {
                server_php::assert_installed(&params["_installedPhp"], &php.version)?;
            }
            // So does saving its version while the server's upload limit is lower than its own.
            if let Some(php) = &patch.php
                && php.ini != current.php.ini
            {
                server_php::check_upload_sizes(store, &php.ini)?;
            }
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
                let current = scoped_domain(store, params, did)?;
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
            scoped_domain(store, params, did)?;
            let redirect = if body.get("clear").and_then(Value::as_bool) == Some(true)
                || body.get("to").is_none_or(Value::is_null)
            {
                None
            } else {
                Some(xpanel_state::DomainRedirect {
                    to: req_str_param(body, "to", "redirect target URL is required")?.to_owned(),
                    code: body.get("code").and_then(Value::as_u64).unwrap_or(301) as u16,
                    keep_path: body.get("keepPath").and_then(Value::as_bool) == Some(true),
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
        "domains.custom_config.put" => {
            let did = req_str_param(params, "domainId", "domainId is required")?.to_owned();
            let existing = store.get_domain_custom_config(&did)?;
            let dom = store
                .get_domain_by_id(&did)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
            if dom.kind == xpanel_core::DomainKind::Alias {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "an alias answers with the headers and cache paths of the domain it points at",
                ));
            }
            let mut responses = existing.map(|e| e.responses).unwrap_or_default();
            if let Some(headers) = opt_typed_param(body, "customHeaders")? {
                responses.custom_headers = headers;
            }
            if let Some(paths) = opt_typed_param(body, "cacheBypassPaths")? {
                responses.cache_bypass_paths = paths;
            }
            let cfg = store.upsert_domain_custom_config(
                &NewDomainCustomConfig {
                    domain_id: did,
                    account_id: Some(dom.account_id.clone()),
                    domain_name: Some(dom.name.clone()),
                    responses,
                    updated_by: Some(caller.username().to_owned()),
                    updated_at: Some(now_iso_utc()),
                },
                &opts,
            )?;
            Ok(json!({ "domain": dom, "customConfig": cfg }))
        }
        "domains.custom_config.delete" => {
            let did = req_str_param(params, "domainId", "domainId is required")?;
            let dom = store
                .get_domain_by_id(did)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
            store.delete_domain_custom_config(did, &opts)?;
            Ok(json!({ "ok": true, "domainId": did, "domain": dom }))
        }
        "domains.site_settings.put" => {
            let did = req_str_param(params, "domainId", "domainId is required")?;
            let current = scoped_domain(store, params, did)?;
            let ws_before = domain_workspace_view(store, &current.account_id)?;
            check_cas_hex(
                params,
                ws_before
                    .get("revision")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                "domain workspace revision conflict; reload and retry",
            )?;
            let patch = domain_ops::owner_site_patch(&current, body)?;
            let dom = store.update_domain(did, &patch, &opts)?;
            let mut out = domain_workspace_view(store, &dom.account_id)?;
            out["domain"] = json!(dom);
            out["stateChanged"] = json!(true);
            Ok(out)
        }
        "domains.reverse_proxy.put" => {
            let did = req_str_param(params, "domainId", "domainId is required")?;
            let site_type = match body.get("siteType").and_then(Value::as_str) {
                Some("proxy") => SiteType::Proxy,
                Some("php") => SiteType::Php,
                Some("static") => SiteType::Static,
                _ => {
                    return Err(XpanelError::new(
                        ErrorCode::Validation,
                        "siteType must be proxy, php or static",
                    ));
                }
            };
            let to_proxy = site_type == SiteType::Proxy;
            let allowed: &[&str] = if to_proxy {
                &["expectedRevision", "siteType", "upstream", "proxy"]
            } else {
                &["expectedRevision", "siteType"]
            };
            let keys = body.as_object().map(|o| o.keys()).into_iter().flatten();
            if keys.clone().any(|k| !allowed.contains(&k.as_str()))
                || body.get("expectedRevision").is_none()
                || to_proxy != body.get("upstream").is_some()
            {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "reverse proxy changes take expectedRevision, siteType and, for proxy, upstream and optional proxy options",
                ));
            }
            let current = store
                .get_domain_by_id(did)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
            if current.kind == xpanel_core::DomainKind::Alias {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "an alias follows the site type of the domain it points at",
                ));
            }
            if !matches!(
                current.site_type,
                SiteType::Php | SiteType::Static | SiteType::Proxy
            ) {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "application sites keep their own upstream",
                ));
            }
            if current.redirect.is_some() {
                return Err(XpanelError::with_detail(
                    ErrorCode::PreconditionFailed,
                    "this domain redirects; its redirect takes precedence over a proxy",
                    [("reason".to_owned(), json!("domain_redirect"))].into(),
                ));
            }
            let before = domain_workspace_view(store, &current.account_id)?;
            check_cas_hex(
                params,
                before["revision"].as_str().unwrap_or(""),
                "domain workspace revision conflict; reload and retry",
            )?;
            let (upstream, proxy) = if to_proxy {
                let upstream = body["upstream"].as_str().ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "upstream is required for a proxy")
                })?;
                domain_ops::check_site_upstream(store, &current.account_id, upstream)?;
                let proxy = match body.get("proxy") {
                    Some(v) => Some(serde_json::from_value(v.clone()).map_err(|e| {
                        XpanelError::new(
                            ErrorCode::Validation,
                            format!("invalid proxy options: {e}"),
                        )
                    })?),
                    None => current.proxy.clone(),
                };
                (Some(upstream.to_owned()), proxy)
            } else {
                (None, None)
            };
            let patch = DomainPatch {
                site_type: Some(site_type),
                upstream: Some(upstream),
                proxy: Some(proxy),
                ..Default::default()
            };
            let dom = store.update_domain(did, &patch, &opts)?;
            let mut out = domain_workspace_view(store, &dom.account_id)?;
            out["domain"] = json!(dom);
            out["stateChanged"] = json!(true);
            Ok(out)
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
            check_service_user_features(store, caller, aid, &[services])?;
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
                    ftp_login: None,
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
                remove_ftp_login: match body.get("ftpLogin") {
                    None => false,
                    Some(Value::Null) => true,
                    Some(_) => {
                        return Err(XpanelError::new(
                            ErrorCode::Validation,
                            "the other FTP name of a login comes with a moved account and can only be removed",
                        )
                        .on_field("ftpLogin"));
                    }
                },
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
                let has_files = existing.services.ftp || existing.services.webdisk;
                // The password opens every service of the login.
                let password = patch.password_hash.is_some();
                // A role is needed to change its service's settings; a field sent unchanged needs none.
                if !allow_email
                    && ((existing.services.email && (password || !has_files))
                        || patch
                            .services
                            .as_ref()
                            .is_some_and(|s| s.email != existing.services.email)
                        || patch
                            .mailbox_quota_mb
                            .is_some_and(|q| q != existing.mailbox_quota_mb))
                {
                    return Err(XpanelError::new(
                        ErrorCode::Forbidden,
                        "team member roles do not allow email service users",
                    ));
                }
                if !allow_files
                    && ((has_files && (password || !existing.services.email))
                        || patch.services.as_ref().is_some_and(|s| {
                            s.ftp != existing.services.ftp || s.webdisk != existing.services.webdisk
                        })
                        || patch
                            .ftp_dir
                            .as_ref()
                            .is_some_and(|d| *d != existing.ftp_dir)
                        || patch
                            .webdisk_read_only
                            .is_some_and(|w| w != existing.webdisk_read_only)
                        || (patch.remove_ftp_login && existing.ftp_login.is_some()))
                {
                    return Err(XpanelError::new(
                        ErrorCode::Forbidden,
                        "team member roles do not allow FTP or Web Disk service users",
                    ));
                }
            }
            check_service_user_features(
                store,
                caller,
                &existing.account_id,
                &[
                    existing.services,
                    patch.services.unwrap_or(existing.services),
                ],
            )?;
            let su = store.update_service_user(id, &patch, &opts)?;
            Ok(json!({ "serviceUser": xpanel_state::ServiceUser::from(&su) }))
        }
        "service_users.delete" => {
            let id = req_str_param(params, "id", "service user id is required")?;
            let existing = store
                .get_service_user(id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "service user not found"))?;
            check_service_user_features(store, caller, &existing.account_id, &[existing.services])?;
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
            let db = store
                .get_database(id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "database not found"))?;
            if let Some(expected) = body.get("expectedTrashedAt")
                && expected.as_str() != db.trashed_at.as_deref()
            {
                return Err(XpanelError::new(
                    ErrorCode::Conflict,
                    "the database changed since it was loaded; reload and try again",
                ));
            }
            let trash = op == "databases.trash";
            if trash == db.trashed_at.is_some() {
                return Err(XpanelError::new(
                    ErrorCode::Conflict,
                    if trash {
                        "the database is already in the trash"
                    } else {
                        "the database is not in the trash"
                    },
                ));
            }
            let at = trash.then(xpanel_state::now_iso_utc);
            let db = store.set_database_trashed(id, at, &opts)?;
            Ok(json!({ "database": db }))
        }
        "databases.purge" => {
            let id = req_str_param(params, "id", "database id is required")?;
            store.delete_database(id, &opts)?;
            Ok(json!({ "deleted": true }))
        }
        "databases.rename" => {
            let id = req_str_param(params, "id", "database id is required")?;
            let name = req_str_param(body, "name", "name is required")?;
            let db = store.rename_database(id, name, &opts)?;
            Ok(json!({ "database": db }))
        }
        "databases.remote_hosts.put" | "account.db_remote_access.post" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let acc = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            let current = acc.database_remote_access.clone().unwrap_or_default();
            let now = xpanel_state::now_iso_utc();
            let entry = |host: &str, comment: &str| xpanel_state::DatabaseRemoteAccessEntry {
                host: host.to_owned(),
                comment: comment.to_owned(),
                created_at: now.clone(),
            };
            let next: Vec<xpanel_state::DatabaseRemoteAccessEntry> =
                if op == "databases.remote_hosts.put" {
                    let hosts: Vec<String> = body
                        .get("hosts")
                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                        .ok_or_else(|| {
                            XpanelError::new(ErrorCode::Validation, "hosts must be a list")
                        })?;
                    hosts
                        .iter()
                        .map(|h| {
                            current
                                .iter()
                                .find(|e| &e.host == h)
                                .cloned()
                                .unwrap_or_else(|| entry(h, ""))
                        })
                        .collect()
                } else {
                    let expected =
                        req_str_param(body, "expectedRevision", "expectedRevision is required")?;
                    if expected != workspace_views::db_remote_access_revision(aid, &current) {
                        return Err(XpanelError::new(
                            ErrorCode::Conflict,
                            "remote access changed since it was loaded; reload and try again",
                        ));
                    }
                    let host = req_str_param(body, "host", "host is required")?;
                    let comment = opt_str_param(body, "comment").unwrap_or_default();
                    let exists = current.iter().any(|e| e.host == host);
                    let mut list = current.clone();
                    match body.get("action").and_then(Value::as_str) {
                        Some("add") if !exists => list.push(entry(host, &comment)),
                        Some("add") => {
                            return Err(XpanelError::new(
                                ErrorCode::Conflict,
                                "this host is already allowed",
                            ));
                        }
                        Some("edit") if exists => {
                            let replacement =
                                req_str_param(body, "replacement", "replacement is required")?;
                            for e in &mut list {
                                if e.host == host {
                                    e.host = replacement.to_owned();
                                    e.comment = comment.clone();
                                }
                            }
                        }
                        Some("remove") if exists => list.retain(|e| e.host != host),
                        Some("edit" | "remove") => {
                            return Err(XpanelError::new(
                                ErrorCode::NotFound,
                                "this host is not in the list",
                            ));
                        }
                        _ => {
                            return Err(XpanelError::new(
                                ErrorCode::Validation,
                                "action must be add, edit or remove",
                            ));
                        }
                    }
                    list
                };
            store.set_database_remote_access(aid, next, &opts)?;
            let mut view = workspace_views::build_db_remote_access(store, aid)?;
            // The change is applied to the server before this response is sent (store_mutate).
            view["application"]["status"] = json!("applied");
            Ok(view)
        }
        "database_users.create" => {
            let aid = params
                .get("accountId")
                .or_else(|| body.get("accountId"))
                .and_then(Value::as_str)
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "accountId is required"))?;
            let name = req_str_param(body, "name", "database user name is required")?.to_owned();
            let raw_pw = req_str_param(body, "password", "password is required")?;
            // A password-created user signs in with mysql_native_password; ed25519 users come
            // only from the server through the Database Map Tool, with their stored hash.
            let auth_plugin = opt_str_param(body, "authPlugin");
            if !matches!(auth_plugin.as_deref(), None | Some("mysql_native_password")) {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "database users created with a password use mysql_native_password",
                ));
            }
            let auth_string = if raw_pw.len() == 41
                && raw_pw.starts_with('*')
                && raw_pw[1..]
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'))
            {
                raw_pw.to_owned()
            } else {
                xpanel_os::db::mysql_native_password_hash(raw_pw)?
            };
            let initial_grant = match body.get("databaseId").and_then(Value::as_str) {
                Some(database_id) => {
                    // Without a list the user gets the default set; the store checks a given one.
                    let privileges = match body.get("privileges").filter(|v| !v.is_null()) {
                        Some(list) => serde_json::from_value(list.clone()).map_err(|_| {
                            XpanelError::new(ErrorCode::Validation, "privileges must be a list")
                        })?,
                        None => xpanel_os::db::DEFAULT_DB_PRIVILEGES
                            .iter()
                            .map(|p| (*p).to_owned())
                            .collect(),
                    };
                    Some(DatabaseGrant {
                        database_id: database_id.to_owned(),
                        privileges,
                    })
                }
                None => None,
            };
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
            if !(8..=256).contains(&raw_pw.chars().count()) {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "password must be 8 to 256 characters",
                ));
            }
            let hash = xpanel_os::db::mysql_native_password_hash(raw_pw)?;
            let user = store.update_database_user_password(
                id,
                &hash,
                Some("mysql_native_password"),
                &opts,
            )?;
            Ok(json!({ "databaseUser": xpanel_state::DatabaseUser::from(&user) }))
        }
        "database_users.grant" => {
            let id = req_str_param(params, "id", "database user id is required")?;
            let database_id = req_str_param(body, "databaseId", "databaseId is required")?;
            let privileges: Vec<String> = body
                .get("privileges")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "privileges array is required")
                })?;
            let existing = store
                .get_database_user(id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "database user not found"))?;
            let held = existing
                .grants
                .iter()
                .find(|g| g.database_id == database_id)
                .map(|g| g.privileges.clone());
            if let Some(expected) = body.get("expectedPrivileges").filter(|v| !v.is_null()) {
                let expected: Vec<String> =
                    serde_json::from_value(expected.clone()).map_err(|_| {
                        XpanelError::new(ErrorCode::Validation, "expectedPrivileges must be a list")
                    })?;
                let expected = if expected.is_empty() {
                    expected
                } else {
                    xpanel_core::validation::assert_db_privileges(&expected)?
                };
                if expected != held.unwrap_or_default() {
                    return Err(XpanelError::new(
                        ErrorCode::Conflict,
                        "the privileges changed since they were loaded; reload and try again",
                    ));
                }
            }
            // An empty list removes this database from the user's grants.
            let mut grants: Vec<DatabaseGrant> = existing
                .grants
                .into_iter()
                .filter(|g| g.database_id != database_id)
                .collect();
            if !privileges.is_empty() {
                let privileges = xpanel_core::validation::assert_db_privileges(&privileges)?;
                if store
                    .get_database(database_id)?
                    .is_some_and(|d| d.trashed_at.is_some())
                {
                    return Err(XpanelError::new(
                        ErrorCode::Conflict,
                        "restore the database from the trash before granting access to it",
                    ));
                }
                grants.push(DatabaseGrant {
                    database_id: database_id.to_owned(),
                    privileges,
                });
            }
            let user = store.set_database_user_grants(id, grants, &opts)?;
            Ok(json!({ "databaseUser": xpanel_state::DatabaseUser::from(&user) }))
        }
        "database_users.delete" => {
            let id = req_str_param(params, "id", "database user id is required")?;
            store.delete_database_user(id, &opts)?;
            Ok(json!({ "deleted": true }))
        }
        "account.pg.users.create" | "account.pg.users.password" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let password = req_str_param(body, "password", "password is required")?;
            let verifier = xpanel_os::pg_scram::checked_verifier(password)?;
            let user = if op == "account.pg.users.create" {
                let name = req_str_param(body, "name", "name is required")?;
                store.create_postgresql_user(aid, name, &verifier, &opts)?
            } else {
                let id = req_str_param(params, "id", "id is required")?;
                let current = store
                    .get_postgresql_user(id)?
                    .filter(|u| u.account_id == aid)
                    .ok_or_else(|| {
                        XpanelError::new(ErrorCode::NotFound, "PostgreSQL user not found")
                    })?;
                store.update_postgresql_user_password(&current.id, &verifier, &opts)?
            };
            Ok(json!({ "user": xpanel_state::PostgresqlUser::from(&user) }))
        }
        "account.pg.users.delete" => {
            let id = req_str_param(params, "id", "id is required")?;
            store.delete_postgresql_user(id, &opts)?;
            Ok(json!({ "deleted": true }))
        }
        "account.pg.databases.create" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let name = req_str_param(body, "name", "name is required")?;
            let owner = opt_str_param(body, "owner");
            let db = store.create_postgresql_database(aid, name, owner.as_deref(), &opts)?;
            Ok(json!({ "database": db }))
        }
        "account.pg.databases.trash" | "account.pg.databases.restore" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let id = req_str_param(params, "id", "id is required")?;
            let db = store
                .get_postgresql_database(id)?
                .filter(|d| d.account_id == aid)
                .ok_or_else(|| {
                    XpanelError::new(ErrorCode::NotFound, "PostgreSQL database not found")
                })?;
            if let Some(expected) = body.get("expectedTrashedAt")
                && expected.as_str() != db.trashed_at.as_deref()
            {
                return Err(XpanelError::new(
                    ErrorCode::Conflict,
                    "the database changed since it was loaded; reload and try again",
                ));
            }
            let trash = op == "account.pg.databases.trash";
            if trash == db.trashed_at.is_some() {
                return Err(XpanelError::new(
                    ErrorCode::Conflict,
                    if trash {
                        "the database is already in the trash"
                    } else {
                        "the database is not in the trash"
                    },
                ));
            }
            let at = trash.then(xpanel_state::now_iso_utc);
            let db = store.set_postgresql_database_trashed(id, at, &opts)?;
            Ok(json!({ "database": db }))
        }
        "account.pg.databases.delete" => {
            let id = req_str_param(params, "id", "id is required")?;
            store.delete_postgresql_database(id, &opts)?;
            Ok(json!({ "deleted": true }))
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
            check_zone_revision(body, existing.as_ref())?;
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
            let revision = zone_revision(Some(&z));
            Ok(json!({ "zone": z, "revision": revision }))
        }
        "dns.mail_provider.apply" => dns_mail_providers::apply(
            store,
            caller.username(),
            req_str_param(params, "zone", "zone name is required")?,
            body,
            &opts,
        ),
        "dns.zones.delete" => {
            let zone_name = req_str_param(params, "zone", "zone name is required")?;
            check_zone_revision(body, store.get_zone(zone_name)?.as_ref())?;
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
            store.server_settings().save_dns_template(&tmpl)?;
            Ok(json!({ "template": tmpl }))
        }
        "dns.templates.apply" => {
            let name = body
                .get("template")
                .map(|v| {
                    v.as_str().ok_or_else(|| {
                        XpanelError::new(ErrorCode::Validation, "template is a template name")
                    })
                })
                .transpose()?
                .unwrap_or("standard");
            let zone_name = xpanel_core::validation::validate_domain_name(req_str_param(
                body,
                "domain",
                "domain is required",
            )?)?;
            let records = match store.server_settings().get_dns_template(name)? {
                Some(tmpl) => tmpl.records,
                None => builtin_dns_template(name).ok_or_else(|| {
                    XpanelError::new(
                        ErrorCode::NotFound,
                        format!("DNS template \"{name}\" not found"),
                    )
                })?,
            };
            let existing = store.get_zone(&zone_name)?;
            let account_id = store
                .list_domains(None)?
                .into_iter()
                .find(|d| d.name.eq_ignore_ascii_case(&zone_name))
                .map(|d| d.account_id)
                .or_else(|| opt_str_param(body, "accountId"))
                .or_else(|| existing.as_ref().and_then(|z| z.account_id.clone()));
            let account = match account_id.as_deref() {
                Some(aid) => store.get_account_by_id(aid)?,
                None => None,
            };
            let ipv4 = match body.get("ipv4") {
                Some(v) => v
                    .as_str()
                    .filter(|a| a.parse::<std::net::Ipv4Addr>().is_ok())
                    .map(str::to_owned)
                    .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "ipv4 is invalid"))?,
                None => account.as_ref().map(|a| a.ipv4.clone()).ok_or_else(|| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        "ipv4 is required for a domain without a hosting account",
                    )
                })?,
            };
            let mut out = Vec::with_capacity(records.len());
            for r in records {
                let rtype: DnsRecordType = serde_json::from_value(Value::String(
                    r.r#type.to_ascii_uppercase(),
                ))
                .map_err(|_| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        format!("the template has an unknown record type {}", r.r#type),
                    )
                })?;
                out.push(DnsRecord {
                    id: Uuid::new_v4().to_string(),
                    zone: zone_name.clone(),
                    name: r.name,
                    r#type: rtype,
                    ttl: r.ttl,
                    content: r
                        .content
                        .replace("{{ipv4}}", &ipv4)
                        .replace("{{domain}}", &zone_name),
                    priority: r.priority,
                });
            }
            let zone = DnsZoneState {
                id: existing
                    .as_ref()
                    .map(|e| e.id.clone())
                    .unwrap_or_else(|| Uuid::new_v4().to_string()),
                account_id: account.map(|a| a.id),
                name: zone_name.clone(),
                serial: existing
                    .as_ref()
                    .map(|e| e.serial.saturating_add(1))
                    .unwrap_or(1),
                records: out,
                replica: existing.and_then(|e| e.replica),
            };
            let zone = store.upsert_zone(&zone, &opts)?;
            let revision = zone_revision(Some(&zone));
            Ok(json!({ "ok": true, "template": name, "zone": zone, "revision": revision }))
        }
        "dns.dnssec.post" => {
            let zone = req_str_param(params, "zone", "zone name is required")?;
            let rollovers =
                dns_tools::record_rollovers(store, zone, &params["request"], &params["reply"])?;
            Ok(dns_tools::dnssec_view(
                params["reply"]["view"].clone(),
                &rollovers,
            ))
        }
        "server.dns_tools.ttl_apply" => dns_tools::ttl_apply(store, body, &opts),
        "server.dns_ops.hostname_record" => dns_tools::hostname_record(store, body, &opts),
        "server.dns_ops.mail_auth" => dns_tools::mail_auth(store, &opts),
        "server.ops.resolvers.put" => dns_tools::resolvers_put(store, body),
        "dns.email_auth.batch" => mail_quality::email_auth_batch(store, body, &opts),
        "dns.cleanup" => {
            let dry_run = body
                .get("dryRun")
                .and_then(Value::as_bool)
                .filter(|_| body.as_object().is_some_and(|o| o.len() == 1))
                .ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "dryRun is true or false")
                })?;
            let active_domains: HashSet<String> = store
                .list_domains(None)?
                .into_iter()
                .map(|d| d.name.to_ascii_lowercase())
                .collect();
            let hostname = store
                .get_server_settings()?
                .map(|s| s.settings.hostname.to_ascii_lowercase());
            let (removed, kept): (Vec<String>, Vec<String>) = store
                .list_zones(None)?
                .into_iter()
                .map(|z| z.name)
                .partition(|name| {
                    let lower = name.to_ascii_lowercase();
                    !active_domains.contains(&lower) && hostname.as_deref() != Some(lower.as_str())
                });
            if !dry_run {
                for zname in &removed {
                    store.delete_zone(zname, &opts)?;
                }
            }
            Ok(json!({
                "ok": true,
                "dryRun": dry_run,
                "removedZones": removed,
                "keptZones": kept,
            }))
        }
        "certificates.install" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let domain_name = req_str_param(params, "domain", "domain is required")?;
            let saved = bind_certificate(store, aid, domain_name, params, false, &opts)?;
            let username = store.get_account_by_id(aid)?.map(|a| a.username);
            Ok(json!({
                "certificate": workspace_views::certificate_row(
                    &saved,
                    username.as_deref(),
                    &[domain_name.to_ascii_lowercase().as_str()],
                ),
                "application": { "scope": "stored_configuration", "servedTlsVerified": false },
            }))
        }
        "certificates.delete" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let id = req_str_param(params, "id", "certificate id is required")?;
            let cert = store
                .get_certificate(id)?
                .filter(|c| c.account_id.as_deref() == Some(aid))
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "certificate not found"))?;
            remove_certificate(store, &cert.id, &opts)
        }
        "certificate_workspace.delete" => {
            let id = req_str_param(params, "id", "certificate id is required")?;
            let cert = store
                .get_certificate(id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "certificate not found"))?;
            let in_scope = match &caller.principal {
                Principal::Root { .. } => true,
                Principal::Reseller { id: rid, .. } => match cert.account_id.as_deref() {
                    Some(aid) => {
                        store
                            .get_account_by_id(aid)?
                            .and_then(|a| a.owner_id)
                            .as_deref()
                            == Some(rid.as_str())
                    }
                    None => false,
                },
                _ => false,
            };
            if !in_scope {
                return Err(XpanelError::new(
                    ErrorCode::NotFound,
                    "certificate not found",
                ));
            }
            remove_certificate(store, &cert.id, &opts)
        }
        "server.ssl.service_certificate" => {
            let saved =
                save_uploaded_certificate(store, None, params, false, &MutationOptions::default())?;
            Ok(json!({
                "certificate": { "id": saved.id, "names": saved.names, "notAfter": saved.not_after },
                "service": "mail",
                "mailUses": params["mailUses"],
                "application": { "scope": "stored_configuration", "servedTlsVerified": false },
            }))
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
            let id = owned_cron_job_id(store, params)?;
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
            let id = owned_cron_job_id(store, params)?;
            store.delete_cron_job(id, &opts)?;
            Ok(json!({ "ok": true, "deletedId": id }))
        }
        "cron.mailto.put" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let rel = format!("cron/mailto/{aid}.json");
            let label = format!("cron-mailto-{aid}");
            let saved = store
                .server_settings()
                .read_or_default(&rel, json!({ "mailto": Value::Null, "mode": "failures" }))?;
            if body.get("expectedRevision").and_then(Value::as_str)
                != Some(panel_config_revision(&label, &saved).as_str())
            {
                return Err(XpanelError::new(
                    ErrorCode::Conflict,
                    "the cron email settings changed; reload before saving",
                ));
            }
            let mailto = cron_mailto_value(body.get("mailto"))?;
            let mode = body.get("mode").and_then(Value::as_str).unwrap_or("");
            if !["failures", "always", "never"].contains(&mode) {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "mode must be failures, always, or never",
                ));
            }
            let next = json!({ "mailto": mailto, "mode": mode, "updatedAt": now_iso_utc() });
            store.server_settings().write_json(&rel, &next)?;
            let mut view = next.clone();
            view["revision"] = json!(panel_config_revision(&label, &next));
            Ok(view)
        }
        "dynamic_dns.create" | "dynamic_dns.rotate" | "dynamic_dns.delete" => {
            dynamic_dns::change(store, caller, op, params)
        }
        "backups.destinations.create" => {
            workspace_views::save_backup_destination(store, None, body)
        }
        "backups.destinations.delete" => {
            let id = req_str_param(params, "id", "destination id is required")?;
            workspace_views::delete_backup_destination(store, id)?;
            Ok(json!({ "ok": true, "deletedId": id }))
        }
        "backups.schedule.put" => workspace_views::save_backup_schedule(store, body),
        "backups.workspace.dispatch"
            if params.get("method").and_then(Value::as_str) == Some("PUT")
                && params.get("path").and_then(Value::as_str) == Some("schedule") =>
        {
            workspace_views::save_backup_schedule(store, body)
        }
        "backups.workspace.dispatch" => workspace_views::mutate_backup_destination(
            store,
            params.get("method").and_then(Value::as_str).unwrap_or(""),
            params.get("path").and_then(Value::as_str).unwrap_or(""),
            body,
        ),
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
                // An absent role or owner is the default; an unknown one is refused, never
                // saved as something else.
                role: match body.get("role") {
                    None | Some(Value::Null) => IpRole::Shared,
                    Some(v) => serde_json::from_value(v.clone()).map_err(|_| {
                        XpanelError::new(
                            ErrorCode::Validation,
                            "role must be shared, dedicated or mail",
                        )
                    })?,
                },
                owner_kind: match body.get("ownerKind") {
                    None | Some(Value::Null) => IpOwnerKind::Root,
                    Some(v) => serde_json::from_value(v.clone()).map_err(|_| {
                        XpanelError::new(
                            ErrorCode::Validation,
                            "ownerKind must be root, reseller or account",
                        )
                    })?,
                },
                owner_id: opt_str_param(body, "ownerId"),
                ptr_hostname: opt_str_param(body, "ptrHostname"),
                is_primary: body
                    .get("isPrimary")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                notes: opt_str_param(body, "notes").unwrap_or_default(),
                reserved: body.get("reserved").and_then(Value::as_bool),
                public_address: opt_str_param(body, "publicAddress")
                    .map(|p| p.trim().to_owned())
                    .filter(|p| !p.is_empty()),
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
            // Behind 1:1 NAT: the public address DNS publishes; null or empty clears it.
            if let Some(public) = body.get("publicAddress") {
                entry.public_address = public
                    .as_str()
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(str::to_owned);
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
        "mail.forwarders.create" => mail_routing::forwarders_create(store, caller, body, &opts),
        "mail.domain_forwarders.create" => {
            mail_routing::domain_forwarders_create(store, caller, body, &opts)
        }
        "mail.default_addresses.put" => {
            mail_routing::default_address_put(store, caller, body, &opts)
        }
        "mail.forwarders.delete" | "mail.domain_forwarders.delete" => {
            let from_query = params
                .get("query")
                .and_then(Value::as_str)
                .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("id=")))
                .map(str::to_owned);
            let id = params
                .get("id")
                .or_else(|| body.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or(from_query)
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "id is required"))?;
            mail_routing::delete(
                store,
                caller,
                &id,
                op == "mail.domain_forwarders.delete",
                &opts,
            )
        }
        "mail.mailing_lists.create" => mail_routing::lists_create(store, caller, body, &opts),
        "mail.mailing_lists.delete" => {
            let from_query = params
                .get("query")
                .and_then(Value::as_str)
                .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("id=")))
                .map(str::to_owned);
            let id = params
                .get("id")
                .or_else(|| body.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or(from_query)
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "id is required"))?;
            mail_routing::lists_delete(store, caller, &id, &opts)
        }
        "mail.mailing_lists.password" | "server.mailing_lists.password" => {
            let id = req_str_param(params, "id", "mailing list id is required")?;
            let hash = req_str_param(params, "passwordHash", "password hash is required")?;
            mail_routing::lists_password(store, caller, id, hash, &opts)
        }
        "mail.mailing_lists.moderation.put" => {
            let id = req_str_param(params, "id", "mailing list id is required")?;
            mail_routing::lists_moderation_put(store, caller, id, body, &opts)
        }
        "mail.filters.create" => mail_filters::create(store, caller, body),
        "server.notification_templates.save" => {
            xpanel_state::notification_templates::change(store, body, true)
        }
        "server.notification_templates.reset" => {
            xpanel_state::notification_templates::change(store, body, false)
        }
        "server.integrations.put" => integrations::webhooks_put(store, body),
        "server.config_as_code.apply" => config_as_code::apply(store, caller, body),
        "server.applications.put" => applications::withhold(store, body),
        "server.web_stats.put" => web_stats::put_policy(store, body),
        "server.metrics_export.put" => integrations::metrics_export_put(store, body),
        "server.error_reporting.put" => integrations::error_reporting_put(store, body),
        "mail.filters.reorder" => mail_filters::reorder(store, caller, body),
        "mail.filters.update" => {
            let id = req_str_param(params, "id", "filter id is required")?;
            mail_filters::update(store, caller, id, body)
        }
        "mail.filters.delete" => {
            let id = req_str_param(params, "id", "filter id is required")?;
            mail_filters::delete(store, caller, id, body)
        }
        "mail.vacation.put" => mail_responders::vacation_put(store, caller, body),
        "mail.spam_settings.put" => mail_spam::account_put(store, caller, params, body, &opts),
        "server.mail_outbound.lift" => mail_outbound::lift(store, caller, params, &opts),
        op if op.starts_with("mail.marketing.") => mail_marketing::mutate(
            store,
            &op["mail.marketing.".len()..].replacen('_', "/", 1),
            params,
            &opts,
        ),
        "server.mailx.put" => mail_policy::put(store, caller, params, &opts),
        "server.mailx.apply" => mail_policy::apply(store, params),
        "server.mailx.backups.create" => mail_policy::backup_create(store, caller, &opts),
        "server.mailx.restore" => mail_policy::restore(store, caller, body, &opts),
        "server.mailx.reset" => mail_policy::reset(store, caller, body, &opts),
        "server.mail_reports.send_limits.put" => mail_policy::send_limits_put(store, body, &opts),
        "server.ops.system_mail.put" => mail_policy::system_mail_put(store, body, &opts),
        "webmail.spam_preferences.update" => mail_spam::mailbox_put(store, caller, body, &opts),
        "webmail.mailing_lists.subscription" => {
            let id = req_str_param(params, "id", "mailing list id is required")?;
            mail_routing::mailbox_list_subscription(store, caller, id, body, &opts)
        }
        "webmail.mailing_lists.admin_signin" => {
            let id = req_str_param(params, "id", "mailing list id is required")?;
            let verified = params.get("verified").and_then(Value::as_bool) == Some(true);
            mail_routing::mailbox_list_admin_signin(store, caller, id, verified, &opts)
        }
        "webmail.mailing_lists.members" => {
            let id = req_str_param(params, "id", "mailing list id is required")?;
            let member = req_str_param(params, "member", "a member is one email address")?;
            let add = params.get("add").and_then(Value::as_bool) == Some(true);
            mail_routing::mailbox_list_members(store, caller, id, add, member, &opts)
        }
        "webmail.forwarders.update" => {
            mail_routing::mailbox_forwarders_put(store, caller, body, &opts)
        }
        "mail.autoresponders.put" | "mail.autoresponders.delete" => {
            mail_responders::autoresponder_change(
                store,
                caller,
                &query_object(params),
                body,
                op == "mail.autoresponders.delete",
            )
        }
        "mail.import_csv" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let rows = params
                .get("rows")
                .and_then(Value::as_array)
                .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "rows are required"))?;
            mail_import::run(store, aid, rows, false, &opts)
        }
        op if op.starts_with("mail_access.") => {
            mailbox_access::mutate(store, caller, op, params, &opts)
        }
        "account.mailx.archive.put" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            account_mailx::archive_put(store, caller, aid, body, &opts)
        }
        "account.mailx.greylisting.put" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            account_mailx::greylist_put(store, caller, aid, body, &opts)
        }
        "account.mailx.routing.put" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            account_mailx::routing_put(store, caller, aid, body, &opts)
        }
        "account.mailx.domains.put" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            mail_domains::put(store, aid, &body["change"], body["sound"] == true, &opts)
        }
        "account.mailx.apply" => account_mailx::apply_check(store, body),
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
                expires_at: team_end_date(body)?,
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
                m.expires_at = team_end_date(body)?;
            }
            if body.get("expiryReason").is_some() {
                m.expiry_reason = opt_str_param(body, "expiryReason");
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
                        "path": format!("/login/team-password#token={raw_token}"),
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
            let setting = xpanel_state::paths::AccountSetting::AnnouncementDismissals;
            let mut cur = store
                .read_account_setting(aid, setting)?
                .unwrap_or_else(|| json!({ "dismissedIds": [] }));
            if let Some(arr) = cur.get_mut("dismissedIds").and_then(Value::as_array_mut)
                && !arr.iter().any(|v| v.as_str() == Some(id))
            {
                arr.push(Value::String(id.to_owned()));
            }
            store.write_account_setting(aid, setting, &cur)?;
            Ok(cur)
        }
        "server.announcements.create" => announcements::change(
            store,
            caller.username(),
            announcements::Change::Create,
            body,
        ),
        "server.announcements.update"
        | "server.announcements.archive"
        | "server.announcements.delete" => {
            let id = req_str_param(params, "id", "announcement id is required")?;
            let change = match op {
                "server.announcements.update" => announcements::Change::Update(id),
                "server.announcements.archive" => announcements::Change::Archive(id),
                _ => announcements::Change::Delete(id),
            };
            announcements::change(store, caller.username(), change, body)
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
            store.server_settings().remove("panel/branding.json")?;
            let view = store.get_panel_branding()?;
            Ok(serde_json::to_value(view).unwrap_or(Value::Null))
        }
        "panel.branding.asset_put" => panel_branding::asset_put(store, params),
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
        "panel.languages.update" => panel_languages::update(store, caller.username(), body),
        "panel.languages.catalog_upload" => {
            panel_languages::catalog_upload(store, caller.username(), params)
                .and_then(|v| panel_languages::install_catalogs(store).map(|()| v))
        }
        "panel.languages.catalog_delete" => panel_languages::catalog_delete(store, params)
            .and_then(|v| panel_languages::install_catalogs(store).map(|()| v)),
        "panel.languages.copy_create" => {
            panel_languages::copy_create(store, caller.username(), body)
        }
        "panel.languages.copy_delete" => panel_languages::copy_delete(store, params),
        "panel.whmcs.put" => {
            let current_resp = build_whmcs_response(store, None)?;
            let current_rev = current_resp
                .get("revision")
                .and_then(Value::as_str)
                .unwrap_or("");
            check_cas_hex(
                params,
                current_rev,
                "billing settings changed; reload before saving",
            )?;
            let mut stored = store
                .server_settings()
                .read_or_default("panel/whmcs.json", json!({}))?;
            let Some(obj) = stored.as_object_mut() else {
                return Err(XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    "invalid stored billing state",
                ));
            };
            let existing_settings = obj
                .get("settings")
                .cloned()
                .unwrap_or_else(default_whmcs_settings_json);
            let mut next_settings = existing_settings.as_object().cloned().unwrap_or_default();
            for key in ["enabled", "whmcsUrl", "planMap"] {
                if let Some(val) = body.get(key) {
                    next_settings.insert(key.to_owned(), val.clone());
                }
            }
            if let Some(sent) = body.get("system") {
                let system = billing::system(Some(sent.as_str().unwrap_or("")))?;
                next_settings.insert("system".to_owned(), json!(system.id));
            }
            if let Some(sent) = body.get("allowedAddresses") {
                let allowed = billing::allowed_addresses(sent)?;
                next_settings.insert("allowedAddresses".to_owned(), allowed);
            }
            obj.insert("settings".to_owned(), Value::Object(next_settings));
            obj.insert("updatedAt".to_owned(), Value::String(now_iso_utc()));
            store
                .server_settings()
                .write_json("panel/whmcs.json", &stored)?;
            build_whmcs_response(store, None)
        }
        "panel.whmcs.token" => {
            let mut stored = store
                .server_settings()
                .read_or_default("panel/whmcs.json", json!({}))?;
            let Some(obj) = stored.as_object_mut() else {
                return Err(XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    "invalid stored billing state",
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
            store
                .server_settings()
                .write_json("panel/whmcs.json", &stored)?;
            build_whmcs_response(store, Some(secret))
        }
        "panel_access.gate.put" => {
            let view = workspace_views::build_panel_access(store)?;
            check_cas_hex(
                params,
                view["revision"].as_str().unwrap_or(""),
                "the panel gate changed; reload and retry",
            )?;
            fn field<T: serde::de::DeserializeOwned>(
                body: &Value,
                k: &str,
            ) -> xpanel_core::Result<T> {
                serde_json::from_value(body.get(k).cloned().unwrap_or(Value::Null)).map_err(|e| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        format!("invalid panel gate {k}: {e}"),
                    )
                })
            }
            let basic_auth = match body.get("basicAuth") {
                None | Some(Value::Null) => None,
                Some(ba) => {
                    let username =
                        req_str_param(ba, "username", "basic authentication needs a username")?;
                    // The route hashed a new password; without one the saved hash stays for the same user.
                    let password_hash = match ba.get("passwordHash").and_then(Value::as_str) {
                        Some(hash) => hash.to_owned(),
                        None => store
                            .get_panel_gate()?
                            .policy
                            .basic_auth
                            .filter(|saved| saved.username == username)
                            .map(|saved| saved.password_hash)
                            .ok_or_else(|| {
                                XpanelError::new(
                                    ErrorCode::Validation,
                                    "enter a password for this basic authentication username",
                                )
                            })?,
                    };
                    Some(xpanel_state::PanelGateBasicAuth {
                        username: username.to_owned(),
                        password_hash,
                        listeners: serde_json::from_value(
                            ba.get("listeners").cloned().unwrap_or(Value::Null),
                        )
                        .map_err(|e| {
                            XpanelError::new(
                                ErrorCode::Validation,
                                format!("invalid basic authentication listeners: {e}"),
                            )
                        })?,
                    })
                }
            };
            store.save_panel_gate(&PanelGatePolicy {
                entrance: field(body, "entrance")?,
                response: field(body, "response")?,
                basic_auth,
                stopped: field(body, "stopped")?,
            })?;
            workspace_views::build_panel_access(store)
        }
        "panel_access.service" => {
            let inner = body.get("policy").cloned().unwrap_or_else(|| body.clone());
            let mut policy = store.get_panel_gate().map(|r| r.policy).unwrap_or_default();
            let stopped = inner.get("stopped").cloned().ok_or_else(|| {
                XpanelError::new(ErrorCode::Validation, "stopped listener list is required")
            })?;
            policy.stopped = serde_json::from_value(stopped).map_err(|e| {
                XpanelError::new(
                    ErrorCode::Validation,
                    format!("invalid stopped listeners: {e}"),
                )
            })?;
            let saved = store.save_panel_gate(&policy)?;
            Ok(serde_json::to_value(saved).unwrap_or(Value::Null))
        }
        "panel_access.put" => {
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
            let minutes = body
                .get("lifetimeMinutes")
                .and_then(Value::as_i64)
                .filter(|m| (5..=1440).contains(m))
                .filter(|_| body.as_object().is_some_and(|o| o.len() == 2))
                .ok_or_else(|| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        "the lifetime must be 5 to 1440 minutes",
                    )
                })?;
            let note = body
                .get("note")
                .and_then(Value::as_str)
                .filter(|n| n.chars().count() <= 128 && !n.chars().any(char::is_control))
                .ok_or_else(|| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        "the note must be one line of at most 128 characters",
                    )
                })?;
            let mut raw = [0u8; 40];
            rand::RngExt::fill(&mut rand::rng(), &mut raw);
            // The token exists only in this reply; the file keeps its hash.
            let token = URL_SAFE_NO_PAD.encode(&raw[..32]);
            let now = OffsetDateTime::now_utc();
            let iso = xpanel_state::format_iso_utc;
            let link = xpanel_state::PanelTemporaryLogin {
                id: hex::encode(&raw[32..]),
                token_hash: handoff::temporary_login_token_hash(&token),
                note: note.to_owned(),
                issuer_id: caller.principal_id().to_owned(),
                issuer: caller.username().to_owned(),
                created_at: iso(now),
                expires_at: iso(now + Duration::minutes(minutes)),
                used_at: None,
                revoked_at: None,
            };
            store.change_panel_temporary_logins(|cur| {
                // Links that ended over 30 days ago drop off; the file keeps at most 64.
                let keep_after = iso(now - Duration::days(30));
                cur.logins.retain(|l| l.expires_at > keep_after);
                let excess = cur.logins.len().saturating_sub(63);
                cur.logins.drain(..excess);
                cur.logins.push(link.clone());
                Some(())
            })?;
            Ok(json!({
                "id": link.id,
                "note": link.note,
                "issuer": link.issuer,
                "createdAt": link.created_at,
                "expiresAt": link.expires_at,
                "usedAt": null,
                "revokedAt": null,
                "state": "active",
                "url": format!("/login/temporary/{token}"),
            }))
        }
        "panel_access.temporary.revoke" => {
            let id = req_str_param(body, "id", "temporary login id is required")?;
            let saved = store.change_panel_temporary_logins(|cur| {
                for entry in &mut cur.logins {
                    if entry.id == id && entry.revoked_at.is_none() {
                        entry.revoked_at = Some(now_iso_utc());
                    }
                }
                Some(cur.clone())
            })?;
            Ok(json!({ "temporary": saved }))
        }
        "setup.wizard.completed" => match store.get_server_settings()? {
            None => Err(XpanelError::with_detail(
                ErrorCode::PreconditionFailed,
                "save the server settings before completing setup",
                BTreeMap::from([("stateChanged".to_owned(), Value::Bool(false))]),
            )),
            Some(s) if s.setup_completed_at.is_some() => Err(XpanelError::with_detail(
                ErrorCode::Conflict,
                "setup is already complete",
                BTreeMap::from([("stateChanged".to_owned(), Value::Bool(false))]),
            )),
            Some(_) => {
                store.mark_setup_completed(&opts)?;
                Ok(json!({ "ok": true, "setupComplete": true }))
            }
        },
        "server.settings.put" => server_settings::put(store, body, &opts),
        "server.tweak_settings.put" => tweak_settings::put(store, body),
        "server.hostname.set" => server_settings::set_hostname(store, body, &opts),
        "server.default_site.put" => server_settings::default_site_put(store, body, &opts),
        "server.ftp.settings.put" => server_settings::ftp_put(store, body, &opts),
        "server.dns_cluster.put" => dns_cluster::put_settings(store, body),
        "server.dns_cluster.inbound.issue" => {
            dns_cluster::issue_inbound(store, body, caller.principal_id())
        }
        "server.dns_cluster.inbound.revoke" => {
            let n = req_str_param(params, "name", "a member name is required")?;
            dns_cluster::revoke_inbound(store, n, body)
        }
        "server.dns_cluster.member.add" => dns_cluster::add_member(store, body),
        "server.dns_cluster.member.remove" => {
            let n = req_str_param(params, "name", "a member name is required")?;
            dns_cluster::remove_member(store, n, body)
        }
        "server.dns_cluster.member.update" => {
            let n = req_str_param(params, "name", "a member name is required")?;
            dns_cluster::update_member(store, n, body)
        }
        "server.nginx_proxy.cache" => {
            let changed = edge_cache::change_many(store, body)?;
            let mut view = workspace_views::build_server_nginx_proxy(store)?;
            view["changed"] = json!(changed);
            view["reconcile"] = Value::Null;
            Ok(view)
        }
        "account.edge_cache.post" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            edge_cache::change(store, aid, body)
        }
        "account.waf.put" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let switch = |key: &str| body.get(key).and_then(Value::as_bool);
            let (Some(domain), 3, Some(change)) = (
                body.get("domain").and_then(Value::as_str),
                body.as_object().map_or(0, |o| o.len()),
                switch("modsecurity")
                    .map(|on| ("modsecurity", on))
                    .or_else(|| switch("blockAiCrawlers").map(|on| ("blockAiCrawlers", on))),
            ) else {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "give domain, expectedRevision and one of modsecurity or blockAiCrawlers",
                ));
            };
            if !store
                .list_domains(Some(aid))?
                .iter()
                .any(|d| d.name == domain)
            {
                return Err(XpanelError::new(ErrorCode::NotFound, "domain not found"));
            }
            let current = workspace_views::build_account_waf(store, aid)?;
            let expected = req_str_param(body, "expectedRevision", "expectedRevision is required")?;
            if current["revision"].as_str() != Some(expected) {
                return Err(XpanelError::new(
                    ErrorCode::Conflict,
                    "the ModSecurity switches changed; reload before saving",
                ));
            }
            let mut sites = store
                .get_sec_waf_sites()?
                .map(|r| r.policy)
                .unwrap_or_default();
            // The rules the site does without outlive the switch; "on" alone is the default and
            // takes no entry.
            let own = sites.of(domain, aid).cloned();
            let mut entry = own.unwrap_or_else(|| SecWafSiteEntry::as_server(aid.to_owned()));
            match change {
                ("modsecurity", on) => {
                    entry.modsecurity = on;
                    entry.level = None;
                }
                (_, on) => entry.block_ai_crawlers = Some(on),
            }
            if entry.follows_server() {
                sites.sites.remove(domain);
            } else {
                sites.sites.insert(domain.to_owned(), entry);
            }
            store.save_sec_waf_sites(&sites)?;
            workspace_views::build_account_waf(store, aid)
        }
        "account.ip_blocker.post" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let expected = req_str_param(body, "expectedRevision", "expectedRevision is required")?;
            // The route parsed the input; every entry must still be one canonical block.
            let canonical = |entry: &Value| {
                entry
                    .as_str()
                    .filter(|e| ip_blocker::parse_input(e).is_ok_and(|b| b == [*e]))
                    .map(str::to_owned)
                    .ok_or_else(|| {
                        XpanelError::new(ErrorCode::Validation, "a block entry is not canonical")
                    })
            };
            let change = match (body.get("add"), body.get("remove")) {
                (Some(Value::Array(add)), None) if !add.is_empty() => ip_blocker::Change::Add(
                    add.iter()
                        .map(canonical)
                        .collect::<xpanel_core::Result<_>>()?,
                ),
                (None, Some(remove)) => ip_blocker::Change::Remove(canonical(remove)?),
                _ => {
                    return Err(XpanelError::new(
                        ErrorCode::Validation,
                        "a change takes expectedRevision and exactly one of add or remove",
                    ));
                }
            };
            ip_blocker::change(store, aid, expected, change)
        }
        "account.php_ini.apply" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            server_php::account_ini_apply(store, aid, body, &opts)
        }
        "account.php_slow_log.set" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            server_php::account_slow_log_set(store, aid, body, &opts)
        }
        "account.git.register"
        | "account.git.remove"
        | "account.git.release"
        | "account.git.webhook" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            account_git::change(
                store,
                aid,
                op.trim_start_matches("account.git."),
                body,
                &opts,
            )
        }
        "account.proxy_projects.create"
        | "account.proxy_projects.put"
        | "account.proxy_projects.delete"
        | "account.proxy_projects.rules.add"
        | "account.proxy_projects.rules.delete" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            proxy_projects::change(
                store,
                aid,
                op.trim_start_matches("account.proxy_projects."),
                params.get("id").and_then(Value::as_str),
                body,
                &proxy_projects::runtime_ports_of(params),
                &proxy_projects::system_resolve,
            )
        }
        "account.proxy_rules.create" | "account.proxy_rules.put" | "account.proxy_rules.delete" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let change = match op {
                "account.proxy_rules.create" => nginx_proxy::RuleChange::Add,
                "account.proxy_rules.put" => nginx_proxy::RuleChange::Update,
                _ => nginx_proxy::RuleChange::Remove,
            };
            nginx_proxy::account_change(
                store,
                aid,
                change,
                params.get("target").and_then(Value::as_str),
                body,
                &proxy_projects::runtime_ports_of(params),
                &proxy_projects::system_resolve,
            )
        }
        "ftp.anonymous.put" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            ftp_anonymous::change(store, aid, body)
        }
        "logs.settings.put" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            let mut acc = store
                .get_account_by_id(aid)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
            let defaults = log_archive_defaults(store)?;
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
                &xpanel_state::paths::account_file(&acc.username),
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
        "web_stats.account.put" => {
            let aid = req_str_param(params, "accountId", "accountId is required")?;
            web_stats::put_choices(store, aid, body)
        }
        "databases.site_copy" => site_copies::prepare(store, caller.username(), params, &opts),
        "databases.site_copy_settle" => site_copies::settled(store, params, &opts),
        "databases.site_copy_delete" => site_copies::delete(store, params, &opts),
        "applications.add" => applications::add(store, caller.username(), params, &opts),
        "applications.job" => applications::job(store, params),
        "applications.settle" => applications::settled(store, params, &opts),
        "site_copies.record" => site_copies::record(store, params),
        "transfers.credentials.create" | "transfers.credentials.delete" => {
            let rel = "transfers/credentials.json";
            let mut cur = store
                .server_settings()
                .read_or_default(rel, json!({ "credentials": [] }))?;
            let before = workspace_views::build_transfers_credentials(store)?;
            check_cas_hex(
                params,
                before["revision"].as_str().unwrap_or(""),
                "transfer credentials changed; read them again",
            )?;
            let list = cur
                .get_mut("credentials")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| {
                    XpanelError::new(
                        ErrorCode::PreconditionFailed,
                        "stored transfer credentials require inspection",
                    )
                })?;
            let changed = if op == "transfers.credentials.create" {
                let label = req_str_param(body, "label", "a credential label is required")?;
                let fingerprint = req_str_param(body, "fingerprint", "fingerprint is required")?;
                let sealed = req_str_param(body, "sealedToken", "sealedToken is required")?;
                if list.len() >= workspace_views::TRANSFER_CREDENTIAL_LIMIT {
                    return Err(XpanelError::new(
                        ErrorCode::LimitExceeded,
                        format!(
                            "at most {} source credentials can be stored",
                            workspace_views::TRANSFER_CREDENTIAL_LIMIT
                        ),
                    ));
                }
                let field =
                    |c: &Value, k: &str| c.get(k).and_then(Value::as_str).map(str::to_owned);
                if list
                    .iter()
                    .any(|c| field(c, "label").is_some_and(|l| l.eq_ignore_ascii_case(label)))
                {
                    return Err(XpanelError::new(
                        ErrorCode::Conflict,
                        "a credential with this label exists",
                    ));
                }
                if list
                    .iter()
                    .any(|c| field(c, "fingerprint").as_deref() == Some(fingerprint))
                {
                    return Err(XpanelError::new(
                        ErrorCode::Conflict,
                        "this token is already stored",
                    ));
                }
                let id = Uuid::new_v4().to_string();
                list.push(json!({
                    "id": id,
                    "label": label,
                    "kind": "api-token",
                    "fingerprint": fingerprint,
                    "sealedToken": sealed,
                    "createdAt": now_iso_utc(),
                    "createdBy": caller.username(),
                }));
                id
            } else {
                let id = req_str_param(params, "id", "credential id is required")?.to_owned();
                let n = list.len();
                list.retain(|c| c.get("id").and_then(Value::as_str) != Some(id.as_str()));
                if list.len() == n {
                    return Err(XpanelError::new(
                        ErrorCode::NotFound,
                        "transfer credential not found",
                    ));
                }
                id
            };
            store.server_settings().write_json(rel, &cur)?;
            let mut out = workspace_views::build_transfers_credentials(store)?;
            out["changed"] = Value::String(changed);
            Ok(out)
        }
        "transfers.sessions.create" => transfer_sessions::create(store, caller, body),
        "transfers.sessions.discovered" => transfer_sessions::discovered(store, params),
        "transfers.sessions.update" => transfer_sessions::update(store, params),
        "transfers.sessions.delete" => transfer_sessions::delete(
            store,
            req_str_param(params, "id", "transfer session id is required")?,
        ),
        "server.account_templates.create" => account_templates::change(
            store,
            caller.username(),
            account_templates::Change::Create,
            body,
        ),
        "server.account_templates.update" | "server.account_templates.delete" => {
            let id = req_str_param(params, "id", "template id is required")?;
            let change = if op == "server.account_templates.update" {
                account_templates::Change::Update(id)
            } else {
                account_templates::Change::Delete(id)
            };
            account_templates::change(store, caller.username(), change, body)
        }
        "server.hooks.create"
        | "server.hooks.update"
        | "server.hooks.delete"
        | "server.hooks.move" => {
            let id = opt_str_param(params, "id").unwrap_or_default();
            lifecycle_hooks::change(store, op, &id, body)
        }
        "server.themes.install" => theme_packages::install(store, body, caller.username()),
        "server.themes.clone" => theme_packages::clone(
            store,
            req_str_param(params, "id", "theme id is required")?,
            body,
            caller.username(),
        ),
        "server.themes.delete" => {
            theme_packages::delete(store, req_str_param(params, "id", "theme id is required")?)
        }
        "server.registered_apps.save" => registered_apps::save(store, body),
        "server.registered_apps.delete" => registered_apps::remove(
            store,
            req_str_param(params, "name", "an application name is required")?,
        ),
        "server.plugins.delete" => plugin_generator::remove(
            store,
            req_str_param(params, "name", "plugin name is required")?,
        ),
        "server.plugins.install" => {
            let rel = "plugins/installed.json";
            let mut cur = store
                .server_settings()
                .read_or_default(rel, json!({ "plugins": [] }))?;
            let record = plugin_generator::install_record(store, body, caller.username())?;
            if let Some(arr) = cur.get_mut("plugins").and_then(Value::as_array_mut) {
                arr.retain(|p| p["name"] != record["name"]);
                arr.push(record);
            }
            store.server_settings().write_json(rel, &cur)?;
            Ok(cur)
        }
        "server.file_sharing.put" => {
            let keys: Vec<&String> = body
                .as_object()
                .map(|o| o.keys().collect())
                .unwrap_or_default();
            let expected = body
                .get("expectedSavedRevision")
                .and_then(Value::as_str)
                .filter(|_| keys.len() == 2)
                .ok_or_else(|| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        "a config and the observed saved revision are required",
                    )
                })?;
            let mut config = body.get("config").cloned().unwrap_or(Value::Null);
            // A share the page adds has no id yet; it gets one here and keeps it.
            for share in config
                .get_mut("shares")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                if let Some(obj) = share.as_object_mut()
                    && !obj.contains_key("id")
                {
                    let n = Uuid::new_v4().as_u128();
                    let tail: String = (0..16)
                        .map(|i| {
                            char::from(
                                b"0123456789abcdefghijklmnopqrstuvwxyz"
                                    [((n >> (i * 6)) % 36) as usize],
                            )
                        })
                        .collect();
                    obj.insert("id".to_owned(), json!(format!("shr_{tail}")));
                }
            }
            let parsed = xpanel_os::nfs::parse_share_config(&config)?;
            let current = workspace_views::build_server_file_sharing(store)?;
            if current["savedRevision"].as_str() != Some(expected) {
                return Err(XpanelError::new(
                    ErrorCode::Conflict,
                    "saved shares changed; reload before saving",
                ));
            }
            store
                .server_settings()
                .write_json("file-sharing/shares.json", &parsed)?;
            workspace_views::build_server_file_sharing(store)
        }
        "server.file_sharing.apply" => {
            let current = workspace_views::build_server_file_sharing(store)?;
            if current["invalid"] == json!(true) {
                return Err(XpanelError::new(
                    ErrorCode::PreconditionFailed,
                    "saved shares require review before they are applied",
                ));
            }
            for (field, key) in [
                ("expectedRevision", "savedRevision"),
                ("expectedActiveRevision", "activeRevision"),
            ] {
                if body.get(field).and_then(Value::as_str) != current[key].as_str() {
                    return Err(XpanelError::new(
                        ErrorCode::Conflict,
                        "shares changed since they were read; reload before applying",
                    ));
                }
            }
            store
                .server_settings()
                .write_json("file-sharing/applied.json", &current["config"])?;
            Ok(json!({ "appliedRevision": current["savedRevision"] }))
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
            let account_id = req_str_param(params, "accountId", "accountId is required")?;
            let username = req_str_param(params, "username", "username is required")?;
            // Read, checked and written as one step: other accounts save their links in this file too.
            let mut lease = store.acquire_writer_lease()?;
            let rel = "file-sharing/links.json";
            let cur = store
                .server_settings()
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
            let own = live.iter().filter(|r| r["accountId"] == account_id).count();
            if own >= ACCOUNT_SHARE_LINKS {
                return Err(XpanelError::new(
                    ErrorCode::LimitExceeded,
                    "at most 50 share links of an account can be active",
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
            let row = json!({
                "id": link_id,
                "tokenHash": token_hash,
                "accountId": account_id,
                "username": username,
                "file": path,
                "sizeBytes": params["_shared"]["sizeBytes"],
                "inode": params["_shared"]["inode"],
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
            store
                .server_settings()
                .write_json_under(&mut lease, rel, &next_doc)?;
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
            let mut lease = store.acquire_writer_lease()?;
            let cur = store
                .server_settings()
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
            store.server_settings().write_json_under(
                &mut lease,
                rel,
                &json!({ "links": next_rows }),
            )?;
            Ok(json!({ "revoked": id }))
        }
        "server.ops.update_preferences.put" => {
            let rel = update_policy::PREFERENCES_FILE;
            let current = UpdatePreferences::from_saved(
                store.server_settings().read_value_if_exists(rel)?.as_ref(),
            );
            let cur_rev = panel_config_revision("update-preferences", &json!(current));
            if let Some(exp) = body.get("expectedRevision").and_then(Value::as_str)
                && exp != cur_rev
            {
                return Err(XpanelError::new(
                    ErrorCode::Conflict,
                    "update preferences changed; reload before saving",
                ));
            }
            let next = config_cluster::update_preferences(body)?;
            store.server_settings().write_json(rel, &next)?;
            Ok(update_preferences_view(&next))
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
                    // A setting this policy does not hold is refused, not ignored.
                    let known = json!(SecWafPolicy::default());
                    if let Some(extra) =
                        inner.as_object().into_iter().flatten().find_map(|(k, _)| {
                            (k != "expectedRevision" && known.get(k).is_none()).then_some(k)
                        })
                    {
                        return Err(XpanelError::new(
                            ErrorCode::Validation,
                            format!("unknown field {extra}"),
                        ));
                    }
                    let pol: SecWafPolicy = serde_json::from_value(inner).map_err(|e| {
                        XpanelError::new(ErrorCode::Validation, format!("invalid WAF policy: {e}"))
                    })?;
                    store.save_sec_waf(&pol)?;
                    let mut out = build_sec_waf_response(store)?;
                    if let Some(obj) = out.as_object_mut() {
                        obj.insert(
                            "reconcile".to_owned(),
                            Value::String("requested".to_owned()),
                        );
                    }
                    Ok(out)
                }
                "waf/sites" => {
                    let cur = build_sec_waf_sites_response(store)?;
                    check_cas_hex(
                        params,
                        cur["revision"].as_str().unwrap_or(""),
                        "the protection of the sites changed; reload before saving",
                    )?;
                    let pol: SecWafSites = serde_json::from_value(inner).map_err(|e| {
                        XpanelError::new(
                            ErrorCode::Validation,
                            format!("invalid WAF sites policy: {e}"),
                        )
                    })?;
                    store.save_sec_waf_sites(&pol)?;
                    build_sec_waf_sites_response(store)
                }
                "waf/site" => {
                    let cur = build_sec_waf_sites_response(store)?;
                    check_cas_hex(
                        params,
                        cur["revision"].as_str().unwrap_or(""),
                        "the protection of the sites changed; reload before saving",
                    )?;
                    let change: WafSiteChange = serde_json::from_value(inner).map_err(|e| {
                        XpanelError::new(ErrorCode::Validation, format!("invalid change: {e}"))
                    })?;
                    change_waf_site(store, change)?;
                    build_sec_waf_sites_response(store)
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
                    if client_addr.is_string()
                        && !ingress_gate::listener_admits(&pol.listeners.xwhm, client_addr.as_str())
                    {
                        return Err(XpanelError::with_detail(
                            ErrorCode::SelfLockout,
                            "the xWHM list does not include the address of this session",
                            [("reason".to_owned(), json!("self_lockout"))].into(),
                        ));
                    }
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
                    if client_addr.as_str().is_some_and(|ip| {
                        auth::address_rule(&pol.lockout, ip) == auth::AddressRule::Denied
                    }) {
                        return Err(XpanelError::with_detail(
                            ErrorCode::SelfLockout,
                            "the denied addresses include the address of this session",
                            [("reason".to_owned(), json!("self_lockout"))].into(),
                        ));
                    }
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
                        .ok_or_else(|| {
                            XpanelError::new(
                                ErrorCode::Validation,
                                "verifiedIpSignIn must be true or false",
                            )
                        })?;
                    store.server_settings().write_json(
                        security_questions::POLICY_FILE,
                        &json!({ "verifiedIpSignIn": verified_ip, "updatedAt": now_iso_utc() }),
                    )?;
                    build_security_questions_response(store)
                }
                _ => Err(XpanelError::new(
                    ErrorCode::NotFound,
                    "unknown security setting",
                )),
            }
        }
        "server.php.dispatch" => {
            let path = params.get("path").and_then(Value::as_str).unwrap_or("");
            let observed = &params["_observedPhp"];
            match path {
                "default-version" => server_php::default_version_put(store, body, observed, &opts),
                "assign" => server_php::assign(store, body, observed, &opts),
                "pool-defaults" => server_php::pool_defaults_put(store, body, &opts),
                "ini/apply" => server_php::ini_apply(store, body, &opts),
                "exceptions" => server_php::exception_grant(store, caller.username(), body, &opts),
                _ => match path.strip_prefix("exceptions/") {
                    Some(account) => server_php::exception_revoke(store, account, body, &opts),
                    None => Err(XpanelError::new(
                        ErrorCode::NotFound,
                        "PHP settings path not found",
                    )),
                },
            }
        }
        "server.databases.access_hosts.put" => server_databases::access_hosts_put(store, body),
        "server.databases.access_hosts.push" => server_databases::access_hosts_push(store, &opts),
        "server.databases.settings.put" => server_databases::settings_put(store, body),
        "server.databases.phpmyadmin_access.put" => server_databases::phpmyadmin_access_put(
            store,
            body,
            &params["host"],
            params["passwordHash"].as_str(),
        ),
        "server.databases.ownership" => {
            let observed: Vec<String> = params
                .get("_observedDatabases")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let adopted: Vec<server_databases::AdoptedUser> = params
                .get("_adoptedUsers")
                .map(|v| serde_json::from_value(v.clone()))
                .transpose()
                .map_err(|_| {
                    XpanelError::new(
                        ErrorCode::ServiceUnavailable,
                        "the database users could not be read",
                    )
                })?
                .unwrap_or_default();
            let plan = server_databases::map_plan(store, body, &observed, &adopted)?;
            server_databases::map_apply(store, body, plan, &opts)
        }
        "server.databases.postgresql.roles" => server_databases::create_account_roles(
            store,
            || {
                let mut secret = [0u8; 24];
                rand::RngExt::fill(&mut rand::rng(), &mut secret);
                xpanel_os::pg_scram::scram_verifier(&hex::encode(secret))
            },
            &opts,
        ),
        "server.default_index.post" | "server.default_index.put" => {
            default_index::save(store, params, &opts)
        }
        "server.demo_mode.put" => demo_mode::put(store, body),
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
        "accounts": tok.accounts,
        "domains": tok.domains.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(),
        "createdAt": tok.created_at,
        "expiresAt": tok.expires_at,
        "lastUsedAt": tok.last_used_at,
        "lastUsedIp": tok.last_used_ip,
        "revokedAt": tok.revoked_at,
        "state": token_state(tok, now_iso),
    })
}

fn valid_token_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 50
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn issuer_tokens(db: &Db, caller: &CallerContext) -> xpanel_core::Result<Vec<ApiTokenRecord>> {
    Ok(list_api_tokens_for_principal(db, caller.principal_id())?
        .into_iter()
        .filter(|t| caller.owns_token_subject(&t.subject))
        .collect())
}

fn require_issuer_token(tokens: &[ApiTokenRecord], id: &str) -> xpanel_core::Result<()> {
    if !tokens.iter().any(|t| t.id == id) {
        return Err(XpanelError::new(ErrorCode::NotFound, "API token not found"));
    }
    Ok(())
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

    if op.starts_with("owner_api_tokens.") && !caller.is_some_and(CallerContext::manages_own_tokens)
    {
        return Err(XpanelError::new(
            ErrorCode::Forbidden,
            "a direct sign-in is required to manage API tokens",
        ));
    }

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
            Ok(json!({ "entries": entries }))
        }
        "audit.page" => {
            let c = caller.ok_or_else(|| {
                XpanelError::new(ErrorCode::Unauthenticated, "caller context is required")
            })?;
            audit_log::page(db, c, params["query"].as_str().unwrap_or_default())
        }
        "audit.integrity" | "panel_access.temporary.activity" => {
            if !caller.is_some_and(|c| c.is_root()) {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "root administrator access is required",
                ));
            }
            if op == "audit.integrity" {
                return Ok(json!({ "chain": verify_audit_log_status(db)? }));
            }
            let id = req_str_param(params, "id", "the link id is required")?;
            let entries = list_audit(
                db,
                &AuditQuery {
                    actor: Some(handoff::temporary_actor(id)),
                    ..AuditQuery::default()
                },
            )?;
            Ok(json!({ "entries": entries }))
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
                "entries": rows,
            }))
        }
        "jobs.list" => {
            let qmap = parse_query_map(params.get("query").and_then(Value::as_str).unwrap_or(""));
            let status = match qmap.get("status").map(String::as_str) {
                None | Some("") => None,
                Some("queued") => Some(JobStatus::Queued),
                Some("running") => Some(JobStatus::Running),
                Some("succeeded") => Some(JobStatus::Succeeded),
                Some("failed") => Some(JobStatus::Failed),
                Some("cancelled") => Some(JobStatus::Cancelled),
                Some(_) => {
                    return Err(XpanelError::new(
                        ErrorCode::Validation,
                        "status must be queued, running, succeeded, failed or cancelled",
                    ));
                }
            };
            let number = |key: &str| {
                qmap.get(key)
                    .map(|v| {
                        v.parse::<usize>().map_err(|_| {
                            XpanelError::new(
                                ErrorCode::Validation,
                                format!("{key} must be a whole number"),
                            )
                        })
                    })
                    .transpose()
            };
            let search = match qmap.get("q").filter(|text| !text.trim().is_empty()) {
                Some(text) => {
                    let needle = text.trim().to_lowercase();
                    let ar = xpanel_core::translator(Locale::Ar);
                    Some(JobSearch {
                        text: text.clone(),
                        named_summaries: job_summary_messages(db)?
                            .into_iter()
                            .filter(|id| {
                                ar.translation(id)
                                    .is_some_and(|name| name.to_lowercase().contains(&needle))
                            })
                            .collect(),
                    })
                }
                None => None,
            };
            let query = JobQuery {
                account_id: qmap.get("accountId").cloned(),
                // Set by the route for a reseller, never from the query string.
                account_ids: params["accountIds"].as_array().map(|ids| {
                    ids.iter()
                        .filter_map(|id| id.as_str().map(str::to_owned))
                        .collect()
                }),
                status,
                kind_prefix: qmap.get("kindPrefix").cloned(),
                search,
                limit: number("limit")?,
                offset: match number("cursor")? {
                    Some(offset) => offset,
                    None => number("offset")?.unwrap_or(0),
                },
            };
            let total = count_jobs(db, &query)?;
            let jobs: Vec<Value> = list_jobs(db, &query)?
                .iter()
                .map(|j| job_view(j, reader_locale_param(params)))
                .collect();
            let read = query.offset + jobs.len();
            let next = (!jobs.is_empty() && (read as u64) < total).then(|| read.to_string());
            Ok(json!({ "jobs": jobs, "total": total, "nextCursor": next }))
        }
        "jobs.get" | "accounts.operation.get" => {
            let id = req_str_param(params, "id", "job id is required")?;
            let job = get_job(db, id)?
                // Root reads every job here, a reseller the accounts it created.
                .filter(|job| {
                    op == "jobs.get"
                        || caller.is_some_and(|c| {
                            c.is_root()
                                || (job.kind == account_provision::KIND
                                    && job.actor == c.username())
                        })
                })
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "job not found"))?;
            let view = job_view(&job, reader_locale_param(params));
            Ok(json!({ "job": view, "operation": view }))
        }
        "admin_notifications.list" => {
            admin_home::inbox(db, params.get("marks"), reader_locale_param(params))
        }
        "generations.latest_active" => Ok(json!({ "generation": latest_active_generation(db)? })),
        "generations.previous" => Ok(json!({ "generation": previous_generation(db)? })),
        "generations.workspace" => Ok(json!({ "generations": list_generations(db, Some(25))? })),
        "metrics.host_performance" => workspace_views::performance::history(
            db,
            params["window"].as_str().unwrap_or("24h"),
            session::now_ms(),
        ),
        "sessions.list_for_principal" => {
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
        "api_tokens.active_count" | "owner_api_tokens.list" => {
            let c = caller.ok_or_else(|| {
                XpanelError::new(ErrorCode::Unauthenticated, "authentication required")
            })?;
            let tokens = issuer_tokens(db, c)?;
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
                // The role a new token inherits and the scope resources it may narrow to.
                let role = c.token_role();
                Ok(json!({
                    "tokens": views,
                    "usageRecorded": true,
                    "role": role.as_str(),
                    "resources": xpanel_contract::issuer_resources(role, c.token_team_roles()),
                }))
            }
        }
        "owner_api_tokens.create" => {
            let Some(c) = caller else {
                return Err(XpanelError::new(
                    ErrorCode::Unauthenticated,
                    "authentication required",
                ));
            };
            let role = c.token_role();
            let invalid =
                |_| XpanelError::new(ErrorCode::Validation, "invalid API token restrictions");
            let subject: TokenSubject =
                serde_json::from_value(params["subject"].clone()).map_err(invalid)?;
            if !c.owns_token_subject(&subject) {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "the API token issuer is no longer authorized",
                ));
            }
            let accounts = serde_json::from_value(params["accountIds"].clone()).map_err(invalid)?;
            let domains = serde_json::from_value(params["domains"].clone()).map_err(invalid)?;
            let body = body_of(params);
            let name = req_str_param(body, "name", "token name is required")?;
            if !valid_token_name(name) {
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
            // A token only narrows its issuer's role: it may name the role's scopes, nothing else.
            let resources = xpanel_contract::issuer_resources(role, c.token_team_roles());
            if let Some(scope) = scopes
                .iter()
                .find(|s| !xpanel_contract::scope_fits_resources(s, &resources))
            {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    format!("the scope {scope} is not one this role can hold"),
                ));
            }
            if body.get("readOnly").is_some_and(|v| !v.is_boolean())
                || (body.get("readOnly").and_then(Value::as_bool) == Some(true)
                    && scopes.iter().any(|s| !s.ends_with(":read")))
            {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "a read-only token cannot grant write scopes",
                ));
            }
            let days = body
                .get("expiresInDays")
                .and_then(Value::as_i64)
                .filter(|d| (1..=365).contains(d))
                .ok_or_else(|| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        "an explicit expiry from 1 to 365 days is required",
                    )
                })?;
            let allowed_ips: Vec<String> = body
                .get("allowedIps")
                .map(|v| serde_json::from_value(v.clone()))
                .transpose()
                .map_err(|_| {
                    XpanelError::new(
                        ErrorCode::Validation,
                        "allowedIps must be a list of addresses",
                    )
                })?
                .unwrap_or_default();
            if allowed_ips.len() > 16 {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "at most 16 allowedIps are permitted",
                ));
            }
            let existing = issuer_tokens(db, c)?;
            // A revoked or expired token stays in the list as history and does not hold its name.
            if existing.iter().any(|t| {
                t.name.eq_ignore_ascii_case(name) && token_state(t, &now_rfc3339) == "active"
            }) {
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
                    accounts,
                    domains,
                    subject,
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
            if !valid_token_name(name) {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "invalid API token name format",
                ));
            }
            require_issuer_token(&issuer_tokens(db, c)?, id)?;
            let updated = rename_api_token(db, id, c.principal_id(), name)?;
            Ok(json!({ "token": token_public_view(&updated, &now_rfc3339) }))
        }
        "owner_api_tokens.revoke" => {
            let Some(c) = caller else {
                return Err(XpanelError::new(
                    ErrorCode::Unauthenticated,
                    "authentication required",
                ));
            };
            let tokens = issuer_tokens(db, c)?;
            let body = body_of(params);
            if let Some(ids) = body.get("ids") {
                let invalid =
                    || XpanelError::new(ErrorCode::Validation, "invalid API token restrictions");
                let ids = ids
                    .as_array()
                    .filter(|v| !v.is_empty() && v.len() <= 50)
                    .ok_or_else(invalid)?;
                let mut revoked = Vec::new();
                // Check the whole selection before changing any credential.
                for v in ids {
                    let id = v.as_str().ok_or_else(invalid)?;
                    require_issuer_token(&tokens, id)?;
                    revoked.push(id.to_owned());
                }
                for id in &revoked {
                    revoke_api_token(db, id, Some(c.principal_id()))?;
                }
                let updated: Vec<Value> = issuer_tokens(db, c)?
                    .into_iter()
                    .filter(|t| revoked.contains(&t.id))
                    .map(|t| token_public_view(&t, &now_rfc3339))
                    .collect();
                return Ok(json!({ "tokens": updated }));
            }
            let id = req_str_param(params, "id", "token id is required")?;
            require_issuer_token(&tokens, id)?;
            revoke_api_token(db, id, Some(c.principal_id()))?;
            let after = issuer_tokens(db, c)?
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

fn is_allowed_api_image_path(pathname: &str) -> bool {
    (pathname.starts_with("/api/account/plugins/") && pathname.ends_with("/icon"))
        || pathname.starts_with("/api/account/web-stats/webalizer/")
}

fn apply_security_headers(resp: &mut Response) {
    let headers = resp.headers_mut();
    if !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    if !headers.contains_key(header::CONTENT_SECURITY_POLICY) {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'"),
        );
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
            json!({ "error": xpanel_core::protocol::PANEL_CLOSED }).to_string(),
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

    let mut gate_pass = None;
    if let Some(ep) = state.entry_point()
        && path_str != "/api/health"
        && path_str != "/api/internal/ingress-gate"
        // Visitors of every site ask it, over HTTP too; it takes only what nginx sends.
        && path_str != visitor_check::ROUTE
        // So does the browser of a person who opens WordPress from the panel.
        && path_str != site_sign_in::ROUTE
    {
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
        if !is_cli_peer {
            match crate::ingress_gate::enforce_panel_gate_on_request(
                &state,
                req.headers(),
                req.method(),
                &path_str,
                req.uri().query(),
                is_tls,
                remote,
            )
            .await
            {
                GateAnswer::Refuse(mut gated) => {
                    apply_security_headers(&mut gated);
                    return gated;
                }
                GateAnswer::Admit(pass) => gate_pass = pass,
            }
        }
        if path_str.starts_with("/api/")
            && !is_cli_peer
            && req
                .headers()
                .get("sec-fetch-dest")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|dest| dest.eq_ignore_ascii_case("image"))
            && !is_allowed_api_image_path(&path_str)
        {
            let mut resp =
                ApiError::unchanged(ErrorCode::Forbidden, "Access is not allowed").into_response();
            apply_security_headers(&mut resp);
            return resp;
        }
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
    }

    let mut resp = next.run(req).await;
    if let Some(pass) = gate_pass.and_then(|p| HeaderValue::from_str(&p).ok()) {
        resp.headers_mut().append(header::SET_COOKIE, pass);
    }
    apply_security_headers(&mut resp);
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

fn log_archive_defaults(
    store: &StateStore,
) -> xpanel_core::Result<xpanel_state::AccountLogSettings> {
    let defaults_raw = store
        .server_settings()
        .read_or_default("log-rotation.json", json!({}))?;
    Ok(xpanel_state::AccountLogSettings {
        archive: defaults_raw
            .get("archive")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        remove_previous_month_archive: defaults_raw
            .get("removePreviousMonthArchive")
            .or_else(|| defaults_raw.get("removePrevious"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        retention_days: match defaults_raw.get("retentionDays") {
            Some(Value::Null) => None,
            Some(value) => value
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .or(Some(30)),
            None => Some(30),
        },
    })
}

/// Where the update preferences are saved; the configuration cluster carries the file as is.
fn update_preferences_view(prefs: &UpdatePreferences) -> Value {
    let mut view = json!(prefs);
    view["revision"] = json!(panel_config_revision("update-preferences", &json!(prefs)));
    view
}

/// Seconds between two reads of the job table for `job.changed` events.
const JOB_WATCH_INTERVAL_SECS: u64 = 3;

/// Announces every job row change (any writer: API, agent or lifecycle) as a scoped
/// `job.changed` event. The job table is read only while a live client is connected.
fn spawn_job_watch(state: AppState, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    let Some(db) = state.db.clone() else {
        return;
    };
    tokio::spawn(async move {
        let mut cursor = xpanel_db::validation::now_iso();
        let mut ticker =
            tokio::time::interval(std::time::Duration::from_secs(JOB_WATCH_INTERVAL_SECS));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        return;
                    }
                    continue;
                }
            }
            if state.hub.client_count() == 0 {
                cursor = xpanel_db::validation::now_iso();
                continue;
            }
            let db = db.clone();
            let after = cursor.clone();
            let Ok(Ok(changes)) = tokio::task::spawn_blocking(move || {
                xpanel_db::repos::jobs::list_jobs_changed_after(&db, &after, 200)
            })
            .await
            else {
                continue;
            };
            for change in changes {
                cursor = change.updated_at.clone();
                state.hub.broadcast(ws::job_changed_event(&change));
            }
        }
    });
}

/// Puts an error answer's message in the reader's language. Every error is written in English, its
/// msgid; `backend_ar.json` carries the Arabic, and a message without one stays as written.
async fn localize_problem(req: Request, next: Next) -> Response {
    let locale = routes::reader_locale(req.headers());
    let res = next.run(req).await;
    let problem = res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("application/problem+json"));
    if locale == xpanel_core::Locale::En || !problem {
        return res;
    }
    let (mut parts, body) = res.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_PROBLEM_BYTES).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Ok(mut doc) = serde_json::from_slice::<Value>(&bytes) else {
        return Response::from_parts(parts, axum::body::Body::from(bytes));
    };
    let t = xpanel_core::translator(locale);
    for field in ["message", "detail"] {
        if let Some(text) = doc
            .get(field)
            .and_then(Value::as_str)
            .and_then(|m| t.translation(m))
        {
            doc[field] = json!(text);
        }
    }
    parts.headers.remove(header::CONTENT_LENGTH);
    let body = serde_json::to_vec(&doc).unwrap_or_else(|_| bytes.to_vec());
    Response::from_parts(parts, axum::body::Body::from(body))
}

/// Error answers are a few hundred bytes; anything larger is not one the panel wrote.
const MAX_PROBLEM_BYTES: usize = 1024 * 1024;

/// Developer mode: the time this process spent on a request, for the browser's network panel.
async fn server_timing(
    axum::extract::State(state): axum::extract::State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let started = std::time::Instant::now();
    let mut res = next.run(req).await;
    let timing = format!("app;dur={:.1}", started.elapsed().as_secs_f64() * 1000.0);
    let store = state.store.clone();
    let on = tokio::task::spawn_blocking(move || {
        store
            .get_panel_settings()
            .is_ok_and(|v| v.settings.is_some_and(|s| s.developer_mode))
    })
    .await
    .unwrap_or(false);
    if on && let Ok(value) = HeaderValue::from_str(&timing) {
        res.headers_mut()
            .insert(HeaderName::from_static("server-timing"), value);
    }
    res
}

pub fn build_router(state: AppState) -> Router {
    // An empty answer is the panel gate's own, so a path nobody serves says what is wrong.
    let inner = routes::router()
        .fallback(async || ApiError::unchanged(ErrorCode::NotFound, "not found"))
        .with_state(state.clone());
    Router::new()
        .fallback_service(inner)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            token_calls::once,
        ))
        .layer(middleware::from_fn(localize_problem))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            inject_meta_and_security_headers,
        ))
        .layer(middleware::from_fn_with_state(state, server_timing))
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
    let managed = startup::requires_admission(&admission, is_systemd_api_unit);
    let participant_handle = if is_systemd_api_unit {
        Some(
            admission
                .start_participant("api", None)
                .map_err(|e| XpanelError::new(ErrorCode::PreconditionFailed, e.to_string()))?,
        )
    } else {
        None
    };

    // An upgrade starts both participants before publishing the journal and
    // lifting the writer barrier. Keep serving only maintenance responses until
    // this process can hold admission throughout the normal startup writes.
    let mut startup_guard = if managed {
        startup::admit(&admission).await
    } else {
        None
    };
    // Keep the signal receiver across the switch from maintenance to the API.
    #[cfg(unix)]
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| XpanelError::new(ErrorCode::ServiceUnavailable, e.to_string()))?;
    let shutdown = async {
        #[cfg(unix)]
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
    };
    tokio::pin!(shutdown);
    if managed && startup_guard.is_none() {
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

        startup_guard = tokio::select! {
            biased;
            _ = &mut shutdown => None,
            guard = startup::wait_for_admission(&admission) => Some(guard),
        };

        let _ = shutdown_tx.send(true);
        end_within(std::time::Duration::from_secs(2), handles).await;
        if startup_guard.is_none() {
            if let Some(participant) = participant_handle {
                let _ = participant.close();
            }
            return Ok(());
        }
        tracing::info!("lifecycle admitted API startup after maintenance");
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
    if root_password::take_request(&db, &root_password::request_path(&config.db_path)).await? {
        tracing::info!(
            "root password set from the host request; a new one is asked at the next sign-in"
        );
    }
    let _ = db.with_conn(|conn| {
        let _ = conn.execute_batch("PRAGMA shrink_memory;");
        Ok(())
    });
    // The agent, which starts first, moves the desired state into the account tree.
    xpanel_state::layout_move::wait_for_layout(
        &config.state_root,
        std::time::Duration::from_secs(120),
    )?;
    let store = Arc::new(StateStore::new(StateStoreConfig {
        root: config.state_root.clone(),
        state_gid: None,
    }));
    let old_secret = key_change::old_secret_path(&config.server_secret_file);
    if config.server_secret.is_none() && old_secret.exists() {
        let old = load_secret_from_opt_or_file(None, &old_secret, "old server secret")?;
        key_change::take_over(&db, &store, &old, &server_secret)?;
    }
    // Uploaded catalogs translate this process's server messages from the start.
    if let Err(err) = panel_languages::install_catalogs(&store) {
        tracing::warn!(error = %err, "saved language catalogs were not installed");
    }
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
    drop(startup_guard);

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    agent
        .clone()
        .spawn_event_subscriber(base_state.hub.clone(), shutdown_rx.clone());
    spawn_job_watch(base_state.clone(), shutdown_rx.clone());
    tokio::spawn(transfer_runs::resume_interrupted(base_state.clone()));
    // Before the listeners open, so a job of this process is never taken for a stopped one.
    cpanel_imports::settle_jobs(&base_state);
    cpanel_imports::release_archives(&base_state.store).await;
    // Before the listeners open, so a creation of this process is never taken for a stopped one.
    account_provision::settle_interrupted(base_state.clone()).await;
    ops_assistant::spawn(base_state.clone(), shutdown_rx.clone()).await;
    server_nodes::spawn_pin_watch(base_state.clone(), shutdown_rx.clone());
    standby::spawn(base_state.clone(), shutdown_rx.clone());
    shared_bans::spawn(base_state.clone(), shutdown_rx.clone());
    firewall_workspace::resume_pending(&base_state);
    assistant::schedule(&base_state, shutdown_rx.clone());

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

    shutdown.await;
    let _ = shutdown_tx.send(true);
    // An open page keeps a connection for as long as it is watched, and the next process waits
    // for the ports.
    end_within(std::time::Duration::from_secs(5), handles).await;
    if let Some(participant) = participant_handle {
        let _ = participant.close();
    }
    Ok(())
}

/// Waits this long in all for the tasks to end by themselves, then ends the rest.
async fn end_within(limit: std::time::Duration, tasks: Vec<tokio::task::JoinHandle<()>>) {
    let deadline = tokio::time::Instant::now() + limit;
    for mut task in tasks {
        if tokio::time::timeout_at(deadline, &mut task).await.is_err() {
            task.abort();
            let _ = task.await;
        }
    }
}

#[cfg(test)]
mod end_within_tests {
    use std::time::{Duration, Instant};

    #[tokio::test]
    async fn a_connection_that_stays_open_does_not_hold_the_stop() {
        let (done, ended) = std::sync::mpsc::channel();
        let brief = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            done.send(()).unwrap();
        });
        let open = tokio::spawn(std::future::pending());
        let start = Instant::now();
        super::end_within(Duration::from_millis(200), vec![open, brief]).await;
        assert!(start.elapsed() < Duration::from_secs(2));
        ended.try_recv().expect("the brief task ended by itself");
    }
}

#[cfg(test)]
mod waf_site_tests {
    use super::*;

    fn after(policy: &SecWafSites, change: Value) -> xpanel_core::Result<SecWafSites> {
        let change: WafSiteChange = serde_json::from_value(change).unwrap();
        let owner = change.site.as_ref().map(|_| "a".to_owned());
        waf_sites_after(policy.clone(), change, owner)
    }

    #[test]
    fn a_site_follows_every_site_until_it_has_a_choice_of_its_own() {
        let none = SecWafSites::default();
        let every = after(&none, json!({ "level": "adaptive" })).unwrap();
        assert_eq!(every.level("shop.example", "a"), Some(WafLevel::Adaptive));
        let own = after(&every, json!({ "site": "shop.example", "level": "strict" })).unwrap();
        assert_eq!(own.level("shop.example", "a"), Some(WafLevel::Strict));
        // The name went to another account, which chose nothing.
        assert_eq!(own.level("shop.example", "b"), Some(WafLevel::Adaptive));
        let back = after(&own, json!({ "site": "shop.example", "level": "server" })).unwrap();
        assert_eq!(back, every);
        let cookies = after(&none, json!({ "cookies": "on" })).unwrap();
        assert!(cookies.cookies && !cookies.adaptive);
        let own = after(
            &cookies,
            json!({ "site": "shop.example", "cookies": "off" }),
        )
        .unwrap();
        assert_eq!(
            own.of("shop.example", "a").and_then(|e| e.cookies),
            Some(false)
        );
        let back = after(&own, json!({ "site": "shop.example", "cookies": "server" })).unwrap();
        assert!(back.sites.is_empty());
        let blocked = after(&none, json!({ "aiCrawlers": "block" })).unwrap();
        assert!(blocked.blocks_ai_crawlers("shop.example", "a"));
        let open = json!({ "site": "shop.example", "aiCrawlers": "allow" });
        let own = after(&blocked, open).unwrap();
        assert!(!own.blocks_ai_crawlers("shop.example", "a"));
        // The choice of an account that had the name before does not count.
        assert!(own.blocks_ai_crawlers("shop.example", "b"));
    }

    #[test]
    fn an_exception_names_its_pages_and_its_field_and_goes_away_alone() {
        let none = SecWafSites::default();
        let site = |extra: Value| {
            let mut change = json!({ "site": "shop.example", "rule": 942100 });
            let extra = extra.as_object().unwrap().clone();
            change.as_object_mut().unwrap().extend(extra);
            change
        };
        let two = site(json!({ "path": ["/cart", "/checkout"], "field": "ARGS:note" }));
        let first = after(&none, two.clone()).unwrap();
        let twice = after(&first, two).unwrap();
        let of = |policy: &SecWafSites| {
            let entry = policy.of("shop.example", "a").unwrap();
            let exceptions = entry.exceptions.iter();
            exceptions
                .map(|e| (e.path.clone().unwrap_or_default(), e.field.clone()))
                .collect::<Vec<_>>()
        };
        let note = Some("ARGS:note".to_owned());
        assert_eq!(
            of(&twice),
            [
                ("/cart".to_owned(), note.clone()),
                ("/checkout".to_owned(), note.clone())
            ]
        );
        let one = site(json!({ "path": "/cart", "field": "ARGS:note", "remove": true }));
        assert_eq!(
            of(&after(&twice, one).unwrap()),
            [("/checkout".to_owned(), note)]
        );
        // The same rule for the whole page is another exception, which was never there.
        let whole = site(json!({ "path": "/cart", "remove": true }));
        assert_eq!(of(&after(&twice, whole).unwrap()).len(), 2);
    }

    #[test]
    fn one_request_is_one_change() {
        let none = SecWafSites::default();
        for refused in [
            json!({}),
            json!({ "site": "shop.example" }),
            json!({ "level": "strict" }),
            json!({ "rule": 942100 }),
            json!({ "level": "adaptive", "cookies": "on" }),
            json!({ "cookies": "on", "aiCrawlers": "block" }),
            json!({ "aiCrawlers": "server" }),
            json!({ "site": "shop.example", "aiCrawlers": "on" }),
            json!({ "site": "shop.example", "level": "strict", "cookies": "on" }),
            json!({ "site": "shop.example", "level": "highest" }),
            json!({ "site": "shop.example", "cookies": "yes" }),
        ] {
            assert!(after(&none, refused.clone()).is_err(), "{refused}");
        }
    }
}

#[cfg(test)]
mod untaken_databases_tests {
    use super::*;

    #[test]
    fn only_the_change_of_a_database_fails_when_mariadb_did_not_take_it() {
        let waits = json!({ "status": "applied", "databasesWaiting": "down" });
        for op in [
            "databases.create",
            "databases.remote_hosts.put",
            "database_users.password",
            "accounts.trash",
            // The job that starts next writes into the database.
            "applications.add",
            "databases.site_copy",
        ] {
            assert!(mutation_applies_to_host(op), "{op}");
            assert_eq!(untaken_databases(op, &waits), Some("down"), "{op}");
            assert_eq!(untaken_databases(op, &json!({ "status": "applied" })), None);
        }
        for op in [
            "domains.create",
            "accounts.suspend",
            "accounts.create",
            "applications.settle",
        ] {
            assert!(mutation_applies_to_host(op), "{op}");
            assert_eq!(untaken_databases(op, &waits), None, "{op}");
        }
    }
}

#[cfg(test)]
mod localize_problem_tests {
    use super::*;
    use tower::ServiceExt as _;

    async fn answer(message: &'static str, language: &str) -> Value {
        let app = Router::new()
            .route(
                "/x",
                axum::routing::get(move || async move {
                    ApiError::unchanged(ErrorCode::NotFound, message).into_response()
                }),
            )
            .layer(middleware::from_fn(localize_problem));
        let req = Request::builder()
            .uri("/x")
            .header(header::ACCEPT_LANGUAGE, language)
            .body(axum::body::Body::empty())
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn an_error_is_answered_in_the_reader_language() {
        let ar = answer("Account not found", "ar").await;
        let arabic = xpanel_core::translator(xpanel_core::Locale::Ar)
            .translation("Account not found")
            .expect("the message has Arabic");
        assert_eq!(ar["message"], json!(arabic));
        assert_eq!(ar["detail"], json!(arabic));
        assert_eq!(
            ar["code"],
            json!("NOT_FOUND"),
            "the code a client reads stays"
        );
        assert_eq!(
            answer("Account not found", "en").await["message"],
            json!("Account not found")
        );
        // Text with no translation, such as a name a user typed, stays exactly as written.
        assert_eq!(
            answer("zz unknown words", "ar").await["message"],
            json!("zz unknown words")
        );
    }
}

#[cfg(test)]
mod host_warning_tests {
    use super::*;

    #[test]
    fn a_change_names_only_the_failures_of_its_own_accounts() {
        let applied = json!({ "status": "applied", "accountUnitFailures": [
            { "username": "alice", "unit": "xpanel-app-alice-shop.service", "message": "exit code 1", "file": false },
            { "username": "bob", "unit": "/home/bob/tmp", "message": "not a folder", "file": false },
        ]});
        let of = |names: &[&str]| {
            let names = names.iter().map(|n| (*n).to_owned()).collect();
            host_warnings_for("domains.create", &applied, &names)
        };
        assert_eq!(
            json!(of(&["alice"])),
            json!([{ "code": "account_part_failed", "unit": "xpanel-app-alice-shop.service", "message": "exit code 1" }])
        );
        assert!(of(&["carol"]).is_empty());
        assert!(
            host_warnings_for(
                "domains.create",
                &json!({ "status": "applied" }),
                &BTreeSet::new()
            )
            .is_empty()
        );
    }

    #[test]
    fn a_change_of_a_limit_says_when_it_is_not_in_force() {
        let applied = json!({ "status": "applied", "diskLimitGaps": [
            { "username": "alice", "reason": "quota_off" },
            { "username": "bob", "reason": "quota_off" },
            { "username": "carol", "reason": "quota_not_set", "message": "No such process" },
            { "username": "dave", "reason": "quota_off" },
        ]});
        let names = ["alice", "bob", "carol"].map(str::to_owned).into();
        assert_eq!(
            json!(host_warnings_for("plans.update", &applied, &names)),
            json!([
                { "code": "disk_limit_not_in_force", "reason": "quota_not_set", "message": "No such process", "usernames": ["carol"] },
                { "code": "disk_limit_not_in_force", "reason": "quota_off", "message": null, "usernames": ["alice", "bob"] },
            ])
        );
        assert!(host_warnings_for("domains.create", &applied, &names).is_empty());
    }
}

#[cfg(test)]
mod job_view_tests {
    use super::*;
    use xpanel_db::repos::jobs::{JobRecord, JobStatus, SUMMARY_MESSAGE_KEY};

    fn job(detail: BTreeMap<String, Value>) -> JobRecord {
        JobRecord {
            reference_code: None,
            id: "00000000-0000-4000-8000-000000000001".to_owned(),
            kind: "mariadb.upgrade".to_owned(),
            account_id: None,
            actor: "root".to_owned(),
            status: JobStatus::Queued,
            progress: 0,
            summary: "Upgrade MariaDB from 10.11 to 11.4".to_owned(),
            detail,
            error: None,
            log_path: None,
            created_at: "2026-12-18T00:00:00Z".to_owned(),
            started_at: None,
            finished_at: None,
            updated_at: "2026-12-18T00:00:00Z".to_owned(),
        }
    }

    #[test]
    fn a_job_summary_is_served_in_the_reader_language() {
        let message = xpanel_core::StoredMessage::new(
            "Upgrade MariaDB from {from} to {to}",
            json!({ "from": "10.11", "to": "11.4" }),
        );
        let record = job(BTreeMap::from([(
            SUMMARY_MESSAGE_KEY.to_owned(),
            json!(message),
        )]));
        let ar = job_view(&record, Locale::Ar);
        assert_eq!(ar["summary"], "ترقية MariaDB من 10.11 إلى 11.4");
        assert_eq!(ar["summaryValues"], json!(["10.11", "11.4"]));
        let en = job_view(&record, reader_locale_param(&json!({})));
        assert_eq!(en["summary"], "Upgrade MariaDB from 10.11 to 11.4");
        assert_eq!(
            job_view(&record, reader_locale_param(&json!({ "locale": "ar" })))["summary"],
            ar["summary"]
        );
    }

    #[test]
    fn a_job_without_a_message_keeps_its_stored_summary() {
        let view = job_view(&job(BTreeMap::new()), Locale::Ar);
        assert_eq!(view["summary"], "Upgrade MariaDB from 10.11 to 11.4");
        assert_eq!(view["summaryValues"], json!([]));
        for (summary, arabic) in [
            ("Run AutoSSL for every domain", "تشغيل AutoSSL لكل النطاقات"),
            ("Back up account alice", "نسخ الحساب alice احتياطيًا"),
        ] {
            let mut record = job(BTreeMap::new());
            record.summary = summary.to_owned();
            assert_eq!(job_view(&record, Locale::Ar)["summary"], arabic);
            assert_eq!(job_view(&record, Locale::En)["summary"], summary);
        }
    }

    #[test]
    fn a_job_error_is_served_in_the_reader_language_where_the_catalog_has_it() {
        let mut record = job(BTreeMap::new());
        record.error = Some("only a running transfer can be stopped".to_owned());
        assert_eq!(
            job_view(&record, Locale::Ar)["error"],
            "لا يمكن إيقاف إلا عملية نقل قيد التشغيل"
        );
        assert_eq!(
            job_view(&record, Locale::En)["error"],
            "only a running transfer can be stopped"
        );
        let said = "files of the backup that did not come back: 2; the first is www/a";
        let result = json!({ "message": said, "missing": 2 });
        let record = job(BTreeMap::from([("result".to_owned(), result)]));
        assert_eq!(job_view(&record, Locale::En)["result"]["message"], said);
        let arabic = job_view(&record, Locale::Ar)["result"].clone();
        assert_ne!(arabic["message"], said);
        assert_eq!(arabic["missing"], 2);
    }

    #[test]
    fn a_job_failure_is_served_in_the_reader_language_too() {
        let reason = "only a running transfer can be stopped";
        let mut record = job(BTreeMap::from([(
            "failure".to_owned(),
            json!({ "status": 409, "code": "CONFLICT", "message": reason, "detail": { "reason": "x" } }),
        )]));
        record.error = Some(reason.to_owned());
        let ar = job_view(&record, Locale::Ar);
        assert_eq!(ar["failure"]["message"], ar["error"]);
        assert_ne!(ar["failure"]["message"], reason);
        assert_eq!(ar["failure"]["detail"]["reason"], "x");
        assert_eq!(job_view(&record, Locale::En)["failure"]["message"], reason);
        for ended in [
            "2 of 40 archives failed",
            "The agent stopped while this job ran; check the result before you run it again",
            "interrupted by restart",
            "step upgrade failed: exit code 100: E: no space left",
            "cancelled before step upgrade",
            "verification failed: the unit is not running",
        ] {
            record.error = Some(ended.to_owned());
            assert_ne!(job_view(&record, Locale::Ar)["error"], ended);
        }
    }

    #[test]
    fn a_step_title_is_served_in_the_reader_language() {
        let message = xpanel_core::StoredMessage::new(
            "Install the PHP {version} packages",
            json!({ "version": "8.4" }),
        );
        let record = job(BTreeMap::from([(
            "steps".to_owned(),
            json!([
                { "id": "install-packages", "title": "Install the PHP 8.4 packages", "titleMessage": message },
                { "id": "old", "title": "A title kept from before" },
            ]),
        )]));
        let ar = job_view(&record, Locale::Ar);
        assert_eq!(ar["steps"][0]["title"], "تثبيت حزم PHP 8.4");
        assert_eq!(ar["steps"][1]["title"], "A title kept from before");
        assert_eq!(
            job_view(&record, Locale::En)["steps"][0]["title"],
            "Install the PHP 8.4 packages"
        );
    }
}
