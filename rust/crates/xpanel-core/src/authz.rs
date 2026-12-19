//! RBAC, Reseller ACLs, Team Role authorization, MFA/session policy, and
//! entry-point listener confinement (`xpanel`, `xwhm`, `xmail`).

use crate::catalog::Catalog;
use crate::validation::is_uuid;
use crate::{
    Account, EntryPoint, ErrorCode, Limit, Plan, Principal, Result, TeamPrincipal, TeamRole,
    XpanelError,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

pub const SESSION_IDLE_TIMEOUT_MS: u64 = 30 * 60_000;
pub const SESSION_ABSOLUTE_TIMEOUT_MS: u64 = 24 * 60 * 60_000;
pub const ACCOUNT_SELF_PASSWORD_MIN_LENGTH: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResellerAcl {
    CreateAccount,
    EditAccount,
    SuspendAccount,
    TerminateAccount,
    ChangePlan,
    ManagePlans,
    ManageFeatureLists,
    ManageDns,
    ManageSsl,
    ChangePassword,
    ListAccounts,
    AllowUnlimitedPlans,
    AllowOversell,
    Transfer,
}

impl ResellerAcl {
    pub const ALL: [Self; 14] = [
        Self::CreateAccount,
        Self::EditAccount,
        Self::SuspendAccount,
        Self::TerminateAccount,
        Self::ChangePlan,
        Self::ManagePlans,
        Self::ManageFeatureLists,
        Self::ManageDns,
        Self::ManageSsl,
        Self::ChangePassword,
        Self::ListAccounts,
        Self::AllowUnlimitedPlans,
        Self::AllowOversell,
        Self::Transfer,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CreateAccount => "create-account",
            Self::EditAccount => "edit-account",
            Self::SuspendAccount => "suspend-account",
            Self::TerminateAccount => "terminate-account",
            Self::ChangePlan => "change-plan",
            Self::ManagePlans => "manage-plans",
            Self::ManageFeatureLists => "manage-feature-lists",
            Self::ManageDns => "manage-dns",
            Self::ManageSsl => "manage-ssl",
            Self::ChangePassword => "change-password",
            Self::ListAccounts => "list-accounts",
            Self::AllowUnlimitedPlans => "allow-unlimited-plans",
            Self::AllowOversell => "allow-oversell",
            Self::Transfer => "transfer",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|a| a.as_str() == s)
    }
}

pub fn assert_reseller_acl(acl: &[&str]) -> Result<Vec<ResellerAcl>> {
    let mut set = BTreeSet::new();
    for &item in acl {
        let parsed = ResellerAcl::parse(item)
            .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "unknown reseller privilege"))?;
        set.insert(parsed);
    }
    let mut out: Vec<ResellerAcl> = set.into_iter().collect();
    out.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResellerOversell {
    pub disk: bool,
    pub bandwidth: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResellerPackageLimit {
    pub plan_id: String,
    pub max_accounts: Limit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reseller {
    pub id: String,
    pub username: String,
    pub acl: Vec<ResellerAcl>,
    pub max_accounts: Limit,
    pub total_disk_mb: Limit,
    pub total_bandwidth_mb: Limit,
    pub oversell: ResellerOversell,
    pub nameservers: Vec<String>,
    pub delegated_ips: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_limits: Option<Vec<ResellerPackageLimit>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact_email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspended: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sign_in_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResellerAclList {
    pub name: String,
    pub acl: Vec<ResellerAcl>,
}

pub fn validate_reseller_acl_list(name: &str, acl: &[&str]) -> Result<ResellerAclList> {
    static NAME_RE: OnceLock<Regex> = OnceLock::new();
    let re = NAME_RE.get_or_init(|| {
        Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$").expect("valid acl name re")
    });
    if !re.is_match(name) {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "ACL list name must be 1-64 letters, digits, \"_\" or \"-\"",
        ));
    }
    Ok(ResellerAclList {
        name: name.to_string(),
        acl: assert_reseller_acl(acl)?,
    })
}

pub fn validate_reseller_package_limits(
    entries: &[(String, Limit)],
) -> Result<Vec<ResellerPackageLimit>> {
    if entries.len() > 4096 {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "packageLimits must be a list of at most 4096 packages",
        ));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(entries.len());
    for (plan_id, max_accounts) in entries {
        if !is_uuid(plan_id) {
            return Err(XpanelError::new(
                ErrorCode::Validation,
                "each package limit names one distinct plan id",
            ));
        }
        let lower = plan_id.to_ascii_lowercase();
        if !seen.insert(lower.clone()) {
            return Err(XpanelError::new(
                ErrorCode::Validation,
                "each package limit names one distinct plan id",
            ));
        }
        out.push(ResellerPackageLimit {
            plan_id: lower,
            max_accounts: *max_accounts,
        });
    }
    out.sort_by(|a, b| a.plan_id.cmp(&b.plan_id));
    Ok(out)
}

// ---- Account visibility & Reseller ACL enforcement ------------------------------------------

pub fn can_see_account(principal: &Principal, account: &Account) -> bool {
    match principal {
        Principal::Root { .. } => true,
        Principal::Reseller { id, .. } => account.owner_id.as_deref() == Some(id.as_str()),
        Principal::User { account_id, .. } => account.id == *account_id,
    }
}

pub fn assert_can_see_account(principal: &Principal, account: &Account) -> Result<()> {
    if can_see_account(principal, account) {
        Ok(())
    } else {
        let mut detail = BTreeMap::new();
        detail.insert(
            "accountId".to_string(),
            serde_json::Value::String(account.id.clone()),
        );
        Err(XpanelError::with_detail(
            ErrorCode::NotFound,
            "account not found",
            detail,
        ))
    }
}

pub fn assert_acl(
    principal: &Principal,
    reseller: Option<&Reseller>,
    acl: ResellerAcl,
) -> Result<()> {
    let mut detail = BTreeMap::new();
    detail.insert(
        "acl".to_string(),
        serde_json::Value::String(acl.as_str().to_string()),
    );
    match principal {
        Principal::Root { .. } => Ok(()),
        Principal::Reseller { id, .. } => {
            let Some(res) = reseller else {
                return Err(XpanelError::with_detail(
                    ErrorCode::Forbidden,
                    "reseller record does not match the acting principal",
                    detail,
                ));
            };
            if res.id != *id {
                return Err(XpanelError::with_detail(
                    ErrorCode::Forbidden,
                    "reseller record does not match the acting principal",
                    detail,
                ));
            }
            if !res.acl.contains(&acl) {
                return Err(XpanelError::with_detail(
                    ErrorCode::Forbidden,
                    format!("reseller lacks the \"{}\" privilege", acl.as_str()),
                    detail,
                ));
            }
            Ok(())
        }
        Principal::User { .. } => Err(XpanelError::with_detail(
            ErrorCode::Forbidden,
            format!("privilege \"{}\" requires a reseller or root", acl.as_str()),
            detail,
        )),
    }
}

pub fn has_acl(principal: &Principal, reseller: Option<&Reseller>, acl: ResellerAcl) -> bool {
    assert_acl(principal, reseller, acl).is_ok()
}

pub fn assert_reseller_capacity(
    reseller: &Reseller,
    owned_plans: &[(&Plan, Option<&str>)],
    new_plan: &Plan,
    new_plan_id: Option<&str>,
    is_new_account: bool,
) -> Result<()> {
    if is_new_account && !reseller.max_accounts.fits(owned_plans.len() as u64, 1) {
        return Err(XpanelError::new(
            ErrorCode::LimitExceeded,
            format!(
                "reseller accounts limit reached ({}/{})",
                owned_plans.len(),
                match reseller.max_accounts {
                    Limit::Unlimited => "unlimited".to_string(),
                    Limit::Bounded(n) => n.to_string(),
                }
            ),
        ));
    }

    if let Some(plan_id) = new_plan_id
        && let Some(limits) = &reseller.package_limits
    {
        let limit = limits
            .iter()
            .find(|entry| entry.plan_id == plan_id)
            .ok_or_else(|| {
                let mut detail = BTreeMap::new();
                detail.insert(
                    "reason".to_string(),
                    serde_json::Value::String("reseller_package_not_allowed".to_string()),
                );
                detail.insert(
                    "resellerId".to_string(),
                    serde_json::Value::String(reseller.id.clone()),
                );
                detail.insert(
                    "planId".to_string(),
                    serde_json::Value::String(plan_id.to_string()),
                );
                XpanelError::with_detail(
                    ErrorCode::Forbidden,
                    "the reseller may not assign this package",
                    detail,
                )
            })?;
        let used_pkg = owned_plans
            .iter()
            .filter(|(_, acct_plan_id)| *acct_plan_id == Some(plan_id))
            .count() as u64;
        if !limit.max_accounts.fits(used_pkg, 1) {
            return Err(XpanelError::new(
                ErrorCode::LimitExceeded,
                format!("reseller package accounts limit reached ({used_pkg})"),
            ));
        }
    }

    let mut all_plans: Vec<&Plan> = owned_plans.iter().map(|(p, _)| *p).collect();
    all_plans.push(new_plan);

    if !reseller.oversell.disk {
        assert_total_fits(
            "disk",
            reseller.total_disk_mb,
            all_plans.iter().map(|p| p.resources.disk_mb),
            &reseller.id,
        )?;
    }
    if !reseller.oversell.bandwidth {
        assert_total_fits(
            "bandwidth",
            reseller.total_bandwidth_mb,
            all_plans.iter().map(|p| p.resources.bandwidth_mb_month),
            &reseller.id,
        )?;
    }
    Ok(())
}

fn assert_total_fits(
    what: &str,
    total: Limit,
    values: impl Iterator<Item = Limit>,
    reseller_id: &str,
) -> Result<()> {
    let Limit::Bounded(cap) = total else {
        return Ok(());
    };
    let mut sum = 0u64;
    for v in values {
        match v {
            Limit::Unlimited => {
                let mut detail = BTreeMap::new();
                detail.insert(
                    "what".to_string(),
                    serde_json::Value::String(what.to_string()),
                );
                detail.insert("total".to_string(), serde_json::Value::Number(cap.into()));
                detail.insert(
                    "resellerId".to_string(),
                    serde_json::Value::String(reseller_id.to_string()),
                );
                return Err(XpanelError::with_detail(
                    ErrorCode::OversellBlocked,
                    format!(
                        "an unlimited {what} plan cannot fit a finite reseller {what} total while overselling is off"
                    ),
                    detail,
                ));
            }
            Limit::Bounded(n) => {
                sum = sum.saturating_add(n);
            }
        }
    }
    if sum > cap {
        let mut detail = BTreeMap::new();
        detail.insert(
            "what".to_string(),
            serde_json::Value::String(what.to_string()),
        );
        detail.insert("total".to_string(), serde_json::Value::Number(cap.into()));
        detail.insert(
            "assigned".to_string(),
            serde_json::Value::Number(sum.into()),
        );
        detail.insert(
            "resellerId".to_string(),
            serde_json::Value::String(reseller_id.to_string()),
        );
        return Err(XpanelError::with_detail(
            ErrorCode::OversellBlocked,
            format!("assigned {what} ({sum} MB) would exceed the reseller total ({cap} MB)"),
            detail,
        ));
    }
    Ok(())
}

// ---- Entry-point listener isolation (`apps/api/src/entry-points.ts`) ------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryPointMeta {
    pub port: u16,
    pub home: &'static str,
    pub allows_root: bool,
    pub allows_reseller: bool,
    pub allows_user: bool,
}

impl EntryPoint {
    pub const fn meta(self) -> EntryPointMeta {
        match self {
            Self::Xpanel => EntryPointMeta {
                port: 2083,
                home: "/panel",
                allows_root: false,
                allows_reseller: false,
                allows_user: true,
            },
            Self::Xwhm => EntryPointMeta {
                port: 2087,
                home: "/whm",
                allows_root: true,
                allows_reseller: true,
                allows_user: false,
            },
            Self::Xmail => EntryPointMeta {
                port: 2096,
                home: "/mail",
                allows_root: false,
                allows_reseller: false,
                allows_user: true,
            },
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Xpanel => "xpanel",
            Self::Xwhm => "xwhm",
            Self::Xmail => "xmail",
        }
    }
}

pub const fn entry_point_allows_role(entry_point: EntryPoint, principal: &Principal) -> bool {
    let meta = entry_point.meta();
    match principal {
        Principal::Root { .. } => meta.allows_root,
        Principal::Reseller { .. } => meta.allows_reseller,
        Principal::User { .. } => meta.allows_user,
    }
}

pub fn is_mailbox_principal_username(username: &str) -> bool {
    static MBX_RE: OnceLock<Regex> = OnceLock::new();
    let re = MBX_RE.get_or_init(|| Regex::new(r"(?i)^mbx[0-9a-f]{28}$").expect("valid mbx re"));
    username.contains('@') || re.is_match(username)
}

pub fn entry_point_admits_principal(entry_point: EntryPoint, principal: &Principal) -> bool {
    if !entry_point_allows_role(entry_point, principal) {
        return false;
    }
    match principal {
        Principal::User { username, .. } => {
            (entry_point == EntryPoint::Xmail) == is_mailbox_principal_username(username)
        }
        _ => true,
    }
}

pub fn session_cookie_name(entry_point: EntryPoint, secure: bool) -> String {
    if secure {
        format!("__Host-{}_session", entry_point.as_str())
    } else {
        format!("{}_session", entry_point.as_str())
    }
}

pub fn session_token_hash_input(raw_token: &str, entry_point: Option<EntryPoint>) -> String {
    match entry_point {
        Some(ep) => format!("xpanel-session:v1:{}\0{raw_token}", ep.as_str()),
        None => raw_token.to_string(),
    }
}

const AUTH_ROUTES: &[&str] = &[
    "login",
    "logout",
    "me",
    "context",
    "change-password",
    "2fa/setup",
    "2fa/enable",
    "2fa/disable",
    "team/password",
];

/// Listener confinement parity with `apps/api/src/entry-points.ts::entryPointAllowsApiRoute`.
pub fn entry_point_allows_api_route(entry_point: EntryPoint, pathname: &str, method: &str) -> bool {
    if method == "GET" && pathname == "/api/health" {
        return true;
    }
    if pathname == "/api/dav/authorize" {
        return entry_point == EntryPoint::Xpanel && method == "GET";
    }
    if pathname == "/api/auth/ui-preferences" || pathname == "/api/auth/personal-preferences" {
        return method == "GET" || method == "PUT";
    }
    if pathname == "/api/auth/sessions" {
        return entry_point == EntryPoint::Xpanel && method == "GET";
    }
    if pathname == "/api/auth/sessions/revoke-others" {
        return entry_point == EntryPoint::Xpanel && method == "POST";
    }
    static AUTH_SESSIONS_ID: OnceLock<Regex> = OnceLock::new();
    let auth_sessions_id = AUTH_SESSIONS_ID.get_or_init(|| {
        Regex::new(
            r"(?i)^/api/auth/sessions/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        )
        .expect("valid regex")
    });
    if auth_sessions_id.is_match(pathname) {
        return entry_point == EntryPoint::Xpanel && method == "DELETE";
    }
    if pathname == "/api/auth/api-tokens" {
        return entry_point != EntryPoint::Xmail && (method == "GET" || method == "POST");
    }
    if pathname == "/api/auth/api-tokens/revoke" {
        return entry_point != EntryPoint::Xmail && method == "POST";
    }
    static AUTH_TOKENS_ID: OnceLock<Regex> = OnceLock::new();
    let auth_tokens_id = AUTH_TOKENS_ID.get_or_init(|| {
        Regex::new(
            r"^/api/auth/api-tokens/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        )
        .expect("valid regex")
    });
    if auth_tokens_id.is_match(pathname) {
        return entry_point != EntryPoint::Xmail && method == "PATCH";
    }
    static AUTH_TOKENS_REVOKE: OnceLock<Regex> = OnceLock::new();
    let auth_tokens_revoke = AUTH_TOKENS_REVOKE.get_or_init(|| {
        Regex::new(
            r"^/api/auth/api-tokens/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/revoke$",
        )
        .expect("valid regex")
    });
    if auth_tokens_revoke.is_match(pathname) {
        return entry_point != EntryPoint::Xmail && method == "POST";
    }
    static AUTH_PANEL_EXT: OnceLock<Regex> = OnceLock::new();
    let auth_panel_ext = AUTH_PANEL_EXT.get_or_init(|| {
        Regex::new(
            r"^/api/auth/(?:security-questions(?:/addresses)?|oidc/(?:start|callback|pending)|external-identities(?:/start|/[0-9a-f-]{36})?)$",
        )
        .expect("valid regex")
    });
    if auth_panel_ext.is_match(pathname) {
        return entry_point != EntryPoint::Xmail;
    }
    if let Some(rest) = pathname.strip_prefix("/api/auth/") {
        return AUTH_ROUTES.contains(&rest);
    }

    if pathname == "/api/handoff/xpanel" {
        return entry_point == EntryPoint::Xwhm && method == "POST";
    }
    if pathname == "/api/handoff/xmail" {
        return entry_point == EntryPoint::Xpanel && method == "POST";
    }
    if pathname == "/api/integrations/whmcs" || pathname == "/api/integrations/whmcs/provision" {
        return entry_point == EntryPoint::Xwhm && method == "POST";
    }
    if pathname.starts_with("/api/cluster/dns/") {
        return entry_point == EntryPoint::Xwhm;
    }
    if pathname == "/api/access" {
        return entry_point != EntryPoint::Xmail && method == "GET";
    }
    if pathname == "/api/mcp" {
        return entry_point != EntryPoint::Xmail;
    }

    if entry_point == EntryPoint::Xmail {
        if method == "GET" && pathname == "/api/ws" {
            return true;
        }
        static WEBMAIL_RE: OnceLock<Regex> = OnceLock::new();
        let re = WEBMAIL_RE.get_or_init(|| Regex::new(r"^/api/webmail(?:/|$)").expect("valid re"));
        return re.is_match(pathname);
    }

    if pathname == "/api/catalog" || pathname == "/api/events/recent" {
        return method == "GET";
    }
    if pathname == "/api/metrics" {
        return entry_point == EntryPoint::Xwhm && method == "GET";
    }
    if pathname == "/api/admin/preferences" || pathname == "/api/admin/favorites" {
        return entry_point == EntryPoint::Xwhm && (method == "GET" || method == "PUT");
    }
    if pathname == "/api/admin/notifications" {
        return entry_point == EntryPoint::Xwhm && method == "GET";
    }
    if pathname == "/api/admin/notifications/read" {
        return entry_point == EntryPoint::Xwhm && method == "POST";
    }
    if pathname == "/api/domains/bulk-actions" {
        return entry_point == EntryPoint::Xwhm && method == "POST";
    }
    static DOMAIN_SITE_SETTINGS_RE: OnceLock<Regex> = OnceLock::new();
    let domain_site_settings_re = DOMAIN_SITE_SETTINGS_RE
        .get_or_init(|| Regex::new(r"^/api/domains/[^/]+/site-settings$").expect("valid re"));
    if domain_site_settings_re.is_match(pathname) {
        return entry_point == EntryPoint::Xpanel && (method == "GET" || method == "PUT");
    }

    if entry_point == EntryPoint::Xwhm {
        static CERT_WS_RE: OnceLock<Regex> = OnceLock::new();
        static SEC_WS_RE: OnceLock<Regex> = OnceLock::new();
        static ADMIN_FAMILIES_RE: OnceLock<Regex> = OnceLock::new();
        let cert_ws = CERT_WS_RE
            .get_or_init(|| Regex::new(r"^/api/certificate-workspace(?:/|$)").expect("valid re"));
        let sec_ws = SEC_WS_RE.get_or_init(|| {
            Regex::new(r"^/api/security/(?:workspace|ssh(?:/keys)?)$").expect("valid re")
        });
        let admin_families = ADMIN_FAMILIES_RE.get_or_init(|| {
            Regex::new(r"^/api/(?:server|setup|jobs|feature-lists|plans|resellers|accounts|ips|domains|databases|service-users|dns|mail|backups|transfers|lifecycle|web-features|git|cache|containers|apps|analytics|firewall|generations|reconcile|audit)(?:/|$)").expect("valid re")
        });
        if cert_ws.is_match(pathname) || sec_ws.is_match(pathname) {
            return true;
        }
        return if pathname == "/api/search" {
            method == "GET"
        } else {
            admin_families.is_match(pathname)
        };
    }

    // entry_point is Xpanel here.
    static BACKUPS_BLOCKED_RE: OnceLock<Regex> = OnceLock::new();
    let backups_blocked = BACKUPS_BLOCKED_RE.get_or_init(|| {
        Regex::new(r"^/api/backups/(?:files|components)(?:/|$)").expect("valid re")
    });
    if backups_blocked.is_match(pathname) {
        return false;
    }

    if pathname == "/api/account/preferences" {
        return method == "GET" || method == "PATCH";
    }
    if pathname == "/api/account/collaboration" {
        return method == "GET";
    }
    if pathname == "/api/account/collaboration/calendars" {
        return method == "POST";
    }
    static COLLAB_CAL_ID: OnceLock<Regex> = OnceLock::new();
    if COLLAB_CAL_ID
        .get_or_init(|| {
            Regex::new(r"^/api/account/collaboration/calendars/[0-9a-f]{32}$").expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "PATCH" || method == "DELETE";
    }
    if pathname == "/api/account/mailx/collections" {
        return method == "GET" || method == "PUT";
    }
    if pathname == "/api/account/mailx/mail-tools" {
        return method == "GET";
    }
    if pathname == "/api/account/mailx/mail-tools/lists" {
        return method == "GET" || method == "POST";
    }
    if pathname == "/api/account/mailx/mail-tools/learn"
        || pathname == "/api/account/mailx/mail-tools/apply"
    {
        return method == "POST";
    }
    if pathname == "/api/account/mailx/archive" {
        return method == "GET" || method == "PUT";
    }
    if pathname == "/api/account/mailx/archive/retention" {
        return method == "POST";
    }
    if pathname == "/api/account/mailx/greylisting" || pathname == "/api/account/mailx/routing" {
        return method == "GET" || method == "PUT";
    }
    if pathname == "/api/account/mailx/deliverability" {
        return method == "GET" || method == "POST";
    }
    if pathname == "/api/account/mailx/track-delivery" {
        return method == "GET";
    }
    if pathname == "/api/account/backups" {
        return method == "GET" || method == "POST";
    }
    static ACCT_BACKUP_POST: OnceLock<Regex> = OnceLock::new();
    if ACCT_BACKUP_POST
        .get_or_init(|| {
            Regex::new(r"^/api/account/backups/[^/]+/(?:preview|restore)$").expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "POST";
    }
    static ACCT_BACKUP_GET: OnceLock<Regex> = OnceLock::new();
    if ACCT_BACKUP_GET
        .get_or_init(|| {
            Regex::new(r"^/api/account/backups/[^/]+/(?:download|preview\.csv)$").expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "GET";
    }
    if pathname == "/api/account/cron" {
        return method == "GET" || method == "POST";
    }
    static ACCT_CRON_ID: OnceLock<Regex> = OnceLock::new();
    if ACCT_CRON_ID
        .get_or_init(|| Regex::new(r"^/api/account/cron/[0-9a-f-]{36}$").expect("valid re"))
        .is_match(pathname)
    {
        return method == "PATCH" || method == "DELETE";
    }
    static ACCT_CRON_STATUS: OnceLock<Regex> = OnceLock::new();
    if ACCT_CRON_STATUS
        .get_or_init(|| Regex::new(r"^/api/account/cron/[0-9a-f-]{36}/status$").expect("valid re"))
        .is_match(pathname)
    {
        return method == "GET";
    }
    static ACCT_CRON_RUN: OnceLock<Regex> = OnceLock::new();
    if ACCT_CRON_RUN
        .get_or_init(|| Regex::new(r"^/api/account/cron/[0-9a-f-]{36}/run$").expect("valid re"))
        .is_match(pathname)
    {
        return method == "POST";
    }
    if pathname == "/api/account/ssh/keys" || pathname == "/api/account/terminal" {
        return method == "GET" || method == "POST" || method == "DELETE";
    }
    static ACCT_DDNS: OnceLock<Regex> = OnceLock::new();
    if ACCT_DDNS
        .get_or_init(|| {
            Regex::new(r"^/api/account/dynamic-dns(?:/ddns_[A-Za-z0-9_-]{22}(?:/rotate)?)?$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "GET" || method == "POST" || method == "DELETE";
    }
    if pathname == "/api/account/git" {
        return method == "GET" || method == "POST";
    }
    if pathname == "/api/account/git/view" {
        return method == "GET";
    }
    static ACCT_GIT_WEBHOOK: OnceLock<Regex> = OnceLock::new();
    if ACCT_GIT_WEBHOOK
        .get_or_init(|| {
            Regex::new(r"^/api/account/git/webhook/[0-9a-f]{16,64}$").expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "POST";
    }
    if pathname == "/api/account/email/disk-usage" {
        return method == "GET";
    }
    if pathname == "/api/account/email/disk-usage/cleanup" {
        return method == "POST";
    }
    if pathname == "/api/account/packages"
        || pathname == "/api/account/database-remote-access"
        || pathname == "/api/account/developer"
    {
        return method == "GET" || method == "POST";
    }
    if pathname == "/api/account/developer/functions"
        || pathname == "/api/account/developer/openapi"
    {
        return method == "GET";
    }
    if pathname == "/api/account/developer/call" {
        return method == "POST";
    }
    static ACCT_PGP: OnceLock<Regex> = OnceLock::new();
    if ACCT_PGP
        .get_or_init(|| {
            Regex::new(r"^/api/account/pgp(?:/(?:[A-F0-9]{40}|[A-F0-9]{64})/public)?$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "GET" || method == "POST" || method == "DELETE";
    }
    static ACCT_LOGS_RW: OnceLock<Regex> = OnceLock::new();
    if ACCT_LOGS_RW
        .get_or_init(|| {
            Regex::new(r"^/api/account/logs/[0-9a-f-]{36}/(?:access|error)$").expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "GET";
    }
    if pathname == "/api/account/logs/settings" {
        return method == "GET" || method == "PUT";
    }
    static ACCT_LOGS_DL: OnceLock<Regex> = OnceLock::new();
    if ACCT_LOGS_DL
        .get_or_init(|| {
            Regex::new(r"^/api/account/logs/[0-9a-f-]{36}/access/download$").expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "GET";
    }
    static ACCT_LOGS_ARCH: OnceLock<Regex> = OnceLock::new();
    if ACCT_LOGS_ARCH
        .get_or_init(|| {
            Regex::new(r"^/api/account/logs/archives(?:/[a-z0-9.-]{1,280}\.gz)?$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "GET";
    }
    if pathname == "/api/account/web-stats" {
        return method == "GET" || method == "PUT";
    }
    static ACCT_WEBALIZER: OnceLock<Regex> = OnceLock::new();
    if ACCT_WEBALIZER
        .get_or_init(|| {
            Regex::new(
                r"^/api/account/web-stats/webalizer/https?/[a-z0-9.-]{1,253}/[a-z_0-9.]{1,40}$",
            )
            .expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "GET";
    }
    if pathname == "/api/account/home"
        || pathname == "/api/account/security/summary"
        || pathname == "/api/account/site-health"
        || pathname == "/api/account/resources/live"
        || pathname == "/api/account/web-disk"
        || pathname == "/api/account/calendars-contacts/connection"
        || pathname == "/api/account/calendars-contacts/connection/apple.mobileconfig"
    {
        return method == "GET";
    }
    if pathname == "/api/account/sec/waf" {
        return method == "GET" || method == "PUT";
    }
    if pathname == "/api/account/ip-blocker"
        || pathname == "/api/account/edge-cache"
        || pathname == "/api/account/leech-protection"
    {
        return method == "GET" || method == "POST";
    }
    if pathname == "/api/account/sec/cloudflare" || pathname == "/api/account/sec/cloudflare/zone" {
        return method == "GET";
    }
    if pathname == "/api/account/sec/cloudflare/purge" {
        return method == "POST";
    }
    static ACCT_STAGING_GET: OnceLock<Regex> = OnceLock::new();
    if pathname == "/api/account/staging"
        || ACCT_STAGING_GET
            .get_or_init(|| Regex::new(r"^/api/account/staging/[0-9a-f-]{36}$").expect("valid re"))
            .is_match(pathname)
    {
        return method == "GET";
    }
    static ACCT_STAGING_POST: OnceLock<Regex> = OnceLock::new();
    if ACCT_STAGING_POST
        .get_or_init(|| {
            Regex::new(r"^/api/account/staging/[0-9a-f-]{36}/(?:copy|review|promote|discard)$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "POST";
    }
    if pathname == "/api/account/announcements" {
        return method == "GET";
    }
    static ACCT_PLUGINS: OnceLock<Regex> = OnceLock::new();
    if ACCT_PLUGINS
        .get_or_init(|| {
            Regex::new(r"^/api/account/plugins(?:/[a-z0-9_-]{1,64}/[a-z0-9_-]{1,64}/icon)?$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "GET";
    }
    static ACCT_ANN_DISMISS: OnceLock<Regex> = OnceLock::new();
    if ACCT_ANN_DISMISS
        .get_or_init(|| {
            Regex::new(r"^/api/account/announcements/[0-9a-f-]{36}/dismiss$").expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "POST";
    }
    if pathname == "/api/account/team" {
        return method == "GET" || method == "POST";
    }
    static ACCT_TEAM_ID: OnceLock<Regex> = OnceLock::new();
    if ACCT_TEAM_ID
        .get_or_init(|| Regex::new(r"^/api/account/team/[0-9a-f-]{36}$").expect("valid re"))
        .is_match(pathname)
    {
        return method == "PUT" || method == "DELETE";
    }
    static ACCT_TEAM_ACTION: OnceLock<Regex> = OnceLock::new();
    if ACCT_TEAM_ACTION
        .get_or_init(|| {
            Regex::new(r"^/api/account/team/[0-9a-f-]{36}/(?:suspend|reinstate|password-link)$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "POST";
    }
    if pathname == "/api/account/database-insights"
        || pathname == "/api/account/ftp/sessions"
        || pathname == "/api/account/ftp/monthly-report"
    {
        return method == "GET";
    }
    if pathname == "/api/account/ftp/sessions/disconnect" {
        return method == "POST";
    }
    if pathname == "/api/account/ftp/anonymous" {
        return method == "GET" || method == "PUT";
    }
    if pathname == "/api/account/optimize" || pathname == "/api/account/applications" {
        return method == "GET";
    }
    if pathname == "/api/account/applications/jobs"
        || pathname == "/api/account/applications/recover"
    {
        return method == "POST";
    }
    if pathname == "/api/account/runtime" {
        return method == "GET" || method == "POST";
    }
    if pathname == "/api/account/runtime/log" || pathname == "/api/account/file-restoration" {
        return method == "GET";
    }
    static ACCT_FILE_REST: OnceLock<Regex> = OnceLock::new();
    if ACCT_FILE_REST
        .get_or_init(|| {
            Regex::new(r"^/api/account/file-restoration/(?:browse|preview|restore)$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "POST";
    }
    if pathname == "/api/account/team-audit"
        || pathname == "/api/account/server-information"
        || pathname == "/api/account/perl-modules/log"
        || pathname == "/api/account/perl-modules/search"
    {
        return method == "GET";
    }
    if pathname == "/api/account/perl-modules"
        || pathname == "/api/account/images"
        || pathname == "/api/account/website-backups"
    {
        return method == "GET" || method == "POST";
    }
    static DB_ENGINES_GET: OnceLock<Regex> = OnceLock::new();
    if DB_ENGINES_GET
        .get_or_init(|| {
            Regex::new(r"^/api/account/database-engines/(?:postgresql|phpmyadmin|phppgadmin)$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "GET";
    }
    static DB_PG_POST: OnceLock<Regex> = OnceLock::new();
    if DB_PG_POST
        .get_or_init(|| {
            Regex::new(r"^/api/account/database-engines/postgresql/(?:users|databases)$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "POST";
    }
    static DB_PG_DEL: OnceLock<Regex> = OnceLock::new();
    if DB_PG_DEL
        .get_or_init(|| {
            Regex::new(
                r"^/api/account/database-engines/postgresql/(?:users|databases)/[0-9a-f-]{36}$",
            )
            .expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "DELETE";
    }
    static DB_PG_ACTION: OnceLock<Regex> = OnceLock::new();
    if DB_PG_ACTION
        .get_or_init(|| {
            Regex::new(r"^/api/account/database-engines/postgresql/(?:users/[0-9a-f-]{36}/password|databases/[0-9a-f-]{36}/(?:trash|restore))$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "POST";
    }
    if pathname == "/api/account/database-engines/phpmyadmin/sign-on"
        || pathname == "/api/account/database-engines/phppgadmin/sign-on"
    {
        return method == "POST";
    }
    if pathname == "/api/account/virus-scan" {
        return method == "GET" || method == "POST";
    }
    static NET_TOOLS_RE: OnceLock<Regex> = OnceLock::new();
    if NET_TOOLS_RE
        .get_or_init(|| {
            Regex::new(r"^/api/account/network-tools/(?:dns|ping|traceroute|port)$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "POST";
    }
    if pathname == "/api/accounts/disk-quotas" {
        return false;
    }
    static ACCTS_ADMIN_RE: OnceLock<Regex> = OnceLock::new();
    if ACCTS_ADMIN_RE
        .get_or_init(|| {
            Regex::new(r"^/api/accounts/(?:admin|enhancements|skeleton|web-templates)(?:/|$)")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return false;
    }
    static ACCTS_BASE_RE: OnceLock<Regex> = OnceLock::new();
    if ACCTS_BASE_RE
        .get_or_init(|| Regex::new(r"^/api/accounts(?:/[^/]+)?$").expect("valid re"))
        .is_match(pathname)
    {
        return method == "GET";
    }
    static ACCTS_FILES_RE: OnceLock<Regex> = OnceLock::new();
    if ACCTS_FILES_RE
        .get_or_init(|| Regex::new(r"^/api/accounts/[^/]+/files$").expect("valid re"))
        .is_match(pathname)
    {
        return true;
    }
    static ACCTS_CERTS_RE: OnceLock<Regex> = OnceLock::new();
    if ACCTS_CERTS_RE
        .get_or_init(|| Regex::new(r"^/api/accounts/[^/]+/certificates$").expect("valid re"))
        .is_match(pathname)
    {
        return method == "GET" || method == "POST";
    }
    static ACCTS_CERTS_INSTALL_RE: OnceLock<Regex> = OnceLock::new();
    if ACCTS_CERTS_INSTALL_RE
        .get_or_init(|| {
            Regex::new(r"^/api/accounts/[^/]+/certificates/install$").expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "POST";
    }
    static ACCTS_CERTS_DEL_RE: OnceLock<Regex> = OnceLock::new();
    if ACCTS_CERTS_DEL_RE
        .get_or_init(|| {
            Regex::new(r"^/api/accounts/[^/]+/certificates/[0-9a-f-]{36}$").expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "DELETE";
    }
    static ACCTS_SSL_GET_RE: OnceLock<Regex> = OnceLock::new();
    if ACCTS_SSL_GET_RE
        .get_or_init(|| Regex::new(r"^/api/accounts/[^/]+/ssl$").expect("valid re"))
        .is_match(pathname)
    {
        return method == "GET";
    }
    static ACCTS_SSL_POST_RE: OnceLock<Regex> = OnceLock::new();
    if ACCTS_SSL_POST_RE
        .get_or_init(|| {
            Regex::new(r"^/api/accounts/[^/]+/ssl/(?:keys|csrs|certificates)$").expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "POST";
    }
    static ACCTS_SSL_ITEM_RE: OnceLock<Regex> = OnceLock::new();
    if ACCTS_SSL_ITEM_RE
        .get_or_init(|| {
            Regex::new(
                r"^/api/accounts/[^/]+/ssl/(?:keys|csrs|certificates)/[a-z0-9][a-z0-9_-]{0,63}$",
            )
            .expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "GET" || method == "PATCH" || method == "DELETE";
    }
    if pathname == "/api/account/traffic-monitor" {
        return method == "GET";
    }
    if pathname == "/api/account/traffic-monitor/block-ip" {
        return method == "POST";
    }
    static ACCT_CONNECT_DEV_GET: OnceLock<Regex> = OnceLock::new();
    if ACCT_CONNECT_DEV_GET
        .get_or_init(|| {
            Regex::new(r"^/api/account/email/connect-devices(?:/(?:autoconfig\.xml|apple\.mobileconfig))?$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "GET";
    }
    if pathname == "/api/account/email/connect-devices/send-instructions" {
        return method == "POST";
    }
    static ACCT_PROXY_RULES: OnceLock<Regex> = OnceLock::new();
    if pathname == "/api/account/domains/proxy-rules"
        || ACCT_PROXY_RULES
            .get_or_init(|| {
                Regex::new(r"^/api/account/domains/proxy-rules/(?:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|[a-z0-9.-]{1,253})$")
                    .expect("valid re")
            })
            .is_match(pathname)
    {
        return method == "GET" || method == "POST" || method == "PUT" || method == "DELETE";
    }
    if pathname == "/api/account/proxy-projects" {
        return method == "GET" || method == "POST";
    }
    static ACCT_PROXY_PROJ_ID: OnceLock<Regex> = OnceLock::new();
    if ACCT_PROXY_PROJ_ID
        .get_or_init(|| {
            Regex::new(r"^/api/account/proxy-projects/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "GET" || method == "PUT" || method == "DELETE";
    }
    static ACCT_PROXY_PROJ_RULES: OnceLock<Regex> = OnceLock::new();
    if ACCT_PROXY_PROJ_RULES
        .get_or_init(|| {
            Regex::new(r"^/api/account/proxy-projects/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/rules$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "POST" || method == "DELETE";
    }
    if pathname == "/api/account/php/ini" {
        return method == "GET";
    }
    if pathname == "/api/account/php/ini/preview" || pathname == "/api/account/php/ini/apply" {
        return method == "POST";
    }
    if pathname == "/api/account/resources/folders" {
        return method == "GET";
    }
    if pathname == "/api/account/cron/preview" {
        return method == "POST";
    }
    if pathname == "/api/account/cron/mailto" {
        return method == "GET" || method == "PUT";
    }
    static ACCT_DOM_CERT: OnceLock<Regex> = OnceLock::new();
    if ACCT_DOM_CERT
        .get_or_init(|| {
            Regex::new(r"^/api/account/domains/[0-9a-f-]{36}/certificate$").expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "GET";
    }
    static ACCT_DOM_HTTPS: OnceLock<Regex> = OnceLock::new();
    if ACCT_DOM_HTTPS
        .get_or_init(|| {
            Regex::new(r"^/api/account/domains/[0-9a-f-]{36}/force-https$").expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "POST";
    }
    static ACCT_DOM_REDIR: OnceLock<Regex> = OnceLock::new();
    if ACCT_DOM_REDIR
        .get_or_init(|| {
            Regex::new(r"^/api/account/domains/[0-9a-f-]{36}/redirect$").expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "PUT";
    }
    if pathname == "/api/account/domains/rename-primary" {
        return method == "POST";
    }
    if pathname == "/api/account/databases/inspect" {
        return method == "GET";
    }
    if pathname == "/api/account/databases/sql-preview" {
        return method == "POST";
    }
    static ACCT_DB_CHARSET: OnceLock<Regex> = OnceLock::new();
    if ACCT_DB_CHARSET
        .get_or_init(|| {
            Regex::new(r"^/api/account/databases/[0-9a-f-]{36}/charset$").expect("valid re")
        })
        .is_match(pathname)
    {
        return method == "PUT";
    }
    static OWNER_FAMILIES: OnceLock<Regex> = OnceLock::new();
    if OWNER_FAMILIES
        .get_or_init(|| {
            Regex::new(r"^/api/(?:domains|databases|service-users|dns|backups|web-features|git|cache|containers|apps|analytics)(?:/|$)")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return pathname != "/api/analytics/io";
    }
    static MAIL_FAMILY: OnceLock<Regex> = OnceLock::new();
    if MAIL_FAMILY
        .get_or_init(|| Regex::new(r"^/api/mail(?:/|$)").expect("valid re"))
        .is_match(pathname)
    {
        return pathname != "/api/mail/ips";
    }
    false
}

// ---- Team Roles & Route Policies (`team-access.ts` + `authorization.ts`) ---------------------

pub const TEAM_ROLES: [TeamRole; 4] = [
    TeamRole::Administrator,
    TeamRole::Database,
    TeamRole::Email,
    TeamRole::Web,
];

const ADMINISTRATOR_EXCLUDED: &[&str] = &[
    "team-audit-log",
    "user-manager",
    "calendars-contacts-management",
    "calendars-contacts-sharing",
    "calendars-contacts-config",
];

const OWNER_ONLY_TOOLS: &[&str] = &["api-tokens", "two-factor-auth", "domain-htaccess"];

pub fn team_roles_allow_tool(
    roles: &[TeamRole],
    tool_id: &str,
    surface: &str,
    group_id: &str,
    root_only: bool,
) -> bool {
    if surface != "xpanel"
        || root_only
        || group_id == "preferences"
        || OWNER_ONLY_TOOLS.contains(&tool_id)
    {
        return false;
    }
    if roles.contains(&TeamRole::Administrator) && !ADMINISTRATOR_EXCLUDED.contains(&tool_id) {
        return true;
    }
    roles.iter().any(|role| match role {
        TeamRole::Administrator => false,
        TeamRole::Database => group_id == "databases",
        TeamRole::Email => group_id == "email",
        TeamRole::Web => matches!(group_id, "files" | "domains" | "software"),
    })
}

pub fn team_tool_ids(roles: &[TeamRole], catalog: &Catalog) -> Vec<String> {
    let mut ids: Vec<String> = catalog
        .tools()
        .iter()
        .filter(|tool| {
            team_roles_allow_tool(
                roles,
                &tool.id,
                tool.surface.as_str(),
                &tool.group_id,
                tool.root_only,
            )
        })
        .map(|tool| tool.id.clone())
        .collect();
    ids.sort();
    ids
}

pub fn is_mailbox_route_allowed(pathname: &str, method: &str) -> bool {
    if pathname == "/api/webmail" || pathname.starts_with("/api/webmail/") {
        return true;
    }
    if pathname == "/api/mail/filters" || pathname.starts_with("/api/mail/filters/") {
        return true;
    }
    if method == "GET" && pathname == "/api/auth/me" {
        return true;
    }
    if (pathname == "/api/auth/ui-preferences" || pathname == "/api/auth/personal-preferences")
        && (method == "GET" || method == "PUT")
    {
        return true;
    }
    if method == "POST"
        && (pathname == "/api/auth/logout" || pathname == "/api/auth/change-password")
    {
        return true;
    }
    false
}

/// Routes any valid API token may call whatever its scopes: reading its own access, and the MCP
/// endpoint, whose every tool call is authorized again as a request of its own.
pub fn is_token_self_route(pathname: &str, method: &str) -> bool {
    (pathname == "/api/access" && method == "GET") || (pathname == "/api/mcp" && method == "POST")
}

pub fn has_api_scope(scopes: &[String], scope: &str, is_mailbox: bool) -> bool {
    let resource = scope.rfind(':').map(|idx| &scope[..idx]).unwrap_or(scope);
    if scopes
        .iter()
        .any(|s| s == "*" || s == scope || s == &format!("{resource}:*"))
    {
        return true;
    }
    if is_mailbox {
        let non_mailbox_empty = scopes.iter().all(|s| s.starts_with("mailbox:"));
        if non_mailbox_empty && matches!(resource, "webmail" | "mail" | "auth") {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeAccess {
    Read,
    Write,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutePolicy {
    pub resource: String,
    pub scope_access: Option<ScopeAccess>,
    pub acl: Option<ResellerAcl>,
    pub root_only: bool,
    pub tool_ids: Vec<String>,
}

fn is_read_method(method: &str) -> bool {
    matches!(method, "GET" | "HEAD" | "OPTIONS")
}

/// The API token scope a route needs: `resource:read` or `resource:write`, from the policy or,
/// when it names none, from the method.
pub fn required_scope(policy: &RoutePolicy, method: &str) -> String {
    let write = match policy.scope_access {
        Some(ScopeAccess::Read) => false,
        Some(ScopeAccess::Write) => true,
        None => !is_read_method(method),
    };
    format!(
        "{}:{}",
        policy.resource,
        if write { "write" } else { "read" }
    )
}

/// Route authorization policy table matching `apps/api/src/authorization.ts::policyForRequest`.
pub fn policy_for_request(pathname: &str, method: &str) -> Result<RoutePolicy> {
    let read = is_read_method(method);
    let p = |resource: &str,
             scope_access: Option<ScopeAccess>,
             acl: Option<ResellerAcl>,
             root_only: bool,
             tools: &[&str]| RoutePolicy {
        resource: resource.to_string(),
        scope_access,
        acl,
        root_only,
        tool_ids: tools.iter().map(|s| (*s).to_string()).collect(),
    };

    if pathname == "/api/auth" || pathname.starts_with("/api/auth/") {
        return Ok(p("auth", None, None, false, &[]));
    }
    if pathname == "/api/handoff/xpanel" {
        return Ok(p(
            "handoff",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &[],
        ));
    }
    if pathname == "/api/handoff/xmail" {
        return Ok(p(
            "handoff",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["email-accounts"],
        ));
    }
    if pathname == "/api/events/recent" || pathname == "/api/ws" {
        return Ok(p("events", None, None, false, &[]));
    }
    if pathname == "/api/catalog" {
        return Ok(p("catalog", None, None, false, &[]));
    }
    if pathname == "/api/account/preferences" {
        return Ok(p(
            "account-preferences",
            None,
            None,
            false,
            &["account-preferences"],
        ));
    }
    if pathname == "/api/account/team-audit" {
        return Ok(p(
            "team-audit-log",
            None,
            Some(ResellerAcl::ListAccounts),
            false,
            &["team-audit-log"],
        ));
    }
    if pathname == "/api/account/server-information" {
        return Ok(p(
            "server-information",
            None,
            Some(ResellerAcl::ListAccounts),
            false,
            &["xpanel-server-information"],
        ));
    }
    if pathname == "/api/account/perl-modules"
        || pathname == "/api/account/perl-modules/log"
        || pathname == "/api/account/perl-modules/search"
    {
        return Ok(p(
            "perl-modules",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["perl-modules"],
        ));
    }
    if pathname == "/api/account/images" {
        return Ok(p(
            "images",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["images"],
        ));
    }
    if pathname == "/api/account/website-backups" {
        return Ok(p(
            "website-backups",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["website-backups"],
        ));
    }
    static COLLAB_RE: OnceLock<Regex> = OnceLock::new();
    if COLLAB_RE
        .get_or_init(|| {
            Regex::new(r"^/api/account/collaboration(?:/calendars(?:/[0-9a-f]{32})?)?$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return Ok(p(
            "webmail",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &[
                "email-accounts",
                "calendars-contacts-management",
                "calendars-contacts-sharing",
                "calendars-contacts-config",
            ],
        ));
    }
    if pathname == "/api/account/mailx/collections" {
        return Ok(p(
            "webmail",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &[
                "email-accounts",
                "calendars-contacts-management",
                "calendars-contacts-config",
            ],
        ));
    }
    if pathname == "/api/account/mailx/greylisting" {
        return Ok(p(
            "mail",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["email-accounts", "greylisting"],
        ));
    }
    if pathname == "/api/account/mailx/routing" {
        return Ok(p(
            "mail",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["email-accounts", "email-routing"],
        ));
    }
    if pathname == "/api/account/mailx/deliverability" {
        return Ok(p(
            "mail",
            Some(ScopeAccess::Read),
            Some(ResellerAcl::ListAccounts),
            false,
            &["email-accounts", "email-deliverability"],
        ));
    }
    if pathname == "/api/account/mailx/track-delivery" {
        return Ok(p(
            "mail",
            None,
            Some(ResellerAcl::ListAccounts),
            false,
            &["email-accounts", "track-delivery"],
        ));
    }
    if pathname == "/api/account/mailx/mail-tools/lists" {
        return Ok(p(
            "mail",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["email-accounts", "mailing-lists"],
        ));
    }
    if pathname == "/api/account/mailx/mail-tools"
        || pathname == "/api/account/mailx/mail-tools/learn"
        || pathname == "/api/account/mailx/mail-tools/apply"
    {
        return Ok(p(
            "mail",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["email-accounts", "spam-filters"],
        ));
    }
    if pathname == "/api/account/mailx/archive"
        || pathname == "/api/account/mailx/archive/retention"
    {
        return Ok(p(
            "mail",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["email-accounts", "email-archive"],
        ));
    }
    if pathname == "/api/admin/preferences" {
        return Ok(p(
            "admin-preferences",
            None,
            None,
            false,
            &["aapanel-language-theme"],
        ));
    }
    if pathname == "/api/account/file-restoration"
        || pathname == "/api/account/file-restoration/browse"
        || pathname == "/api/account/file-restoration/preview"
        || pathname == "/api/account/file-restoration/restore"
    {
        let scope = if method == "POST" && !pathname.ends_with("/restore") {
            Some(ScopeAccess::Read)
        } else {
            None
        };
        return Ok(p(
            "backups",
            scope,
            Some(ResellerAcl::EditAccount),
            false,
            &["file-restoration"],
        ));
    }
    if pathname == "/api/admin/favorites" {
        return Ok(p(
            "admin-preferences",
            None,
            None,
            false,
            &["whm-home-favorites"],
        ));
    }
    if pathname == "/api/admin/notifications" || pathname == "/api/admin/notifications/read" {
        return Ok(p(
            "admin-preferences",
            None,
            None,
            false,
            &["whm-notifications"],
        ));
    }
    if pathname == "/api/account/backups" || pathname.starts_with("/api/account/backups/") {
        let tool = if pathname.ends_with("preview")
            || pathname.ends_with("preview.csv")
            || pathname.ends_with("restore")
        {
            "backup-restoration"
        } else {
            "backup"
        };
        let scope = if method == "POST" && pathname.ends_with("/preview") {
            Some(ScopeAccess::Read)
        } else {
            None
        };
        return Ok(p(
            "backups",
            scope,
            Some(ResellerAcl::EditAccount),
            false,
            &[tool],
        ));
    }
    if pathname == "/api/account/cron" || pathname.starts_with("/api/account/cron/") {
        let acl = if pathname == "/api/account/cron/preview" {
            ResellerAcl::ListAccounts
        } else {
            ResellerAcl::EditAccount
        };
        let scope = if method == "POST" && pathname == "/api/account/cron/preview" {
            Some(ScopeAccess::Read)
        } else {
            None
        };
        return Ok(p("cron", scope, Some(acl), false, &["cron-jobs"]));
    }
    if pathname == "/api/account/ssh/keys" {
        return Ok(p(
            "ssh",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["ssh-access"],
        ));
    }
    if pathname == "/api/account/terminal" {
        return Ok(p(
            "shell",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["terminal"],
        ));
    }
    if pathname == "/api/account/dynamic-dns" || pathname.starts_with("/api/account/dynamic-dns/") {
        return Ok(p(
            "dynamic-dns",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["dynamic-dns"],
        ));
    }
    if pathname == "/api/account/optimize" {
        return Ok(p(
            "optimize",
            Some(ScopeAccess::Read),
            Some(ResellerAcl::ListAccounts),
            false,
            &["optimize-website"],
        ));
    }
    if pathname == "/api/account/runtime" || pathname == "/api/account/runtime/log" {
        return Ok(p(
            "runtime",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &[],
        ));
    }
    if pathname == "/api/account/applications"
        || pathname == "/api/account/applications/jobs"
        || pathname == "/api/account/applications/recover"
    {
        return Ok(p(
            "applications",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["application-manager"],
        ));
    }
    if pathname == "/api/account/git" {
        return Ok(p(
            "git",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["git-version-control"],
        ));
    }
    if pathname == "/api/account/git/view" {
        return Ok(p(
            "git",
            Some(ScopeAccess::Read),
            Some(ResellerAcl::ListAccounts),
            false,
            &["git-version-control", "gitweb"],
        ));
    }
    if pathname == "/api/account/email/disk-usage"
        || pathname == "/api/account/email/disk-usage/cleanup"
    {
        return Ok(p(
            "mail",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["email-disk-usage"],
        ));
    }
    if pathname == "/api/account/staging" || pathname.starts_with("/api/account/staging/") {
        let scope = if method == "POST" && pathname.ends_with("/review") {
            Some(ScopeAccess::Read)
        } else {
            None
        };
        return Ok(p(
            "staging",
            scope,
            Some(ResellerAcl::EditAccount),
            false,
            &["site-staging"],
        ));
    }
    if pathname == "/api/account/packages" {
        return Ok(p(
            "account-packages",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["php-pear-packages"],
        ));
    }
    if pathname == "/api/account/database-remote-access" {
        return Ok(p(
            "databases",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["remote-database-access"],
        ));
    }
    if pathname == "/api/account/ftp/sessions" || pathname == "/api/account/ftp/sessions/disconnect"
    {
        return Ok(p(
            "files",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["ftp-connections"],
        ));
    }
    if pathname == "/api/account/ftp/anonymous" {
        return Ok(p(
            "files",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["anonymous-ftp"],
        ));
    }
    if pathname == "/api/account/ftp/monthly-report" {
        return Ok(p(
            "files",
            None,
            Some(ResellerAcl::ListAccounts),
            false,
            &["web-stats-ftp"],
        ));
    }
    if pathname == "/api/account/database-engines/postgresql"
        || pathname == "/api/account/database-engines/phppgadmin"
    {
        let tool = if pathname.ends_with("/postgresql") {
            "postgresql-databases"
        } else {
            "phppgadmin"
        };
        return Ok(p(
            "databases",
            None,
            Some(ResellerAcl::ListAccounts),
            false,
            &[tool],
        ));
    }
    if pathname.starts_with("/api/account/database-engines/postgresql/users")
        || pathname.starts_with("/api/account/database-engines/postgresql/databases")
    {
        return Ok(p(
            "databases",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["postgresql-databases"],
        ));
    }
    if pathname == "/api/account/database-engines/phpmyadmin"
        || pathname == "/api/account/database-engines/phpmyadmin/sign-on"
    {
        return Ok(p(
            "databases",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["phpmyadmin"],
        ));
    }
    if pathname == "/api/account/database-engines/phppgadmin/sign-on" {
        return Ok(p(
            "databases",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["phppgadmin"],
        ));
    }
    if pathname == "/api/account/developer"
        || pathname == "/api/account/developer/functions"
        || pathname == "/api/account/developer/call"
        || pathname == "/api/account/developer/openapi"
    {
        return Ok(p(
            "developer",
            Some(ScopeAccess::Read),
            None,
            false,
            &["api-shell"],
        ));
    }
    if pathname == "/api/metrics" {
        return Ok(p("metrics", Some(ScopeAccess::Read), None, true, &[]));
    }
    if pathname == "/api/server/panel/developer"
        || pathname == "/api/server/panel/integrations"
        || pathname == "/api/server/panel/developer/functions"
        || pathname == "/api/server/panel/developer/call"
        || pathname == "/api/server/panel/developer/openapi"
    {
        return Ok(p("server", Some(ScopeAccess::Read), None, true, &[]));
    }
    if pathname == "/api/account/pgp" || pathname.starts_with("/api/account/pgp/") {
        return Ok(p(
            "pgp",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["email-encryption"],
        ));
    }
    static SITE_PUB_RE: OnceLock<Regex> = OnceLock::new();
    if SITE_PUB_RE
        .get_or_init(|| {
            Regex::new(r"^/api/domains/[0-9a-f-]{36}/site-publisher(?:/|$)").expect("valid re")
        })
        .is_match(pathname)
    {
        let scope = if pathname.ends_with("/preview") {
            Some(ScopeAccess::Read)
        } else {
            None
        };
        return Ok(p(
            "site-publisher",
            scope,
            Some(ResellerAcl::EditAccount),
            false,
            &["site-publisher"],
        ));
    }
    static ACCT_LOGS_RE: OnceLock<Regex> = OnceLock::new();
    if ACCT_LOGS_RE
        .get_or_init(|| {
            Regex::new(r"^/api/account/logs/[0-9a-f-]{36}/(?:access|error)$").expect("valid re")
        })
        .is_match(pathname)
    {
        let tool = if pathname.ends_with("/access") {
            "raw-access"
        } else {
            "errors"
        };
        return Ok(p(
            "logs",
            None,
            Some(ResellerAcl::ListAccounts),
            false,
            &[tool],
        ));
    }
    if pathname == "/api/account/logs/settings"
        || pathname == "/api/account/logs/archives"
        || pathname.starts_with("/api/account/logs/archives/")
    {
        return Ok(p(
            "logs",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["raw-access"],
        ));
    }
    static ACCT_LOGS_DL_RE: OnceLock<Regex> = OnceLock::new();
    if ACCT_LOGS_DL_RE
        .get_or_init(|| {
            Regex::new(r"^/api/account/logs/[0-9a-f-]{36}/access/download$").expect("valid re")
        })
        .is_match(pathname)
    {
        return Ok(p(
            "logs",
            None,
            Some(ResellerAcl::ListAccounts),
            false,
            &["raw-access"],
        ));
    }
    if pathname == "/api/account/web-stats" {
        return Ok(p(
            "analytics",
            None,
            Some(if method == "GET" {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            if method == "GET" {
                &[]
            } else {
                &["metrics-editor"]
            },
        ));
    }
    if pathname.starts_with("/api/account/web-stats/webalizer/") {
        return Ok(p(
            "analytics",
            None,
            Some(ResellerAcl::ListAccounts),
            false,
            &["web-stats-webalizer"],
        ));
    }
    if pathname == "/api/server/web-stats" || pathname == "/api/server/web-stats/process" {
        return Ok(p("server", None, None, true, &[]));
    }
    if pathname == "/api/account/site-health" {
        return Ok(p(
            "health",
            None,
            Some(ResellerAcl::ListAccounts),
            false,
            &["account-health-overview"],
        ));
    }
    if pathname == "/api/account/resources/live" || pathname == "/api/account/resources/folders" {
        return Ok(p(
            "accounts",
            Some(ScopeAccess::Read),
            Some(ResellerAcl::ListAccounts),
            false,
            &["resource-usage"],
        ));
    }
    if pathname == "/api/account/php/ini"
        || pathname == "/api/account/php/ini/preview"
        || pathname == "/api/account/php/ini/apply"
    {
        let preview_or_read = read || pathname == "/api/account/php/ini/preview";
        let scope = if method == "POST" && pathname == "/api/account/php/ini/preview" {
            Some(ScopeAccess::Read)
        } else {
            None
        };
        return Ok(p(
            "php",
            scope,
            Some(if preview_or_read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["multiphp-ini-editor"],
        ));
    }
    static ACCT_DOM_PROXY_RULES_RE: OnceLock<Regex> = OnceLock::new();
    if pathname == "/api/account/domains/proxy-rules"
        || ACCT_DOM_PROXY_RULES_RE
            .get_or_init(|| {
                Regex::new(r"^/api/account/domains/proxy-rules/(?:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|[a-z0-9.-]{1,253})$")
                    .expect("valid re")
            })
            .is_match(pathname)
    {
        return Ok(p(
            "domains",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["domains"],
        ));
    }
    static ACCT_PROXY_PROJECTS_RE: OnceLock<Regex> = OnceLock::new();
    if pathname == "/api/account/proxy-projects"
        || ACCT_PROXY_PROJECTS_RE
            .get_or_init(|| {
                Regex::new(r"^/api/account/proxy-projects/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}(?:/rules)?$")
                    .expect("valid re")
            })
            .is_match(pathname)
    {
        return Ok(p(
            "domains",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["domains"],
        ));
    }
    static ACCT_DOM_CERT_RE: OnceLock<Regex> = OnceLock::new();
    if ACCT_DOM_CERT_RE
        .get_or_init(|| {
            Regex::new(r"^/api/account/domains/[0-9a-f-]{36}/certificate$").expect("valid re")
        })
        .is_match(pathname)
    {
        return Ok(p(
            "domains",
            Some(ScopeAccess::Read),
            Some(ResellerAcl::ListAccounts),
            false,
            &["domains"],
        ));
    }
    static ACCT_DOM_HTTPS_RE: OnceLock<Regex> = OnceLock::new();
    if ACCT_DOM_HTTPS_RE
        .get_or_init(|| {
            Regex::new(r"^/api/account/domains/[0-9a-f-]{36}/force-https$").expect("valid re")
        })
        .is_match(pathname)
    {
        return Ok(p(
            "domains",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["domains", "force-https-redirect"],
        ));
    }
    static ACCT_DOM_REDIR_RE: OnceLock<Regex> = OnceLock::new();
    if pathname == "/api/account/domains/rename-primary"
        || ACCT_DOM_REDIR_RE
            .get_or_init(|| {
                Regex::new(r"^/api/account/domains/[0-9a-f-]{36}/redirect$").expect("valid re")
            })
            .is_match(pathname)
    {
        return Ok(p(
            "domains",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["domains"],
        ));
    }
    if pathname == "/api/account/databases/inspect"
        || pathname == "/api/account/databases/sql-preview"
    {
        return Ok(p(
            "databases",
            Some(ScopeAccess::Read),
            Some(ResellerAcl::ListAccounts),
            false,
            &["mysql-databases"],
        ));
    }
    static ACCT_DB_CHARSET_RE: OnceLock<Regex> = OnceLock::new();
    if ACCT_DB_CHARSET_RE
        .get_or_init(|| {
            Regex::new(r"^/api/account/databases/[0-9a-f-]{36}/charset$").expect("valid re")
        })
        .is_match(pathname)
    {
        return Ok(p(
            "databases",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["mysql-databases"],
        ));
    }
    if pathname == "/api/account/traffic-monitor" {
        return Ok(p(
            "analytics",
            Some(ScopeAccess::Read),
            Some(ResellerAcl::ListAccounts),
            false,
            &["traffic-monitor"],
        ));
    }
    if pathname == "/api/account/traffic-monitor/block-ip" {
        return Ok(p(
            "edge",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["traffic-monitor", "ip-blocker"],
        ));
    }
    static ACCT_CONN_DEV_RE: OnceLock<Regex> = OnceLock::new();
    if ACCT_CONN_DEV_RE
        .get_or_init(|| {
            Regex::new(r"^/api/account/email/connect-devices(?:/(?:autoconfig\.xml|apple\.mobileconfig|send-instructions))?$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return Ok(p(
            "mail",
            if read { Some(ScopeAccess::Read) } else { None },
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["email-accounts", "connect-devices"],
        ));
    }
    if pathname == "/api/account/web-disk" {
        return Ok(p(
            "files",
            None,
            Some(ResellerAcl::ListAccounts),
            false,
            &["web-disk"],
        ));
    }
    if pathname == "/api/account/calendars-contacts/connection"
        || pathname == "/api/account/calendars-contacts/connection/apple.mobileconfig"
    {
        return Ok(p(
            "webmail",
            None,
            Some(ResellerAcl::ListAccounts),
            false,
            &["email-accounts", "calendars-contacts-config"],
        ));
    }
    if pathname == "/api/account/sec/waf" {
        return Ok(p(
            "waf",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["modsecurity"],
        ));
    }
    if pathname == "/api/account/ip-blocker" || pathname == "/api/account/edge-cache" {
        let tool = if pathname.ends_with("/ip-blocker") {
            "ip-blocker"
        } else {
            "nginx-cache-control"
        };
        return Ok(p(
            "edge",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &[tool],
        ));
    }
    if pathname == "/api/account/leech-protection" {
        return Ok(p(
            "edge",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["directory-privacy", "leech-protection"],
        ));
    }
    if pathname == "/api/account/sec/cloudflare"
        || pathname == "/api/account/sec/cloudflare/zone"
        || pathname == "/api/account/sec/cloudflare/purge"
    {
        return Ok(p(
            "cloudflare",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["cloudflare-account"],
        ));
    }
    static ACCT_ANN_RE: OnceLock<Regex> = OnceLock::new();
    if pathname == "/api/account/announcements"
        || ACCT_ANN_RE
            .get_or_init(|| {
                Regex::new(r"^/api/account/announcements/[0-9a-f-]{36}/dismiss$").expect("valid re")
            })
            .is_match(pathname)
    {
        return Ok(p("accounts", None, None, false, &[]));
    }
    if pathname == "/api/account/plugins" || pathname.starts_with("/api/account/plugins/") {
        return Ok(p("accounts", None, None, false, &[]));
    }
    static ACCT_TEAM_RE: OnceLock<Regex> = OnceLock::new();
    if pathname == "/api/account/team"
        || ACCT_TEAM_RE
            .get_or_init(|| {
                Regex::new(
                    r"^/api/account/team/[0-9a-f-]{36}(?:/(?:suspend|reinstate|password-link))?$",
                )
                .expect("valid re")
            })
            .is_match(pathname)
    {
        return Ok(p(
            "team",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["manage-team"],
        ));
    }
    if pathname == "/api/account/database-insights" {
        return Ok(p(
            "database-insights",
            None,
            Some(ResellerAcl::ListAccounts),
            false,
            &["database-insights"],
        ));
    }
    if pathname == "/api/account/virus-scan" {
        return Ok(p(
            "virus-scan",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["virus-scanner"],
        ));
    }
    static ACCT_NET_RE: OnceLock<Regex> = OnceLock::new();
    if ACCT_NET_RE
        .get_or_init(|| {
            Regex::new(r"^/api/account/network-tools/(?:dns|ping|traceroute|port)$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return Ok(p(
            "network-tools",
            Some(ScopeAccess::Read),
            Some(ResellerAcl::ListAccounts),
            false,
            &["track-dns"],
        ));
    }
    if pathname == "/api/certificate-workspace"
        || pathname.starts_with("/api/certificate-workspace/")
    {
        return Ok(p(
            "tls",
            None,
            Some(ResellerAcl::ManageSsl),
            false,
            &["ssl-install"],
        ));
    }
    if pathname == "/api/security/workspace"
        || pathname == "/api/security/ssh"
        || pathname == "/api/security/ssh/keys"
    {
        return Ok(p("security", None, None, true, &[]));
    }
    if pathname == "/api/search" {
        return Ok(p(
            "search",
            None,
            Some(ResellerAcl::ListAccounts),
            false,
            &[],
        ));
    }
    if pathname == "/api/accounts/health" {
        return Ok(p(
            "accounts",
            Some(ScopeAccess::Read),
            Some(ResellerAcl::ListAccounts),
            false,
            &[],
        ));
    }
    if pathname == "/api/accounts/preflight" {
        return Ok(p(
            "accounts",
            Some(ScopeAccess::Read),
            Some(ResellerAcl::CreateAccount),
            false,
            &[],
        ));
    }
    if pathname == "/api/accounts/repair/preview" {
        return Ok(p("accounts", Some(ScopeAccess::Read), None, true, &[]));
    }
    if pathname == "/api/accounts/repair/run" {
        return Ok(p("accounts", None, None, true, &[]));
    }
    if pathname == "/api/jobs" || pathname.starts_with("/api/jobs/") {
        return Ok(p("jobs", None, None, true, &[]));
    }
    if pathname == "/api/server/mail-log/delivery" {
        return Ok(p(
            "server",
            Some(ScopeAccess::Read),
            Some(ResellerAcl::ListAccounts),
            !read,
            &[],
        ));
    }
    if pathname == "/api/server/mail-quality/check"
        || pathname == "/api/server/mail-trace"
        || pathname == "/api/server/upgrade/preflight"
        || pathname == "/api/server/software-center/preview"
        || pathname == "/api/server/php/manage/preview"
        || pathname == "/api/server/php/ini/preview"
        || pathname == "/api/server/databases/tuning/preview"
        || pathname == "/api/server/web-stack/preview"
        || pathname == "/api/server/services/openlitespeed/config/preview"
        || pathname == "/api/server/software/distro-packages/preview"
        || pathname == "/api/server/software/app-installer/preview"
        || pathname == "/api/server/repair/preview"
        || pathname == "/api/server/services/pear/search"
        || pathname == "/api/server/sec/waf-vendors/preview"
    {
        return Ok(p("server", Some(ScopeAccess::Read), None, true, &[]));
    }
    static DEF_IDX_PREVIEW: OnceLock<Regex> = OnceLock::new();
    if DEF_IDX_PREVIEW
        .get_or_init(|| Regex::new(r"^/api/server/default-index/[^/]+/preview$").expect("valid re"))
        .is_match(pathname)
    {
        return Ok(p("server", Some(ScopeAccess::Read), None, true, &[]));
    }
    if pathname == "/api/server/panel/languages"
        || pathname.starts_with("/api/server/panel/languages/")
    {
        return Ok(p("languages", None, None, true, &[]));
    }
    if pathname == "/api/server/panel/branding"
        || pathname.starts_with("/api/server/panel/branding/")
    {
        return Ok(p("branding", None, None, true, &[]));
    }
    if pathname == "/api/server/panel/whmcs" || pathname.starts_with("/api/server/panel/whmcs/") {
        return Ok(p("whmcs", None, None, true, &[]));
    }
    if pathname.starts_with("/api/server/nodes/peer/") {
        return Ok(p("nodes", None, None, true, &[]));
    }
    if pathname == "/api/server"
        || pathname.starts_with("/api/server/")
        || pathname == "/api/setup"
        || pathname.starts_with("/api/setup/")
    {
        return Ok(p("server", None, None, true, &[]));
    }
    if pathname == "/api/feature-lists" || pathname.starts_with("/api/feature-lists/") {
        return Ok(p(
            "feature-lists",
            None,
            Some(ResellerAcl::ManageFeatureLists),
            false,
            &[],
        ));
    }
    if pathname == "/api/plans" || pathname.starts_with("/api/plans/") {
        return Ok(p("plans", None, Some(ResellerAcl::ManagePlans), false, &[]));
    }
    if pathname == "/api/resellers/web-stats" {
        return Ok(p(
            "analytics",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &[],
        ));
    }
    if pathname == "/api/resellers" || pathname.starts_with("/api/resellers/") {
        return Ok(p("resellers", None, None, !read, &[]));
    }
    if pathname == "/api/accounts/bandwidth/custom"
        || pathname == "/api/accounts/bandwidth/reset"
        || pathname == "/api/accounts/bandwidth/relief"
    {
        return Ok(p("accounts", None, None, true, &[]));
    }
    static ACCTS_FILES_POL: OnceLock<Regex> = OnceLock::new();
    if ACCTS_FILES_POL
        .get_or_init(|| Regex::new(r"^/api/accounts/[^/]+/files$").expect("valid re"))
        .is_match(pathname)
    {
        return Ok(p(
            "files",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["file-manager"],
        ));
    }
    static ACCTS_CERTS_POL: OnceLock<Regex> = OnceLock::new();
    if ACCTS_CERTS_POL
        .get_or_init(|| {
            Regex::new(r"^/api/accounts/[^/]+/certificates(?:/(?:install|[0-9a-f-]{36}))?$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return Ok(p(
            "accounts",
            None,
            Some(ResellerAcl::ManageSsl),
            false,
            &["ssl-install"],
        ));
    }
    static ACCTS_SSL_POL: OnceLock<Regex> = OnceLock::new();
    if ACCTS_SSL_POL
        .get_or_init(|| {
            Regex::new(r"^/api/accounts/[^/]+/ssl(?:/(?:keys|csrs|certificates)(?:/[a-z0-9][a-z0-9_-]{0,63})?)?$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        let seg = pathname.split('/').nth(5).unwrap_or("");
        let tool = match seg {
            "keys" => "ssl-private-keys",
            "csrs" => "ssl-csrs",
            _ => "ssl-certificates",
        };
        return Ok(p("tls", None, Some(ResellerAcl::ManageSsl), false, &[tool]));
    }
    static ACCTS_REARR_POL: OnceLock<Regex> = OnceLock::new();
    if ACCTS_REARR_POL
        .get_or_init(|| {
            Regex::new(r"^/api/accounts/(?:skeleton|web-templates|[^/]+/rearrange)(?:/|$)")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return Ok(p(
            "accounts",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &[],
        ));
    }
    static ACCTS_OPS_POL: OnceLock<Regex> = OnceLock::new();
    if ACCTS_OPS_POL
        .get_or_init(|| Regex::new(r"^/api/accounts/operations/[^/]+$").expect("valid re"))
        .is_match(pathname)
    {
        return Ok(p(
            "accounts",
            Some(ScopeAccess::Write),
            Some(ResellerAcl::CreateAccount),
            false,
            &[],
        ));
    }
    if pathname == "/api/accounts" || pathname.starts_with("/api/accounts/") {
        let acl = if read {
            ResellerAcl::ListAccounts
        } else if pathname.ends_with("/suspend") || pathname.ends_with("/unsuspend") {
            ResellerAcl::SuspendAccount
        } else if method == "DELETE" {
            ResellerAcl::TerminateAccount
        } else if pathname == "/api/accounts" && method == "POST" {
            ResellerAcl::CreateAccount
        } else {
            ResellerAcl::EditAccount
        };
        return Ok(p("accounts", None, Some(acl), false, &[]));
    }
    if pathname == "/api/ips" || pathname.starts_with("/api/ips/") {
        return Ok(p("ips", None, Some(ResellerAcl::ListAccounts), !read, &[]));
    }
    if pathname == "/api/mail/ips" {
        return Ok(p("mail", None, None, true, &[]));
    }
    static DOM_HTACCESS_POL: OnceLock<Regex> = OnceLock::new();
    if DOM_HTACCESS_POL
        .get_or_init(|| Regex::new(r"^/api/domains/[^/]+/htaccess(?:/|$)").expect("valid re"))
        .is_match(pathname)
    {
        let scope = if method == "POST" && pathname.ends_with("/htaccess") {
            Some(ScopeAccess::Read)
        } else {
            None
        };
        return Ok(p(
            "files",
            scope,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["domain-htaccess"],
        ));
    }
    static DOM_DIRECTIVES_POL: OnceLock<Regex> = OnceLock::new();
    if DOM_DIRECTIVES_POL
        .get_or_init(|| {
            Regex::new(r"^/api/domains/[^/]+/web-directives/(?:error-pages|indexes|mime-types|handlers|hotlink|redirects)$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        let last = pathname.rsplit('/').next().unwrap_or("");
        let second_tool = match last {
            "hotlink" => "hotlink-protection",
            "handlers" => "apache-handlers",
            other => other,
        };
        return Ok(p(
            "files",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["aapanel-url-rewrite", second_tool],
        ));
    }
    if pathname == "/api/domains/force-https" {
        return Ok(p(
            "domains",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["domains", "force-https-redirect"],
        ));
    }
    if pathname == "/api/domains/bulk-actions" {
        return Ok(p("domains", None, None, true, &[]));
    }
    static DOM_SITE_SETTINGS_POL: OnceLock<Regex> = OnceLock::new();
    if DOM_SITE_SETTINGS_POL
        .get_or_init(|| Regex::new(r"^/api/domains/[^/]+/site-settings$").expect("valid re"))
        .is_match(pathname)
    {
        return Ok(p(
            "domains",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["domains", "manage-domain"],
        ));
    }
    if pathname == "/api/domains" || pathname.starts_with("/api/domains/") {
        return Ok(p(
            "domains",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["domains"],
        ));
    }
    if pathname == "/api/databases" || pathname.starts_with("/api/databases/") {
        return Ok(p(
            "databases",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["mysql-databases"],
        ));
    }
    if pathname == "/api/service-users" || pathname.starts_with("/api/service-users/") {
        return Ok(p(
            "service-users",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &[],
        ));
    }
    static DNS_DNSSEC_POL: OnceLock<Regex> = OnceLock::new();
    if DNS_DNSSEC_POL
        .get_or_init(|| Regex::new(r"^/api/dns/zones/[^/]+/dnssec$").expect("valid re"))
        .is_match(pathname)
    {
        return Ok(p(
            "dns",
            None,
            Some(ResellerAcl::ManageDns),
            false,
            &["dnssec"],
        ));
    }
    static DNS_ZONEFILE_POL: OnceLock<Regex> = OnceLock::new();
    if DNS_ZONEFILE_POL
        .get_or_init(|| Regex::new(r"^/api/dns/zones/[^/]+/zone-file$").expect("valid re"))
        .is_match(pathname)
    {
        return Ok(p(
            "dns",
            None,
            Some(ResellerAcl::ManageDns),
            false,
            &["dns-zone-manager"],
        ));
    }
    if pathname == "/api/dns" || pathname.starts_with("/api/dns/") {
        return Ok(p(
            "dns",
            None,
            Some(ResellerAcl::ManageDns),
            false,
            &["zone-editor"],
        ));
    }
    if pathname == "/api/mail/boxtrapper" || pathname.starts_with("/api/mail/boxtrapper/") {
        return Ok(p(
            "mail",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["sender-verification"],
        ));
    }
    if pathname == "/api/mail/filters" || pathname.starts_with("/api/mail/filters/") {
        return Ok(p(
            "mail",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &[],
        ));
    }
    if pathname == "/api/mail/quarantine" || pathname.starts_with("/api/mail/quarantine/") {
        return Ok(p(
            "mail",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["spam-quarantine", "email-accounts"],
        ));
    }
    if pathname == "/api/mail" || pathname.starts_with("/api/mail/") {
        let tool = if pathname.contains("domain-forwarders") {
            "domain-forwarders"
        } else if pathname.contains("forwarders") {
            "forwarders"
        } else if pathname.contains("mailing-lists") {
            "mailing-lists"
        } else if pathname.contains("filters") {
            "email-filters"
        } else {
            "email-accounts"
        };
        return Ok(p(
            "mail",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &[tool],
        ));
    }
    if pathname == "/api/webmail" || pathname.starts_with("/api/webmail/") {
        return Ok(webmail_policy(pathname, method));
    }
    static BACKUPS_FILES_POL: OnceLock<Regex> = OnceLock::new();
    if BACKUPS_FILES_POL
        .get_or_init(|| {
            Regex::new(
                r"^/api/backups/files(?:/[a-z][a-z0-9]{0,15}(?:/(?:browse|preview|restore))?)?$",
            )
            .expect("valid re")
        })
        .is_match(pathname)
    {
        let scope = if method == "POST" && !pathname.ends_with("/restore") {
            Some(ScopeAccess::Read)
        } else {
            None
        };
        return Ok(p(
            "backups",
            scope,
            Some(if pathname.ends_with("/restore") {
                ResellerAcl::EditAccount
            } else {
                ResellerAcl::ListAccounts
            }),
            false,
            &["file-restore"],
        ));
    }
    static BACKUPS_COMP_POL: OnceLock<Regex> = OnceLock::new();
    if BACKUPS_COMP_POL
        .get_or_init(|| {
            Regex::new(
                r"^/api/backups/components/[a-z][a-z0-9]{0,15}/(?:inventory|preview|restore)$",
            )
            .expect("valid re")
        })
        .is_match(pathname)
    {
        let scope = if method == "POST" && !pathname.ends_with("/restore") {
            Some(ScopeAccess::Read)
        } else {
            None
        };
        return Ok(p(
            "backups",
            scope,
            Some(if pathname.ends_with("/restore") {
                ResellerAcl::EditAccount
            } else {
                ResellerAcl::ListAccounts
            }),
            false,
            &["file-restore"],
        ));
    }
    static BACKUPS_WS_POL: OnceLock<Regex> = OnceLock::new();
    if BACKUPS_WS_POL
        .get_or_init(|| {
            Regex::new(r"^/api/backups/workspace/(?:runs|destinations/[0-9a-f-]{36}/(?:retention|recover))$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return Ok(p("backups", None, None, true, &["backup"]));
    }
    static BACKUPS_ACCTS_POL: OnceLock<Regex> = OnceLock::new();
    if BACKUPS_ACCTS_POL
        .get_or_init(|| {
            Regex::new(r"^/api/backups/accounts/[a-z][a-z0-9]{0,15}$").expect("valid re")
        })
        .is_match(pathname)
    {
        return Ok(p("backups", None, None, true, &["backup-restoration"]));
    }
    if pathname == "/api/backups" || pathname.starts_with("/api/backups/") {
        return Ok(p(
            "backups",
            None,
            Some(ResellerAcl::Transfer),
            false,
            &["backup"],
        ));
    }
    static TRANSFERS_SRC_POL: OnceLock<Regex> = OnceLock::new();
    if TRANSFERS_SRC_POL
        .get_or_init(|| {
            Regex::new(r"^/api/transfers/source/accounts/[a-z][a-z0-9]{0,15}/package(?:/[0-9a-f-]{36}(?:/[^/]+)?)?$")
                .expect("valid re")
        })
        .is_match(pathname)
    {
        return Ok(p("lifecycle", Some(ScopeAccess::Read), None, true, &[]));
    }
    if pathname == "/api/transfers"
        || pathname.starts_with("/api/transfers/")
        || pathname == "/api/lifecycle"
        || pathname.starts_with("/api/lifecycle/")
    {
        return Ok(p("lifecycle", None, None, true, &[]));
    }
    if pathname == "/api/web-features" || pathname.starts_with("/api/web-features/") {
        let last = pathname.rsplit('/').next().unwrap_or("");
        let tool = if last == "extras" {
            "file-manager"
        } else {
            last
        };
        return Ok(p(
            "files",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &[tool],
        ));
    }
    if pathname == "/api/git" || pathname.starts_with("/api/git/") {
        return Ok(p(
            "git",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["git-version-control"],
        ));
    }
    if pathname.starts_with("/api/cache/") || pathname == "/api/cache" {
        return Ok(p(
            "cache",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["account-cache-services"],
        ));
    }
    if pathname.starts_with("/api/apps/") || pathname == "/api/apps" {
        return Ok(p(
            "apps",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["web-apps"],
        ));
    }
    if pathname == "/api/analytics" || pathname.starts_with("/api/analytics/") {
        return Ok(p(
            "analytics",
            None,
            Some(ResellerAcl::ListAccounts),
            false,
            &[],
        ));
    }
    for prefix in ["firewall", "generations", "reconcile"] {
        let exact = format!("/api/{prefix}");
        let slash = format!("/api/{prefix}/");
        if pathname == exact || pathname.starts_with(&slash) {
            return Ok(p(prefix, None, None, true, &[]));
        }
    }
    if pathname == "/api/audit" {
        return Ok(p(
            "audit",
            None,
            Some(ResellerAcl::ListAccounts),
            false,
            &[],
        ));
    }

    Err(XpanelError::new(
        ErrorCode::Forbidden,
        "no authorization policy is declared for this route",
    ))
}

fn webmail_policy(pathname: &str, method: &str) -> RoutePolicy {
    let p = |tools: &[&str]| RoutePolicy {
        resource: "webmail".to_string(),
        scope_access: None,
        acl: Some(ResellerAcl::EditAccount),
        root_only: false,
        tool_ids: tools.iter().map(|s| (*s).to_string()).collect(),
    };
    if pathname == "/api/webmail/inbox" && method == "GET" {
        return p(&["webmail-message-list"]);
    }
    static INBOX_UID_RE: OnceLock<Regex> = OnceLock::new();
    if INBOX_UID_RE
        .get_or_init(|| Regex::new(r"^/api/webmail/inbox/[1-9]\d*$").expect("valid re"))
        .is_match(pathname)
        && (method == "GET" || method == "DELETE")
    {
        return p(&["webmail-message-read"]);
    }
    static INBOX_MOVE_RE: OnceLock<Regex> = OnceLock::new();
    if INBOX_MOVE_RE
        .get_or_init(|| Regex::new(r"^/api/webmail/inbox/[1-9]\d*/move$").expect("valid re"))
        .is_match(pathname)
        && method == "POST"
    {
        return p(&["webmail-message-read"]);
    }
    static INBOX_FLAG_RE: OnceLock<Regex> = OnceLock::new();
    if INBOX_FLAG_RE
        .get_or_init(|| Regex::new(r"^/api/webmail/inbox/[1-9]\d*/flag$").expect("valid re"))
        .is_match(pathname)
        && (method == "POST" || method == "PATCH")
    {
        return p(&["webmail-message-read"]);
    }
    if (pathname == "/api/webmail/send" || pathname == "/api/webmail/drafts") && method == "POST" {
        return p(&["webmail-compose"]);
    }
    if pathname == "/api/webmail/track-delivery" && method == "GET" {
        return p(&["webmail-track-delivery"]);
    }
    if pathname == "/api/webmail/search-index" {
        return p(&["webmail-search-index"]);
    }
    static INBOX_REPORT_RE: OnceLock<Regex> = OnceLock::new();
    if INBOX_REPORT_RE
        .get_or_init(|| Regex::new(r"^/api/webmail/inbox/[1-9]\d*/report$").expect("valid re"))
        .is_match(pathname)
    {
        return p(&["webmail-spam-marking"]);
    }
    if matches!(
        pathname,
        "/api/webmail/folders"
            | "/api/webmail/folders/rename"
            | "/api/webmail/folders/delete"
            | "/api/webmail/folders/subscription"
    ) && (method == "GET" || method == "POST")
    {
        return p(&["webmail-folders"]);
    }
    if matches!(
        pathname,
        "/api/webmail/disk-usage"
            | "/api/webmail/disk-usage/preview"
            | "/api/webmail/disk-usage/cleanup"
            | "/api/webmail/disk-usage/purge"
    ) && (method == "GET" || method == "POST")
    {
        return p(&["webmail-disk-cleanup"]);
    }
    if matches!(
        pathname,
        "/api/webmail/connect-devices"
            | "/api/webmail/connect-devices/autoconfig.xml"
            | "/api/webmail/connect-devices/apple.mobileconfig"
    ) && method == "GET"
    {
        return p(&["webmail-mail-client-setup"]);
    }
    if pathname == "/api/webmail/connect-devices/send-instructions" && method == "POST" {
        return p(&["webmail-mail-client-setup"]);
    }
    if (pathname == "/api/webmail/dav-config"
        || pathname == "/api/webmail/dav-config/apple.mobileconfig")
        && method == "GET"
    {
        return p(&["webmail-dav-config"]);
    }
    if pathname == "/api/webmail/forwarders" && (method == "GET" || method == "PUT") {
        return p(&["webmail-forwarders"]);
    }
    if pathname == "/api/webmail/preferences" && (method == "GET" || method == "PUT") {
        return p(&["webmail-preferences"]);
    }
    if pathname == "/api/webmail/security/password" && method == "POST" {
        return p(&["webmail-password"]);
    }
    if matches!(
        pathname,
        "/api/webmail/security/2fa/setup"
            | "/api/webmail/security/2fa/enable"
            | "/api/webmail/security/2fa/disable"
    ) && method == "POST"
    {
        return p(&["webmail-two-factor"]);
    }
    if pathname == "/api/webmail/spam-preferences" {
        return p(&["webmail-spam-box", "webmail-spam-autodelete"]);
    }
    if pathname == "/api/webmail/boxtrapper" || pathname == "/api/webmail/boxtrapper/queue" {
        return p(&["webmail-boxtrapper"]);
    }
    static WEBMAIL_ML_RE: OnceLock<Regex> = OnceLock::new();
    if WEBMAIL_ML_RE
        .get_or_init(|| Regex::new(r"^/api/webmail/mailing-lists(?:/[^/]+)?$").expect("valid re"))
        .is_match(pathname)
    {
        return p(&["webmail-mailing-lists"]);
    }
    p(&["email-accounts"])
}

const TEAM_ROUTES_WITHOUT_TOOL: &[&str] = &[
    "GET /api/auth/me",
    "GET /api/access",
    "POST /api/auth/logout",
    "GET /api/catalog",
    "GET /api/auth/ui-preferences",
    "PUT /api/auth/ui-preferences",
    "GET /api/auth/personal-preferences",
    "PUT /api/auth/personal-preferences",
];

pub fn assert_team_request_allowed(
    team: &TeamPrincipal,
    pathname: &str,
    method: &str,
    catalog: &Catalog,
) -> Result<()> {
    let route_key = format!("{method} {pathname}");
    if TEAM_ROUTES_WITHOUT_TOOL.contains(&route_key.as_str()) {
        return Ok(());
    }
    let refuse = || {
        let mut detail = BTreeMap::new();
        detail.insert("stateChanged".to_string(), serde_json::Value::Bool(false));
        detail.insert("team".to_string(), serde_json::Value::Bool(true));
        XpanelError::with_detail(
            ErrorCode::Forbidden,
            "the team member roles do not include this operation",
            detail,
        )
    };
    if !pathname.starts_with("/api/") || pathname.starts_with("/api/auth/") {
        return Err(refuse());
    }
    let Ok(policy) = policy_for_request(pathname, method) else {
        return Err(refuse());
    };
    if policy.root_only || policy.tool_ids.is_empty() {
        return Err(refuse());
    }
    for id in &policy.tool_ids {
        let Some(tool) = catalog.tool_by_id(id) else {
            return Err(refuse());
        };
        if !team_roles_allow_tool(
            &team.roles,
            &tool.id,
            tool.surface.as_str(),
            &tool.group_id,
            tool.root_only,
        ) {
            return Err(refuse());
        }
    }
    Ok(())
}

// ---- MFA Runtime Policy ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MfaRuntimeMode {
    Disabled,
    Optional,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MfaRuntimePolicy {
    pub mode: MfaRuntimeMode,
}

pub const DEFAULT_MFA_RUNTIME_POLICY: MfaRuntimePolicy = MfaRuntimePolicy {
    mode: MfaRuntimeMode::Optional,
};

pub fn resolve_mfa_runtime_policy(runtime_environment: Option<&str>) -> MfaRuntimePolicy {
    if runtime_environment == Some("development") {
        MfaRuntimePolicy {
            mode: MfaRuntimeMode::Disabled,
        }
    } else {
        DEFAULT_MFA_RUNTIME_POLICY
    }
}
