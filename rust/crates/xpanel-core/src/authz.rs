//! RBAC, Reseller ACLs, Team Role authorization, MFA/session policy, and
//! entry-point listener confinement (`xpanel`, `xwhm`, `xmail`).

use crate::validation::is_uuid;
use crate::{
    AccountStatus, EntryPoint, ErrorCode, Limit, Principal, Result, TeamPrincipal, TeamRole,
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

/// Whether the login `login_id` of a hosting account acts as a reseller on xWHM. Root gave the
/// account reseller access, so a reseller record carries the login's id (`suspended` is that
/// record's). An account that is not active does not, nor one that another reseller holds: that
/// reseller may set the account's password, and would sign in with its privileges.
pub fn account_login_resells(
    login_id: &str,
    suspended: bool,
    account_status: AccountStatus,
    account_owner: Option<&str>,
) -> bool {
    !suspended
        && account_status == AccountStatus::Active
        && account_owner.is_none_or(|owner| owner == login_id)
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

/// `/api/auth/ui-themes/{id}/tokens.css`: the stylesheet of the theme a principal chose, open to
/// every principal that may read its own interface preferences.
pub fn is_ui_theme_stylesheet(pathname: &str) -> bool {
    pathname
        .strip_prefix("/api/auth/ui-themes/")
        .and_then(|rest| rest.strip_suffix("/tokens.css"))
        .is_some_and(|id| !id.is_empty() && !id.contains('/'))
}

fn is_hex_lower(s: &str, min_len: usize, max_len: usize) -> bool {
    s.len() >= min_len
        && s.len() <= max_len
        && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The API listener and the contract both use this confinement policy.
pub fn entry_point_allows_api_route(ep: EntryPoint, pathname: &str, method: &str) -> bool {
    if method == "GET" && pathname == "/api/health" {
        return true;
    }
    if pathname == "/api/internal/ingress-gate" {
        return true;
    }
    if pathname == "/api/dav/authorize" {
        return ep == EntryPoint::Xpanel && method == "GET";
    }
    if pathname == "/api/visitor-check" {
        return ep == EntryPoint::Xpanel && method == "POST";
    }
    if pathname == "/api/auth/ui-preferences" || pathname == "/api/auth/personal-preferences" {
        return method == "GET" || method == "PUT";
    }
    if is_ui_theme_stylesheet(pathname) {
        return method == "GET";
    }
    if pathname == "/api/auth/sessions" {
        return ep == EntryPoint::Xpanel && method == "GET";
    }
    if pathname == "/api/auth/sessions/revoke-others" {
        return ep == EntryPoint::Xpanel && method == "POST";
    }
    if let Some(id) = pathname.strip_prefix("/api/auth/sessions/")
        && !id.contains('/')
        && is_uuid(id)
    {
        return ep == EntryPoint::Xpanel && method == "DELETE";
    }
    if pathname == "/api/access" {
        return method == "GET";
    }
    if pathname == "/api/mcp" {
        return true;
    }
    if token_management_route(pathname, method) {
        return true;
    }
    if pathname == "/api/auth/security-questions"
        || pathname == "/api/auth/security-questions/addresses"
        || pathname == "/api/auth/oidc/start"
        || pathname == "/api/auth/oidc/callback"
        || pathname == "/api/auth/oidc/pending"
        || pathname == "/api/auth/external-identities"
        || pathname == "/api/auth/external-identities/start"
    {
        return ep != EntryPoint::Xmail;
    }
    if let Some(id) = pathname.strip_prefix("/api/auth/external-identities/")
        && !id.contains('/')
        && is_uuid(id)
    {
        return ep != EntryPoint::Xmail;
    }
    // Every surface signs in with passkeys: the list, the steps and one passkey by its id.
    if pathname.starts_with("/api/auth/passkeys") {
        return is_passkey_route(pathname);
    }
    if let Some(rest) = pathname.strip_prefix("/api/auth/") {
        return matches!(
            rest,
            "login"
                | "logout"
                | "me"
                | "context"
                | "change-password"
                | "password"
                | "2fa/setup"
                | "2fa/enable"
                | "2fa/disable"
                | "2fa/verify"
                | "mfa/setup"
                | "mfa/enable"
                | "mfa/disable"
                | "mfa/verify"
                | "mfa/recovery"
                | "team/password"
        );
    }
    if pathname == "/api/handoff/xpanel" {
        return ep == EntryPoint::Xwhm && method == "POST";
    }
    if pathname == "/api/handoff/xmail" {
        return ep == EntryPoint::Xpanel && method == "POST";
    }
    if pathname == "/api/integrations/whmcs" || pathname == "/api/integrations/whmcs/provision" {
        return ep == EntryPoint::Xwhm && method == "POST";
    }
    if pathname.starts_with("/api/cluster/dns/") {
        return ep == EntryPoint::Xwhm;
    }
    if ep == EntryPoint::Xmail {
        if method == "GET" && pathname == "/api/ws" {
            return true;
        }
        return pathname == "/api/webmail" || pathname.starts_with("/api/webmail/");
    }
    if matches!(
        pathname,
        "/api/catalog" | "/api/events/recent" | "/api/ws" | "/api/terminal/ws"
    ) {
        return method == "GET";
    }
    if pathname == "/api/metrics" {
        return ep == EntryPoint::Xwhm && method == "GET";
    }
    if pathname == "/api/admin/preferences" || pathname == "/api/admin/favorites" {
        return ep == EntryPoint::Xwhm && (method == "GET" || method == "PUT");
    }
    if pathname == "/api/admin/notifications" {
        return ep == EntryPoint::Xwhm && method == "GET";
    }
    if pathname == "/api/admin/notifications/read" {
        return ep == EntryPoint::Xwhm && method == "POST";
    }
    if pathname == "/api/domains/bulk-actions" {
        return ep == EntryPoint::Xwhm && method == "POST";
    }
    if let Some(rest) = pathname.strip_prefix("/api/domains/")
        && let Some(id) = rest.strip_suffix("/site-settings")
        && !id.is_empty()
        && !id.contains('/')
    {
        return ep == EntryPoint::Xpanel && (method == "GET" || method == "PUT");
    }
    if pathname == "/api/server/file-sharing/links" {
        return matches!(ep, EntryPoint::Xwhm | EntryPoint::Xpanel)
            && (method == "GET" || method == "POST");
    }
    if let Some(id) = pathname.strip_prefix("/api/server/file-sharing/links/")
        && let Some(hex_part) = id.strip_prefix("fsl_")
        && is_hex_lower(hex_part, 16, 16)
    {
        return matches!(ep, EntryPoint::Xwhm | EntryPoint::Xpanel) && method == "DELETE";
    }
    if ep == EntryPoint::Xwhm {
        if pathname == "/api/search" {
            return method == "GET";
        }
        if pathname == "/api/certificate-workspace"
            || pathname.starts_with("/api/certificate-workspace/")
            || pathname == "/api/security/workspace"
            || pathname == "/api/security/ssh"
            || pathname == "/api/security/ssh/keys"
        {
            return true;
        }
        return matches_first_api_segment(
            pathname,
            &[
                "server",
                "setup",
                "jobs",
                "feature-lists",
                "plans",
                "resellers",
                "accounts",
                "ips",
                "domains",
                "databases",
                "service-users",
                "dns",
                "mail",
                "backups",
                "transfers",
                "lifecycle",
                "web-features",
                "git",
                "cache",
                "containers",
                "analytics",
                "firewall",
                "generations",
                "reconcile",
                "audit",
                "alerting",
            ],
        );
    }

    // xpanel branch. The server backup workspace (schedule runs, destination retention and
    // recovery) belongs to root on xWHM.
    if pathname == "/api/backups/files"
        || pathname.starts_with("/api/backups/files/")
        || pathname == "/api/backups/components"
        || pathname.starts_with("/api/backups/components/")
        || pathname == "/api/backups/workspace"
        || pathname.starts_with("/api/backups/workspace/")
    {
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
    // A calendar id is its collection name in the mailbox's DAV store.
    if let Some(id) = pathname.strip_prefix("/api/account/collaboration/calendars/")
        && !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return method == "PATCH" || method == "DELETE";
    }
    if pathname.starts_with("/api/account/") {
        return xpanel_account_route_allowed(pathname, method);
    }
    if pathname == "/api/accounts/disk-quotas"
        || pathname.starts_with("/api/accounts/admin")
        || pathname.starts_with("/api/accounts/enhancements")
        || pathname.starts_with("/api/accounts/skeleton")
        || pathname.starts_with("/api/accounts/web-templates")
    {
        return false;
    }
    if let Some(rest) = pathname.strip_prefix("/api/accounts") {
        if rest.is_empty() || (rest.starts_with('/') && !rest[1..].contains('/')) {
            return method == "GET";
        }
        if let Some(sub) = rest.strip_prefix('/')
            && let Some((_acct, tail)) = sub.split_once('/')
        {
            if tail == "files" {
                return true;
            }
            if tail == "certificates" {
                return method == "GET" || method == "POST";
            }
            if tail == "certificates/install" {
                return method == "POST";
            }
            if let Some(cid) = tail.strip_prefix("certificates/")
                && is_uuid(cid)
            {
                return method == "DELETE";
            }
            if tail == "ssl" {
                return method == "GET";
            }
            if matches!(tail, "ssl/keys" | "ssl/csrs" | "ssl/certificates") {
                return method == "POST";
            }
            if let Some(ssl_rest) = tail.strip_prefix("ssl/")
                && let Some((kind, item)) = ssl_rest.split_once('/')
                && matches!(kind, "keys" | "csrs" | "certificates")
                && !item.is_empty()
                && item.len() <= 64
                && !item.contains('/')
            {
                return matches!(method, "GET" | "PATCH" | "DELETE");
            }
        }
    }
    if matches_first_api_segment(
        pathname,
        &[
            "domains",
            "databases",
            "service-users",
            "dns",
            "backups",
            "web-features",
            "git",
            "cache",
            "containers",
            "analytics",
        ],
    ) {
        return pathname != "/api/analytics/io";
    }
    if pathname == "/api/mail" || pathname.starts_with("/api/mail/") {
        return pathname != "/api/mail/ips";
    }
    false
}

fn matches_first_api_segment(pathname: &str, families: &[&str]) -> bool {
    let Some(rest) = pathname.strip_prefix("/api/") else {
        return false;
    };
    let seg = rest.split('/').next().unwrap_or("");
    families.contains(&seg)
}

fn xpanel_account_route_allowed(pathname: &str, method: &str) -> bool {
    match pathname {
        "/api/account/home"
        | "/api/account/security/summary"
        | "/api/account/site-health"
        | "/api/account/resources/live"
        | "/api/account/resources/folders"
        | "/api/account/web-disk"
        | "/api/account/calendars-contacts/connection"
        | "/api/account/calendars-contacts/connection/apple.mobileconfig"
        | "/api/account/sec/cloudflare"
        | "/api/account/sec/cloudflare/zone"
        | "/api/account/announcements"
        | "/api/account/database-insights"
        | "/api/account/slow-queries"
        | "/api/account/ftp/sessions"
        | "/api/account/ftp/monthly-report"
        | "/api/account/optimize"
        | "/api/account/applications"
        | "/api/account/wordpress"
        | "/api/account/runtime/log"
        | "/api/account/file-restoration"
        | "/api/account/team-audit"
        | "/api/account/server-information"
        | "/api/account/perl-modules/log"
        | "/api/account/perl-modules/search"
        | "/api/account/traffic-monitor"
        | "/api/account/php/ini"
        | "/api/account/databases/inspect"
        | "/api/account/email/disk-usage"
        | "/api/account/developer/functions"
        | "/api/account/developer/openapi"
        | "/api/account/git/view"
        | "/api/account/mailx/mail-tools"
        | "/api/account/mailx/track-delivery"
        | "/api/account/collaboration" => method == "GET",
        "/api/account/sec/cloudflare/purge"
        | "/api/account/edge-cache/purge"
        | "/api/account/ftp/sessions/disconnect"
        | "/api/account/applications/jobs"
        | "/api/account/traffic-monitor/block-ip"
        | "/api/account/email/connect-devices/send-instructions"
        | "/api/account/php/ini/preview"
        | "/api/account/php/ini/apply"
        | "/api/account/cron/preview"
        | "/api/account/domains/rename-primary"
        | "/api/account/databases/sql-preview"
        | "/api/account/email/disk-usage/cleanup"
        | "/api/account/developer/call"
        | "/api/account/mailx/mail-tools/learn"
        | "/api/account/mailx/mail-tools/apply"
        | "/api/account/mailx/archive/retention"
        | "/api/account/mailx/domains/check"
        | "/api/account/mailx/domains/reports"
        | "/api/account/database-engines/phpmyadmin/sign-on"
        | "/api/account/database-engines/phppgadmin/sign-on"
        | "/api/account/network-tools/dns"
        | "/api/account/network-tools/ping"
        | "/api/account/network-tools/traceroute"
        | "/api/account/network-tools/port" => method == "POST",
        "/api/account/mailx/collections"
        | "/api/account/mailx/archive"
        | "/api/account/mailx/greylisting"
        | "/api/account/mailx/routing"
        | "/api/account/mailx/domains"
        | "/api/account/logs/settings"
        | "/api/account/web-stats"
        | "/api/account/sec/waf"
        | "/api/account/ftp/anonymous"
        | "/api/account/cron/mailto" => method == "GET" || method == "PUT",
        "/api/account/mailx/mail-tools/lists"
        | "/api/account/mailx/deliverability"
        | "/api/account/backups"
        | "/api/account/cron"
        | "/api/account/git"
        | "/api/account/packages"
        | "/api/account/php/slow-log"
        | "/api/account/composer"
        | "/api/account/database-remote-access"
        | "/api/account/developer"
        | "/api/account/ip-blocker"
        | "/api/account/edge-cache"
        | "/api/account/leech-protection"
        | "/api/account/team"
        | "/api/account/runtime"
        | "/api/account/perl-modules"
        | "/api/account/images"
        | "/api/account/website-backups"
        | "/api/account/database-snapshots"
        | "/api/account/virus-scan"
        | "/api/account/site-copies"
        | "/api/account/proxy-projects" => method == "GET" || method == "POST",
        "/api/account/ssh/keys" | "/api/account/terminal" | "/api/account/pgp" => {
            matches!(method, "GET" | "POST" | "DELETE")
        }
        "/api/account/domains/proxy-rules" => {
            matches!(method, "GET" | "POST" | "PUT" | "DELETE")
        }
        "/api/account/plugins" | "/api/account/website-backups/download" => method == "GET",
        "/api/account/file-restoration/browse"
        | "/api/account/file-restoration/preview"
        | "/api/account/file-restoration/restore" => method == "POST",
        "/api/account/email/connect-devices"
        | "/api/account/email/connect-devices/autoconfig.xml"
        | "/api/account/email/connect-devices/apple.mobileconfig" => method == "GET",
        "/api/account/database-engines/postgresql"
        | "/api/account/database-engines/phpmyadmin"
        | "/api/account/database-engines/phppgadmin" => method == "GET",
        "/api/account/database-engines/postgresql/users"
        | "/api/account/database-engines/postgresql/databases" => method == "POST",
        _ => {
            if let Some(rest) = pathname.strip_prefix("/api/account/git/webhook/") {
                return is_hex_lower(rest, 16, 64) && method == "POST";
            }
            if pathname == "/api/account/jobs" {
                return method == "GET";
            }
            if let Some(rest) = pathname.strip_prefix("/api/account/jobs/") {
                return match rest.split_once('/') {
                    None => is_uuid(rest) && method == "GET",
                    Some((id, "log")) => is_uuid(id) && method == "GET",
                    Some((id, "cancel")) => is_uuid(id) && method == "POST",
                    Some(_) => false,
                };
            }
            if pathname.starts_with("/api/account/backups/") {
                if pathname.ends_with("/preview") || pathname.ends_with("/restore") {
                    return method == "POST";
                }
                if pathname.ends_with("/download") || pathname.ends_with("/preview.csv") {
                    return method == "GET";
                }
            }
            if let Some(rest) = pathname.strip_prefix("/api/account/cron/") {
                if is_uuid(rest) {
                    return method == "PATCH" || method == "DELETE";
                }
                if let Some(id) = rest.strip_suffix("/status") {
                    return is_uuid(id) && method == "GET";
                }
                if let Some(id) = rest.strip_suffix("/run") {
                    return is_uuid(id) && method == "POST";
                }
            }
            if pathname.starts_with("/api/account/alerting/") {
                return matches!(method, "GET" | "POST" | "PUT" | "DELETE");
            }
            if pathname.starts_with("/api/account/dynamic-dns") {
                return matches!(method, "GET" | "POST" | "DELETE");
            }
            if pathname.starts_with("/api/account/logs/") {
                return method == "GET";
            }
            if pathname.starts_with("/api/account/web-stats/webalizer/") {
                return method == "GET";
            }
            if let Some(rest) = pathname.strip_prefix("/api/account/site-copies/") {
                return match rest.split_once('/') {
                    None => is_uuid(rest) && matches!(method, "GET" | "DELETE"),
                    Some((id, "refresh" | "push")) => is_uuid(id) && method == "POST",
                    Some(_) => false,
                };
            }
            if let Some(rest) = pathname.strip_prefix("/api/account/wordpress/") {
                return match rest.split_once('/') {
                    None => is_uuid(rest) && matches!(method, "GET" | "POST"),
                    Some((id, "sign-in")) => is_uuid(id) && method == "POST",
                    Some(_) => false,
                };
            }
            if pathname.starts_with("/api/account/plugins/") {
                return method == "GET";
            }
            if let Some(rest) = pathname.strip_prefix("/api/account/announcements/")
                && let Some(id) = rest.strip_suffix("/dismiss")
            {
                return is_uuid(id) && method == "POST";
            }
            if let Some(rest) = pathname.strip_prefix("/api/account/team/") {
                if is_uuid(rest) {
                    return method == "PUT" || method == "DELETE";
                }
                if let Some((id, op)) = rest.split_once('/')
                    && is_uuid(id)
                    && matches!(
                        op,
                        "suspend" | "reinstate" | "password-link" | "revoke-sessions"
                    )
                {
                    return method == "POST";
                }
            }
            if pathname.starts_with("/api/account/pgp/") {
                return matches!(method, "GET" | "POST" | "DELETE");
            }
            if let Some(rest) = pathname.strip_prefix("/api/account/database-engines/postgresql/") {
                if let Some(id) = rest
                    .strip_prefix("users/")
                    .or_else(|| rest.strip_prefix("databases/"))
                    && is_uuid(id)
                {
                    return method == "DELETE";
                }
                if let Some(id) = rest
                    .strip_prefix("users/")
                    .and_then(|s| s.strip_suffix("/password"))
                {
                    return is_uuid(id) && method == "POST";
                }
                if let Some(id) = rest.strip_prefix("databases/").and_then(|s| {
                    s.strip_suffix("/trash")
                        .or_else(|| s.strip_suffix("/restore"))
                }) {
                    return is_uuid(id) && method == "POST";
                }
            }
            if pathname.starts_with("/api/account/domains/proxy-rules/") {
                return matches!(method, "GET" | "POST" | "PUT" | "DELETE");
            }
            if let Some(rest) = pathname.strip_prefix("/api/account/proxy-projects/") {
                if is_uuid(rest) {
                    return matches!(method, "GET" | "PUT" | "DELETE");
                }
                if let Some(id) = rest.strip_suffix("/rules") {
                    return is_uuid(id) && (method == "POST" || method == "DELETE");
                }
            }
            if let Some(rest) = pathname.strip_prefix("/api/account/domains/") {
                if let Some(id) = rest.strip_suffix("/certificate") {
                    return is_uuid(id) && method == "GET";
                }
                if let Some(id) = rest.strip_suffix("/force-https") {
                    return is_uuid(id) && method == "POST";
                }
                if let Some(id) = rest.strip_suffix("/redirect") {
                    return is_uuid(id) && method == "PUT";
                }
            }
            if let Some(rest) = pathname.strip_prefix("/api/account/databases/")
                && let Some(id) = rest.strip_suffix("/charset")
            {
                return is_uuid(id) && method == "PUT";
            }
            false
        }
    }
}

/// Routes reachable from `xuapi` / `xwhmapi` UNIX sockets (`cli-api/identity.ts`).
pub fn cli_api_allows_route(pathname: &str, method: &str) -> bool {
    if !pathname.starts_with("/api/") {
        return false;
    }
    if pathname.starts_with("/api/auth/") {
        // Root's shell may set root's password, and issue and manage tokens; the API still requires a
        // person in front.
        return (pathname == "/api/auth/me" && method == "GET")
            || (pathname == "/api/auth/change-password" && method == "POST")
            || pathname == "/api/auth/api-tokens"
            || pathname.starts_with("/api/auth/api-tokens/");
    }
    !matches_first_api_segment(pathname, &["handoff", "integrations", "dav"])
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

/// What stays open to a member after the owner removes them, or changes how the owner signs in.
const OWNER_ONLY_TOOLS: &[&str] = &[
    "api-tokens",
    "two-factor-auth",
    "domain-htaccess",
    "ssh-access",
];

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

/// Whether a member with these roles opens this xPanel page. What the page reads is decided by
/// [`team_route_allowed`]; a page whose main reads the roles do not include is not offered.
pub fn team_page_allowed(roles: &[TeamRole], section: &str, page: &str) -> bool {
    match page {
        // The account at a glance, and what a member sets for itself.
        "home" | "language" | "account-security" => true,
        // The account's owner alone.
        "calendars-contacts" | "htaccess" | "terminal" => false,
        // A backup holds the mail and the databases too.
        "backup" => roles.contains(&TeamRole::Administrator),
        _ => team_roles_allow_tool(roles, page, "xpanel", section, false),
    }
}

pub fn is_mailbox_route_allowed(pathname: &str, method: &str) -> bool {
    if is_token_self_route(pathname, method)
        || token_management_route(pathname, method)
        || is_passkey_route(pathname)
    {
        return true;
    }
    if pathname == "/api/webmail" || pathname.starts_with("/api/webmail/") {
        return true;
    }
    if pathname == "/api/mail/filters" || pathname.starts_with("/api/mail/filters/") {
        return true;
    }
    if method == "GET" && (pathname == "/api/auth/me" || pathname == "/api/ws") {
        return true;
    }
    if matches!(
        pathname,
        "/api/auth/ui-preferences" | "/api/auth/personal-preferences"
    ) && matches!(method, "GET" | "PUT")
    {
        return true;
    }
    if method == "GET" && is_ui_theme_stylesheet(pathname) {
        return true;
    }
    if method == "POST"
        && matches!(
            pathname,
            "/api/auth/logout" | "/api/auth/change-password" | "/api/auth/password"
        )
    {
        return true;
    }
    false
}

/// The passkeys of the signed-in user: the list, the steps and one passkey by its id.
fn is_passkey_route(pathname: &str) -> bool {
    let rest = pathname.strip_prefix("/api/auth/passkeys");
    rest.is_some_and(|rest| {
        let step = rest.strip_prefix('/');
        rest.is_empty() || step.is_some_and(|s| !s.is_empty() && !s.contains('/'))
    })
}

/// A token may never manage tokens. Only an authenticated person reaches these handlers.
pub fn token_management_route(pathname: &str, method: &str) -> bool {
    match pathname {
        "/api/auth/api-tokens" => matches!(method, "GET" | "POST"),
        "/api/auth/api-tokens/revoke" => method == "POST",
        _ => pathname
            .strip_prefix("/api/auth/api-tokens/")
            .is_some_and(|rest| {
                (method == "PATCH" && is_uuid(rest))
                    || (method == "POST" && rest.strip_suffix("/revoke").is_some_and(is_uuid))
            }),
    }
}

/// A mailbox grant has no interactive session and cannot delegate credentials or download links.
pub fn mailbox_token_route(pathname: &str) -> bool {
    pathname.starts_with("/api/webmail/")
        && !pathname.starts_with("/api/webmail/security")
        && !pathname.starts_with("/api/webmail/attachment-download/")
        && pathname != "/api/webmail/mailing-lists/admin"
}

/// Only paths whose handler takes a single domain from the path can carry a domain grant.
/// The same shapes are used to filter contract templates and authorize actual requests.
pub fn token_domain_target<'a>(pathname: &'a str, method: &str) -> Option<&'a str> {
    let parts: Vec<_> = pathname.split('/').collect();
    match (method, parts.as_slice()) {
        ("GET", ["", "api", "domains", id, "custom-config" | "site-settings"])
        | ("PUT", ["", "api", "domains", id, "site-settings"])
        | ("POST", ["", "api", "account", "domains", id, "force-https"])
        | ("PUT", ["", "api", "account", "domains", id, "redirect"])
        | ("GET", ["", "api", "account", "logs", id, "access" | "error"])
        | ("GET", ["", "api", "account", "logs", id, "access", "download"])
        | ("GET", ["", "api", "analytics", "websites", id])
        | (
            "GET",
            [
                "",
                "api",
                "dns",
                "zones",
                id,
                "dnssec" | "provider-records" | "zone-file",
            ],
        ) if !id.is_empty() => Some(*id),
        _ => None,
    }
}

/// Routes any valid API token may call whatever its scopes: reading its own access, and the MCP
/// endpoint, whose every tool call is authorized again as a request of its own.
pub fn is_token_self_route(pathname: &str, method: &str) -> bool {
    (pathname == "/api/access" && method == "GET") || (pathname == "/api/mcp" && method == "POST")
}

pub fn has_api_scope(scopes: &[String], scope: &str) -> bool {
    let resource = scope.rfind(':').map(|idx| &scope[..idx]).unwrap_or(scope);
    scopes
        .iter()
        .any(|s| s == "*" || s == scope || s == &format!("{resource}:*"))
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
    if pathname == "/api/account/composer" {
        return Ok(p(
            "composer",
            None,
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
            false,
            &["composer"],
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
    if pathname == "/api/account/mailx/domains"
        || pathname.starts_with("/api/account/mailx/domains/")
    {
        let read = method == "GET" || pathname != "/api/account/mailx/domains";
        return Ok(p(
            "mail",
            Some(if read {
                ScopeAccess::Read
            } else {
                ScopeAccess::Write
            }),
            Some(if read {
                ResellerAcl::ListAccounts
            } else {
                ResellerAcl::EditAccount
            }),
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
    if pathname == "/api/account/jobs" || pathname.starts_with("/api/account/jobs/") {
        // Stopping a job is a change; reading a job or its log is not.
        let access = (!pathname.ends_with("/cancel")).then_some(ScopeAccess::Read);
        return Ok(p("jobs", access, None, false, &[]));
    }
    // The agent takes each caller's scope from the caller; root alone saves rules.
    if pathname.starts_with("/api/alerting/") {
        return Ok(p(
            "alerting",
            None,
            None,
            false,
            &["alert-rules", "notification-channels"],
        ));
    }
    if pathname.starts_with("/api/account/alerting/") {
        return Ok(p("alerting", None, None, false, &["account-alerts"]));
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
    if pathname == "/api/account/applications" || pathname == "/api/account/applications/jobs" {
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
    if pathname == "/api/account/site-copies" || pathname.starts_with("/api/account/site-copies/") {
        return Ok(p(
            "site-copies",
            None,
            Some(ResellerAcl::EditAccount),
            false,
            &["site-staging"],
        ));
    }
    if pathname == "/api/account/wordpress" || pathname.starts_with("/api/account/wordpress/") {
        return Ok(p(
            "wordpress",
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
        || pathname == "/api/account/php/slow-log"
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
    if matches!(
        pathname,
        "/api/account/ip-blocker" | "/api/account/edge-cache" | "/api/account/edge-cache/purge"
    ) {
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
    if pathname == "/api/account/database-snapshots" {
        // The engine of the database decides which feature it needs; the route checks that.
        return Ok(p(
            "databases",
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
    if matches!(
        pathname,
        "/api/account/database-insights" | "/api/account/slow-queries"
    ) {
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
    // Every reseller follows the jobs of its own accounts; stopping one stays with root.
    if pathname == "/api/jobs" || pathname.starts_with("/api/jobs/") {
        return Ok(p("jobs", None, None, !read, &[]));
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
        || pathname == "/api/server/mail-tls-policies/check"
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
        // Reading them needs no privilege: a plan is made from one.
        let acl = (!read).then_some(ResellerAcl::ManageFeatureLists);
        return Ok(p("feature-lists", None, acl, false, &[]));
    }
    if pathname == "/api/plans" || pathname.starts_with("/api/plans/") {
        // Reading them needs no privilege: an account is created on one.
        let acl = (!read).then_some(ResellerAcl::ManagePlans);
        return Ok(p("plans", None, acl, false, &[]));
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
    if pathname == "/api/accounts/bandwidth/reset" || pathname == "/api/accounts/bandwidth/relief" {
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
        .get_or_init(|| Regex::new(r"^/api/accounts/[^/]+/rearrange$").expect("valid re"))
        .is_match(pathname)
    {
        return Ok(p("accounts", None, None, true, &[]));
    }
    static ACCTS_SKEL_POL: OnceLock<Regex> = OnceLock::new();
    if ACCTS_SKEL_POL
        .get_or_init(|| {
            Regex::new(r"^/api/accounts/(?:skeleton|web-templates)(?:/|$)").expect("valid re")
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
        } else if pathname.ends_with("/password") {
            ResellerAcl::ChangePassword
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
        .get_or_init(|| {
            Regex::new(r"^/api/dns/zones/[^/]+/(provider-records|zone-file)$").expect("valid re")
        })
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
    if pathname == "/api/audit/integrity" {
        return Ok(p("audit", None, None, true, &[]));
    }
    if pathname == "/api/audit" || pathname == "/api/audit/export" {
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
    if pathname == "/api/webmail/import-mail" || pathname == "/api/webmail/import-mail/check" {
        return p(&["webmail-folders"]);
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
    if (pathname == "/api/webmail/security/password" && method == "POST")
        || pathname == "/api/webmail/security/app-passwords"
        || pathname.starts_with("/api/webmail/security/app-passwords/")
    {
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
    "GET /api/ws",
    "GET /api/account/home",
    "GET /api/access",
    "GET /api/account/developer/openapi",
    "POST /api/auth/logout",
    "GET /api/catalog",
    "GET /api/auth/ui-preferences",
    "PUT /api/auth/ui-preferences",
    "GET /api/auth/personal-preferences",
    "PUT /api/auth/personal-preferences",
];

/// One team grant policy for interactive sessions, API tokens and MCP tool discovery.
pub fn team_route_allowed(roles: &[TeamRole], pathname: &str, method: &str) -> bool {
    if is_token_self_route(pathname, method)
        || token_management_route(pathname, method)
        || (method == "GET" && is_ui_theme_stylesheet(pathname))
        || TEAM_ROUTES_WITHOUT_TOOL.contains(&format!("{method} {pathname}").as_str())
    {
        return true;
    }
    if !pathname.starts_with("/api/") || pathname.starts_with("/api/auth/") {
        return false;
    }
    if roles.is_empty() {
        return false;
    }
    // The progress and the log of one job, by its id; the list of jobs is the administrator's.
    if method == "GET"
        && pathname
            .strip_prefix("/api/account/jobs/")
            .is_some_and(|rest| is_uuid(rest.strip_suffix("/log").unwrap_or(rest)))
    {
        return true;
    }
    if pathname == "/api/server/file-sharing/links"
        || pathname.starts_with("/api/server/file-sharing/links/")
    {
        return team_roles_allow_tool(roles, "file-manager", "xpanel", "files", false);
    }
    if pathname.starts_with("/api/server/")
        || pathname.starts_with("/api/setup")
        || pathname.starts_with("/api/resellers")
        || pathname.starts_with("/api/plans")
        || pathname.starts_with("/api/feature-lists")
        || pathname.starts_with("/api/jobs")
        || pathname.starts_with("/api/firewall")
        || pathname.starts_with("/api/generations")
        || pathname.starts_with("/api/reconcile")
        || pathname.starts_with("/api/lifecycle")
        || pathname.starts_with("/api/transfers")
        || pathname.starts_with("/api/security")
        || pathname.starts_with("/api/account/team")
        || pathname.starts_with("/api/ips")
        || pathname == "/api/metrics"
    {
        return false;
    }

    if pathname == "/api/account/terminal"
        || pathname.starts_with("/api/account/terminal/")
        || pathname == "/api/terminal/ws"
        || pathname == "/api/account/ssh/keys"
    {
        return false;
    }

    if roles.contains(&TeamRole::Administrator) {
        if pathname == "/api/account/team-audit"
            || pathname.starts_with("/api/account/collaboration")
            || pathname == "/api/account/calendars-contacts/connection"
            || pathname.starts_with("/api/account/mailx/collections")
            || pathname.contains("/htaccess")
        {
            return false;
        }
        return true;
    }

    if pathname == "/api/service-users" || pathname.starts_with("/api/service-users/") {
        return roles.contains(&TeamRole::Email) || roles.contains(&TeamRole::Web);
    }

    // Mail is set up on the account's domains, and its DNS records are part of deliverability.
    if roles.contains(&TeamRole::Email)
        && matches!(
            (method, pathname),
            ("GET", "/api/domains" | "/api/dns/zones") | ("POST", "/api/dns/email-auth/batch")
        )
    {
        return true;
    }

    let route_group = if pathname.starts_with("/api/databases")
        || pathname.starts_with("/api/account/database")
        || pathname == "/api/account/slow-queries"
    {
        Some(("mysql-databases", "databases"))
    } else if pathname.starts_with("/api/mail")
        || pathname.starts_with("/api/account/mailx")
        || pathname.starts_with("/api/account/email")
        || pathname.starts_with("/api/account/pgp")
        || pathname == "/api/handoff/xmail"
    {
        Some(("email-accounts", "email"))
    } else if pathname.starts_with("/api/domains")
        || is_account_files_path(pathname)
        || pathname.starts_with("/api/account/domains")
        || pathname.starts_with("/api/account/proxy-projects")
        || pathname.starts_with("/api/account/php")
        || pathname.starts_with("/api/account/runtime")
        || pathname.starts_with("/api/account/applications")
        || pathname.starts_with("/api/account/git")
        || pathname.starts_with("/api/account/site-copies")
        || pathname.starts_with("/api/account/wordpress")
        || pathname.starts_with("/api/account/ftp")
        || pathname.starts_with("/api/account/web-disk")
        || pathname.starts_with("/api/account/images")
        || pathname.starts_with("/api/account/dynamic-dns")
        || pathname.starts_with("/api/account/sec/cloudflare")
        || pathname.starts_with("/api/account/edge-cache")
        || pathname.starts_with("/api/account/optimize")
        || pathname.starts_with("/api/account/packages")
        || pathname.starts_with("/api/account/composer")
        || pathname.starts_with("/api/account/perl-modules")
        || pathname.starts_with("/api/web-features")
        || pathname.starts_with("/api/dns")
    {
        if pathname.contains("/htaccess") {
            return false;
        }
        Some(("domains", "files"))
    } else {
        None
    };

    route_group.is_some_and(|(tool_id, group_id)| {
        team_roles_allow_tool(roles, tool_id, "xpanel", group_id, false)
    })
}

fn is_account_files_path(pathname: &str) -> bool {
    let Some(rest) = pathname.strip_prefix("/api/accounts/") else {
        return false;
    };
    let Some((account, tail)) = rest.split_once('/') else {
        return false;
    };
    !account.is_empty() && (tail == "files" || tail.starts_with("files/"))
}

pub fn assert_team_request_allowed(
    team: &TeamPrincipal,
    pathname: &str,
    method: &str,
) -> Result<()> {
    if team_route_allowed(&team.roles, pathname, method) {
        return Ok(());
    }
    Err(XpanelError::with_detail(
        ErrorCode::Forbidden,
        "the team member roles do not include this operation",
        BTreeMap::from([
            ("stateChanged".to_string(), serde_json::Value::Bool(false)),
            ("team".to_string(), serde_json::Value::Bool(true)),
        ]),
    ))
}

// ---- MFA Runtime Policy ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MfaRuntimeMode {
    Disabled,
    Optional,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reads each page cannot do without.
    const READS: &[(&str, &[&str])] = &[
        ("home", &["/api/account/home"]),
        (
            "email-accounts",
            &[
                "/api/service-users",
                "/api/domains",
                "/api/account/email/connect-devices",
            ],
        ),
        ("forwarders", &["/api/mail/forwarders", "/api/domains"]),
        (
            "mailing-lists",
            &["/api/mail/mailing-lists", "/api/domains"],
        ),
        (
            "email-filters",
            &["/api/mail/filters", "/api/service-users"],
        ),
        (
            "deliverability",
            &[
                "/api/dns/zones",
                "/api/account/mailx/deliverability",
                "/api/account/mailx/domains",
            ],
        ),
        (
            "spam-filters",
            &["/api/mail/spam-settings", "/api/account/mailx/greylisting"],
        ),
        ("spam-quarantine", &["/api/mail/quarantine"]),
        ("email-archive", &["/api/account/mailx/archive"]),
        ("encryption", &["/api/account/pgp"]),
        (
            "file-manager",
            &["/api/accounts/alice/files", "/api/account/images"],
        ),
        ("trash", &["/api/accounts/alice/files"]),
        (
            "directory-privacy",
            &["/api/web-features/alice/directory-privacy"],
        ),
        ("web-disk", &["/api/account/web-disk"]),
        (
            "ftp",
            &[
                "/api/service-users",
                "/api/domains",
                "/api/account/ftp/sessions",
            ],
        ),
        (
            "backup",
            &["/api/account/backups", "/api/account/file-restoration"],
        ),
        ("git", &["/api/account/git"]),
        ("phpmyadmin", &["/api/account/database-engines/phpmyadmin"]),
        ("mariadb", &["/api/databases", "/api/databases/users"]),
        (
            "database-insights",
            &[
                "/api/account/database-insights",
                "/api/account/slow-queries",
            ],
        ),
        (
            "remote-database-access",
            &["/api/account/database-remote-access"],
        ),
        ("postgresql", &["/api/account/database-engines/postgresql"]),
        ("phppgadmin", &["/api/account/database-engines/phppgadmin"]),
        (
            "domains",
            &["/api/domains", "/api/account/domains/d/certificate"],
        ),
        ("site-settings", &["/api/domains/d/site-settings"]),
        ("staging", &["/api/account/site-copies"]),
        ("redirects", &["/api/domains/d/web-directives/redirects"]),
        (
            "reverse-proxy",
            &[
                "/api/account/domains/proxy-rules",
                "/api/account/proxy-projects",
            ],
        ),
        ("zone-editor", &["/api/dns/zones"]),
        ("dynamic-dns", &["/api/account/dynamic-dns"]),
        ("cloudflare", &["/api/account/sec/cloudflare"]),
        ("site-publisher", &["/api/domains/d/site-publisher"]),
        (
            "php",
            &[
                "/api/account/php/ini",
                "/api/account/php/slow-log",
                "/api/domains",
            ],
        ),
        ("app-installer", &["/api/account/applications"]),
        ("wordpress", &["/api/account/wordpress"]),
        ("applications", &["/api/account/runtime"]),
        ("containers", &["/api/account/runtime"]),
        (
            "cache",
            &["/api/account/edge-cache", "/api/account/runtime"],
        ),
        (
            "optimize-website",
            &["/api/account/optimize", "/api/account/runtime"],
        ),
        (
            "packages",
            &[
                "/api/account/packages",
                "/api/account/perl-modules",
                "/api/account/composer",
            ],
        ),
        ("language", &["/api/auth/personal-preferences"]),
    ];

    #[test]
    fn a_page_a_member_opens_reads_only_what_its_roles_include() {
        let pages: Vec<_> = crate::catalog::Catalog::embedded().xpanel_pages().collect();
        for role in TEAM_ROLES {
            for (section, page) in &pages {
                if !team_page_allowed(&[role], section, page) {
                    continue;
                }
                let reads = READS.iter().find(|(id, _)| id == page);
                assert!(
                    reads.is_some()
                        || role == TeamRole::Administrator
                        || *page == "account-security",
                    "the reads of {page} are not listed"
                );
                for path in reads.map_or(&[][..], |(_, reads)| reads) {
                    assert!(
                        team_route_allowed(&[role], path, "GET"),
                        "{role:?} {page} {path}"
                    );
                }
            }
        }
    }

    #[test]
    fn each_role_opens_the_pages_of_its_work() {
        let opens = |role, section, page| team_page_allowed(&[role], section, page);
        for (role, section, page) in [
            (TeamRole::Email, "email", "deliverability"),
            (TeamRole::Database, "databases", "phpmyadmin"),
            (TeamRole::Web, "files", "file-manager"),
            (TeamRole::Web, "domains", "zone-editor"),
            (TeamRole::Administrator, "metrics", "logs"),
            (TeamRole::Administrator, "files", "backup"),
        ] {
            assert!(opens(role, section, page), "{role:?} {page}");
        }
        for role in TEAM_ROLES {
            assert!(opens(role, "general", "home"));
            for page in ["manage-team", "user-manager", "account-preferences"] {
                assert!(!opens(role, "preferences", page), "{role:?} {page}");
            }
            assert!(!opens(role, "advanced", "terminal"));
            assert!(!opens(role, "security", "ssh-access"));
        }
        assert!(!opens(TeamRole::Web, "files", "backup"));
        assert!(!opens(TeamRole::Email, "domains", "domains"));
        assert!(!opens(TeamRole::Database, "security", "ssl"));
        // Mail reads the domains' names and changes none.
        assert!(!team_route_allowed(
            &[TeamRole::Email],
            "/api/domains",
            "POST"
        ));
        assert!(!team_route_allowed(
            &[TeamRole::Email],
            "/api/dns/zones/a.test",
            "PUT"
        ));
        // The list of the account's jobs stays the administrator's.
        assert!(!team_route_allowed(
            &[TeamRole::Web],
            "/api/account/jobs",
            "GET"
        ));
        let job = "/api/account/jobs/11111111-1111-4111-8111-111111111111";
        assert!(team_route_allowed(
            &[TeamRole::Web],
            &format!("{job}/log"),
            "GET"
        ));
        assert!(!team_route_allowed(
            &[TeamRole::Web],
            &format!("{job}/cancel"),
            "POST"
        ));
        // Web role can use account files, but cannot read SSL keys or manage certificates.
        assert!(team_route_allowed(
            &[TeamRole::Web],
            "/api/accounts/alice/files",
            "POST"
        ));
        for ssl_path in [
            "/api/accounts/alice/ssl",
            "/api/accounts/alice/ssl/keys/k1",
            "/api/accounts/alice/certificates",
            "/api/accounts/alice/certificates/install",
        ] {
            assert!(
                !team_route_allowed(&[TeamRole::Web], ssl_path, "GET"),
                "{ssl_path}"
            );
            assert!(
                !team_route_allowed(&[TeamRole::Web], ssl_path, "POST"),
                "{ssl_path}"
            );
            assert!(
                team_route_allowed(&[TeamRole::Administrator], ssl_path, "GET"),
                "{ssl_path}"
            );
        }
        // The terminal, and the SSH keys that outlive a membership, belong to the account owner alone.
        for role in TEAM_ROLES {
            for (method, path) in [
                ("GET", "/api/account/terminal"),
                ("POST", "/api/account/terminal"),
                ("DELETE", "/api/account/terminal"),
                ("GET", "/api/terminal/ws"),
                ("GET", "/api/account/ssh/keys"),
                ("POST", "/api/account/ssh/keys"),
                ("DELETE", "/api/account/ssh/keys"),
            ] {
                assert!(
                    !team_route_allowed(&[role], path, method),
                    "{role:?} {method} {path}"
                );
            }
        }
    }
}
